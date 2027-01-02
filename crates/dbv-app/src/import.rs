//! Lleva un archivo a la base de datos: filas de un CSV o un JSON a una tabla o a una
//! colección, o las sentencias de un script.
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
    edit::{ChangeSql, Changer, Documents, FieldKind, Table},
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
    changer: &'static dyn Changer,
    /// `None` si no habla SQL.
    sql: Option<&'static dyn ChangeSql>,
}

/// Filas de un archivo y a dónde van.
pub struct Rows {
    pub open: Open,
    pub sheet: Arc<Sheet>,
    pub to: Destination,
}

#[derive(Clone)]
pub enum Destination {
    Table {
        table: Arc<Table>,
        /// Columna de la tabla a la que va cada columna del archivo.
        places: Vec<Option<usize>>,
    },
    /// Cada columna del archivo es un campo.
    Documents {
        path: Vec<String>,
        /// Cómo se entiende cada una, si se importa.
        kinds: Vec<Option<FieldKind>>,
    },
}

impl Destination {
    /// Se importa alguna columna.
    pub fn is_ready(&self) -> bool {
        match self {
            Self::Table { places, .. } => places.iter().any(Option::is_some),
            Self::Documents { kinds, .. } => kinds.iter().any(Option::is_some),
        }
    }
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
            changer: connector.changer()?,
            sql: connector.change_sql(),
            connector,
            target,
            credentials,
        })
    }

    pub fn syntax(&self) -> Syntax {
        self.connector.syntax()
    }

    /// Puede ejecutar scripts de SQL.
    pub fn has_scripts(&self) -> bool {
        self.sql.is_some()
    }

    /// Si algo falla, no queda nada de lo importado.
    pub fn is_atomic(&self) -> bool {
        self.sql.is_some() || self.documents().is_some()
    }

    fn documents(&self) -> Option<&'static dyn Documents> {
        self.changer.documents()
    }

    /// A dónde irían las filas de `sheet` en `path`, según sus nombres y lo que traen.
    pub async fn destination(
        &self,
        path: Vec<String>,
        sheet: &Sheet,
    ) -> Result<Destination, String> {
        if let Some(documents) = self.documents() {
            // No es un campo, sino varios: aparece al exportar a CSV.
            let chosen =
                |(name, kind): (&String, &FieldKind)| (name != documents.others()).then_some(*kind);
            let kinds = sheet.columns.iter().zip(&sheet.kinds).map(chosen);
            return Ok(Destination::Documents {
                path,
                kinds: kinds.collect(),
            });
        }
        let table = self.table(path).await.map_err(|error| error.to_string())?;
        Ok(Destination::Table {
            places: sheet.matches(&table.columns),
            table: Arc::new(table),
        })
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

    /// Añade las filas: todas o ninguna. Con documentos no hay una transacción: si algo
    /// falla, se quitan los que ya se hubieran añadido. Si no es [`Self::is_atomic`], se
    /// quedan.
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
