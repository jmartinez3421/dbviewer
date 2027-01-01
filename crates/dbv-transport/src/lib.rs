//! Conexiones de red, TLS y túneles SSH.

pub mod route;
pub mod ssh;
pub mod tcp;
pub mod tls;

use tokio::io::{AsyncRead, AsyncWrite};

/// Canal de bytes hacia un servidor, sea cual sea el medio.
pub trait ByteStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> ByteStream for T {}

pub type BoxStream = Box<dyn ByteStream>;
