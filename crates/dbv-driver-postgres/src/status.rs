use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    task::{Context, Poll},
};

use dbv_core::connector::SessionState;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Estado de transacción según el último `ReadyForQuery` del servidor.
#[derive(Clone)]
pub(crate) struct Status(Arc<AtomicU8>);

impl Status {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicU8::new(b'I')))
    }

    pub(crate) fn get(&self) -> SessionState {
        match self.0.load(Ordering::Acquire) {
            b'T' => SessionState::InTransaction,
            b'E' => SessionState::FailedTransaction,
            _ => SessionState::Ready,
        }
    }
}

/// Deja pasar los bytes y anota el estado de transacción. El cliente recibe ese
/// dato, pero no lo expone.
pub(crate) struct Tap<S> {
    inner: S,
    status: Status,
    frames: Frames,
}

impl<S> Tap<S> {
    pub(crate) fn new(inner: S, status: Status) -> Self {
        Self {
            inner,
            status,
            frames: Frames::default(),
        }
    }
}

/// Sigue los límites de los mensajes: un byte de tipo y cuatro de longitud, que se
/// cuenta a sí misma.
#[derive(Default)]
struct Frames {
    header: [u8; 5],
    header_len: usize,
    body_left: usize,
}

impl Frames {
    fn observe(&mut self, mut bytes: &[u8], mut ready: impl FnMut(u8)) {
        while !bytes.is_empty() {
            if self.header_len < 5 {
                let take = bytes.len().min(5 - self.header_len);
                self.header[self.header_len..][..take].copy_from_slice(&bytes[..take]);
                self.header_len += take;
                bytes = &bytes[take..];
                if self.header_len < 5 {
                    return;
                }
                let [_, length @ ..] = self.header;
                self.body_left = (u32::from_be_bytes(length) as usize).saturating_sub(4);
            } else {
                let take = bytes.len().min(self.body_left);
                if self.header[0] == b'Z' {
                    ready(bytes[0]);
                }
                self.body_left -= take;
                bytes = &bytes[take..];
            }
            if self.body_left == 0 {
                self.header_len = 0;
            }
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Tap<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buffer.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buffer);
        this.frames.observe(&buffer.filled()[before..], |status| {
            this.status.0.store(status, Ordering::Release);
        });
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Tap<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_found_however_the_bytes_are_split() {
        // Una fila cuyo contenido imita un mensaje de estado, un mensaje vacío y
        // dos estados.
        let bytes = b"D\0\0\0\x0aZ\0\0\0\x05En\0\0\0\x04Z\0\0\0\x05TZ\0\0\0\x05I";
        for size in 1..=bytes.len() {
            let mut frames = Frames::default();
            let mut seen = Vec::new();
            for chunk in bytes.chunks(size) {
                frames.observe(chunk, |status| seen.push(status));
            }
            assert_eq!(seen, b"TI", "en trozos de {size}");
        }
    }
}
