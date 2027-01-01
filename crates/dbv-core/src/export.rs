//! Destino de una exportación.

use std::io::{self, Write};

/// Archivo que no existe para los demás hasta que se termina. Descartarlo antes no
/// deja rastro ni toca el que hubiera con ese nombre.
pub trait Output: Write + Send {
    fn finish(self: Box<Self>) -> io::Result<()>;
}
