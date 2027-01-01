//! Lleva un archivo a la base de datos: filas de un CSV o un JSON a una tabla, o las
//! sentencias de un script.
//!
//! Usa su propia conexión, así que no toca la transacción ni las variables de ninguna
//! pestaña. Primero se lee el archivo entero sin escribir nada.

use std::{
    io::{self, Read},
    path::Path,
    sync::Arc,
};

use dbv_core::{
    capabilities::Syntax,
    connector::{BoxFuture, Connector, Credentials, DbResult, Target},
    edit::{ChangeSql, Table},
};
use tokio::{runtime::Handle, sync::watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::connections::{connect, finished};

mod file;
mod load;
mod script;

pub use file::{Layout, Sheet};
pub use script::Script;

/// Abre el archivo desde el principio. Se lee dos veces: para enseñarlo y para importarlo.
pub type Open = Arc<dyn Fn() -> io::Result<Box<dyn Read + Send>> + Send + Sync>;

/// Qué trae un archivo, según su extensión.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Filas para una tabla.
    Rows,
    Script,
}

impl Kind {
    pub fn of(path: &Path) -> Self {
        let extension = path.extension().unwrap_or_default();
        match extension.eq_ignore_ascii_case("sql") {
            true => Self::Script,
            false => Self::Rows,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// Filas o sentencias ya enviadas.
    pub done: u64,
    /// Se está confirmando: ya no se puede cancelar.
    pub committing: bool,
    pub end: Option<End>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Done,
    Cancelled {
        /// Parte de lo que se ejecutó ya no se puede revertir.
        partial: bool,
    },
    /// El mensaje dice dónde falló y qué se ha conservado.
    Failed(String),
}

/// Importación en curso. Al descartarla se cancela.
pub struct Import {
    progress: watch::Receiver<Progress>,
    cancel: CancellationToken,
    _guard: DropGuard,
}

impl Import {
    pub fn progress(&self) -> watch::Receiver<Progress> {
        self.progress.clone()
    }

    /// Pide detenerla. Termina cuando lo diga [`Progress::end`].
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

/// Importa archivos con una conexión.
#[derive(Clone)]
pub struct Importer {
    runtime: Handle,
    connector: Arc<dyn Connector>,
    target: Target,
    credentials: Credentials,
    sql: &'static dyn ChangeSql,
}

/// Filas de un archivo y el sitio de cada una de sus columnas.
pub struct Rows {
    pub open: Open,
    pub sheet: Arc<Sheet>,
    pub table: Arc<Table>,
    /// Columna de la tabla a la que va cada columna del archivo.
    pub places: Vec<Option<usize>>,
}

impl Importer {
    /// `None` si el motor no admite añadir filas.
    pub fn new(
        runtime: &Handle,
        connector: Arc<dyn Connector>,
        target: Target,
        credentials: Credentials,
    ) -> Option<Self> {
        Some(Self {
            runtime: runtime.clone(),
            sql: connector.change_sql()?,
            connector,
            target,
            credentials,
        })
    }

    pub fn syntax(&self) -> Syntax {
        self.connector.syntax()
    }

    /// Describe la tabla que recibirá las filas.
    pub fn table(&self, path: Vec<String>) -> BoxFuture<'static, DbResult<Table>> {
        let this = self.clone();
        let task = self.runtime.spawn(async move {
            let mut session = connect(&*this.connector, &this.target, &this.credentials).await?;
            let table = session.table(&path).await;
            session.close().await;
            table
        });
        Box::pin(finished(task))
    }

    /// Lee las filas de un archivo entero y lo resume. Sin `layout`, lo averigua.
    /// Abandonar el futuro detiene la lectura.
    pub fn sheet(
        &self,
        open: Open,
        layout: Option<Layout>,
    ) -> BoxFuture<'static, Result<Sheet, String>> {
        self.read(move |cancel| Sheet::read(&open, layout, cancel))
    }

    /// Lee un script entero y separa sus sentencias.
    pub fn script(&self, open: Open) -> BoxFuture<'static, Result<Script, String>> {
        let syntax = self.syntax();
        self.read(move |_| Script::read(&open, syntax))
    }

    fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&CancellationToken) -> Result<T, String> + Send + 'static,
    ) -> BoxFuture<'static, Result<T, String>> {
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let task = self.runtime.spawn_blocking(move || work(&cancel));
        Box::pin(async move {
            let read = finished(task).await;
            drop(guard);
            read
        })
    }

    /// Añade las filas: todas o ninguna.
    pub fn load(&self, rows: Rows) -> Import {
        self.start(load::Work::Rows(rows))
    }

    /// Ejecuta el script. Se guarda entero o nada, si [`Script::is_revertible`].
    pub fn run(&self, script: Arc<Script>) -> Import {
        self.start(load::Work::Script(script))
    }

    fn start(&self, work: load::Work) -> Import {
        let (sender, progress) = watch::channel(Progress::default());
        let cancel = CancellationToken::new();
        let (this, token) = (self.clone(), cancel.clone());
        self.runtime.spawn(async move {
            let end = load::import(&this, work, &token, &sender).await;
            sender.send_modify(|progress| progress.end = Some(end));
        });
        Import {
            progress,
            _guard: cancel.clone().drop_guard(),
            cancel,
        }
    }
}
