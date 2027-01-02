//! Una conexión con el servidor.
//!
//! Abandonar cualquiera de sus esperas no pierde nada: lo que falta por enviar y por leer se
//! recuerda aquí.

use std::io;

use bytes::{Buf as _, BytesMut};
use dbv_transport::BoxStream;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::resp::{Head, Reply, Scanner, encode, head, parse};

const CHUNK: usize = 64 * 1024;

pub(crate) struct Link {
    stream: BoxStream,
    out: BytesMut,
    input: BytesMut,
    scanner: Scanner,
    /// Respuestas que aún no se han leído. La que se lee por partes también cuenta.
    owed: usize,
    /// Elementos que faltan de la que se lee por partes.
    items: Option<usize>,
}

impl Link {
    pub(crate) fn new(stream: BoxStream) -> Self {
        Self {
            stream,
            out: BytesMut::new(),
            input: BytesMut::new(),
            scanner: Scanner::default(),
            owed: 0,
            items: None,
        }
    }

    /// Prepara una orden. Se envía al pedir su respuesta.
    pub(crate) fn send(&mut self, words: &[impl AsRef<[u8]>]) {
        let mut bytes = Vec::new();
        encode(words, &mut bytes);
        self.out.extend_from_slice(&bytes);
        self.owed += 1;
    }

    /// Como [`Self::send`], para las que no tienen una respuesta propia.
    pub(crate) fn send_quietly(&mut self, words: &[impl AsRef<[u8]>]) {
        self.send(words);
        self.owed -= 1;
    }

    pub(crate) fn owes(&self) -> bool {
        self.owed > 0
    }

    async fn flush(&mut self) -> io::Result<()> {
        if self.out.is_empty() {
            return Ok(());
        }
        while !self.out.is_empty() {
            let sent = self.stream.write(&self.out).await?;
            if sent == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            self.out.advance(sent);
        }
        self.stream.flush().await
    }

    async fn fill(&mut self) -> io::Result<()> {
        self.input.reserve(CHUNK);
        match self.stream.read_buf(&mut self.input).await? {
            0 => Err(io::ErrorKind::UnexpectedEof.into()),
            _ => Ok(()),
        }
    }

    /// Lo siguiente que llegue, entero. También lo que el servidor envía por su cuenta.
    pub(crate) async fn frame(&mut self) -> io::Result<Reply> {
        self.flush().await?;
        loop {
            if let Some(size) = self.scanner.scan(&self.input)? {
                let reply = parse(&self.input[..size])?;
                self.input.advance(size);
                self.scanner = Scanner::default();
                return Ok(reply);
            }
            self.fill().await?;
        }
    }

    /// La siguiente respuesta, entera.
    pub(crate) async fn reply(&mut self) -> io::Result<Reply> {
        loop {
            match self.frame().await? {
                Reply::Push(_) => {}
                reply => {
                    self.owed = self.owed.saturating_sub(1);
                    return Ok(reply);
                }
            }
        }
    }

    /// Cómo empieza la siguiente respuesta. Si es una lista, sus elementos se leen uno a uno
    /// con [`Self::item`]; si no, entera con [`Self::reply`].
    pub(crate) async fn start(&mut self) -> io::Result<Head> {
        self.flush().await?;
        loop {
            let Some((found, size)) = head(&self.input)? else {
                self.fill().await?;
                continue;
            };
            let count = match found {
                Head::Push => {
                    self.frame().await?;
                    continue;
                }
                Head::Whole => return Ok(found),
                Head::List(count) => count,
                Head::Map(count) => count * 2,
            };
            self.input.advance(size);
            self.scanner = Scanner::default();
            self.items = Some(count);
            self.finish_items();
            return Ok(found);
        }
    }

    fn finish_items(&mut self) {
        if self.items == Some(0) {
            self.items = None;
            self.owed = self.owed.saturating_sub(1);
        }
    }

    /// El siguiente elemento de una lista, o `None` si no quedan.
    pub(crate) async fn item(&mut self) -> io::Result<Option<Reply>> {
        let Some(left) = self.items else {
            return Ok(None);
        };
        let item = self.frame().await?;
        self.items = Some(left - 1);
        self.finish_items();
        Ok(Some(item))
    }

    /// Ya ha llegado algo que se puede leer sin esperar.
    pub(crate) fn has_input(&self) -> bool {
        !self.input.is_empty()
    }

    /// Lee y olvida todo lo pendiente.
    pub(crate) async fn drain(&mut self) -> io::Result<()> {
        while self.item().await?.is_some() {}
        while self.owes() {
            match self.start().await? {
                Head::Whole => drop(self.reply().await?),
                _ => while self.item().await?.is_some() {},
            }
        }
        Ok(())
    }

    /// Olvida lo que falta por leer de una respuesta que ya no llegará.
    pub(crate) fn forget(&mut self) {
        (self.owed, self.items) = (0, None);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{io::duplex, time::timeout};

    use super::*;

    #[tokio::test]
    async fn an_abandoned_read_continues_where_it_was() {
        let (near, mut far) = duplex(64);
        let mut link = Link::new(Box::new(near));
        link.send(&["LRANGE"]);
        link.send(&["PING"]);
        let wire = b"*2\r\n$3\r\nuno\r\n:2\r\n>1\r\n+aviso\r\n+PONG\r\n";
        let writing = async {
            for byte in wire {
                far.write_all(&[*byte]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let reading = async {
            let mut read = Vec::new();
            let head = loop {
                if let Ok(head) = timeout(Duration::from_millis(1), link.start()).await {
                    break head.unwrap();
                }
            };
            assert_eq!(head, Head::List(2));
            while read.len() < 2 {
                if let Ok(item) = timeout(Duration::from_millis(1), link.item()).await {
                    read.push(item.unwrap().unwrap());
                }
            }
            assert_eq!(read, [Reply::Bulk(b"uno".to_vec()), Reply::Int(2)]);
            assert_eq!(link.item().await.unwrap(), None);
            assert_eq!(link.reply().await.unwrap(), Reply::Status("PONG".into()));
            assert!(!link.owes());
        };
        tokio::join!(writing, reading);
    }

    #[tokio::test]
    async fn what_nobody_read_is_drained() {
        let (near, mut far) = duplex(256);
        let mut link = Link::new(Box::new(near));
        for _ in 0..3 {
            link.send(&["X"]);
        }
        far.write_all(b"*2\r\n:1\r\n:2\r\n*0\r\n$1\r\na\r\n")
            .await
            .unwrap();
        link.start().await.unwrap();
        link.item().await.unwrap();
        link.drain().await.unwrap();
        assert!(!link.owes() && !link.has_input());
    }
}
