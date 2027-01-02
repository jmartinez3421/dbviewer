use std::{
    mem,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use dbv_core::{
    capabilities::{Cancellation, Capabilities, Level, Transactions},
    connector::{
        BoxFuture, Canceller, Cursor, DbResult, Field, Key, Listing, Object, ObjectKind, Request,
        ResultStream, Session, SessionState, Transaction,
    },
    edit::Table,
    error::{DbError, ErrorKind},
};
use dbv_mql::plan::plan;
use futures_util::TryStreamExt;
use mongodb::{
    Client, ClientSession,
    bson::{Document, doc},
    error::{Error, UNKNOWN_TRANSACTION_COMMIT_RESULT},
    raw_batch_cursor::RawBatchCursor,
};
use tokio::{sync::oneshot, task::JoinHandle};

use crate::{
    cancel::{Control, MongoCanceller},
    edit,
    error::{code, translate},
    relay::Relay,
    schema::{self, Sample},
    stream,
};

/// Documentos que se miran para deducir los campos.
const SAMPLE: i32 = 100;

/// Plazo para tomar la muestra al azar.
const SAMPLE_TIME: Duration = Duration::from_secs(5);

pub(crate) struct MongoSession {
    client: Client,
    /// La que se eligió al conectar.
    database: String,
    link: Link,
    control: Arc<Control>,
    state: State,
    capabilities: Capabilities,
    _relay: Option<Relay>,
}

/// Lo que solo puede usar una operación a la vez.
pub(crate) struct Inner {
    pub(crate) client: Client,
    pub(crate) session: ClientSession,
    /// La que está en uso.
    pub(crate) database: String,
}

enum Link {
    Idle(Box<Inner>),
    /// Una tarea usa la sesión y la devolverá al terminar.
    Busy(JoinHandle<Box<Inner>>),
    Lost,
}

/// Estado compartido con la tarea que usa la sesión.
#[derive(Clone)]
pub(crate) struct State(Arc<Mutex<SessionState>>);

impl State {
    pub(crate) fn get(&self) -> SessionState {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set(&self, state: SessionState) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = state;
    }

    /// Anota cómo queda la sesión tras un error del servidor. Dentro de una transacción,
    /// cualquiera la anula.
    pub(crate) fn fail(&self, error: DbError) -> DbError {
        if error.session == SessionState::Lost {
            self.set(SessionState::Lost);
        } else if self.get() == SessionState::InTransaction {
            self.set(SessionState::FailedTransaction);
        }
        DbError {
            session: self.get(),
            ..error
        }
    }
}

impl MongoSession {
    pub(crate) fn new(
        session: ClientSession,
        database: String,
        transactions: bool,
        relay: Option<Relay>,
    ) -> Self {
        let client = session.client();
        Self {
            control: Control::new(client.clone(), session.id().clone()),
            link: Link::Idle(Box::new(Inner {
                client: client.clone(),
                session,
                database: database.clone(),
            })),
            client,
            database,
            state: State(Arc::new(Mutex::new(SessionState::Ready))),
            capabilities: Capabilities {
                transactions: transactions.then_some(Transactions {
                    savepoints: false,
                    error_aborts: true,
                }),
                cancellation: Cancellation::OnServer,
                server_read_only: false,
                hierarchy: vec![Level::Catalog],
                query_language: "mongodb",
            },
            _relay: relay,
        }
    }

    /// Toma la sesión cuando esté libre. Quien la tome debe devolverla con [`Link::Busy`]
    /// sin esperas por medio.
    async fn take(&mut self) -> DbResult<Box<Inner>> {
        if let Link::Busy(task) = &mut self.link {
            self.link = match task.await {
                Ok(inner) => Link::Idle(inner),
                Err(_) => Link::Lost,
            };
        }
        match mem::replace(&mut self.link, Link::Lost) {
            Link::Idle(inner) if self.state.get() != SessionState::Lost => Ok(inner),
            _ => {
                self.state.set(SessionState::Lost);
                Err(DbError::connection_lost())
            }
        }
    }

    /// Ejecuta una operación corta en su propia tarea, que anota el estado resultante.
    async fn call(
        &mut self,
        work: impl for<'i> FnOnce(&'i mut Inner, State) -> BoxFuture<'i, DbResult<()>> + Send + 'static,
    ) -> DbResult<SessionState> {
        let mut inner = self.take().await?;
        let (sender, receiver) = oneshot::channel();
        let state = self.state.clone();
        self.link = Link::Busy(tokio::spawn(async move {
            let result = work(&mut inner, state).await;
            let _ = sender.send(result);
            inner
        }));
        receiver
            .await
            .unwrap_or_else(|_| Err(DbError::connection_lost()))?;
        Ok(self.state())
    }

    /// Anota si se ha perdido el servidor. Lo que se lee fuera de la sesión no afecta a su
    /// transacción.
    fn outside<T>(&self, result: Result<T, Error>) -> DbResult<T> {
        result.map_err(|error| {
            let error = translate(&error);
            if error.session == SessionState::Lost {
                self.state.set(SessionState::Lost);
            }
            DbError {
                session: self.state.get(),
                ..error
            }
        })
    }

    fn alive(&self) -> DbResult<()> {
        match self.state.get() {
            SessionState::Lost => Err(DbError::connection_lost()),
            _ => Ok(()),
        }
    }

    async fn documents(&self, database: &str, command: Document) -> Result<Vec<Document>, Error> {
        let database = self.client.database(database);
        let cursor = database.run_cursor_command(command).await?;
        cursor.try_collect().await
    }

    /// Si no se pueden ver todas, al menos la de la conexión.
    async fn every_database(&self) -> DbResult<Vec<Object>> {
        let command = doc! { "listDatabases": 1, "nameOnly": true };
        let admin = self.client.database("admin");
        let listed = match admin.run_command(command).await {
            Err(error) if code(&error) == Some(13) => Document::new(),
            other => self.outside(other)?,
        };
        let databases = listed.get_array("databases").into_iter().flatten();
        let names = databases.filter_map(|found| found.as_document()?.get_str("name").ok());
        let mut names: Vec<_> = names.map(str::to_owned).collect();
        if names.is_empty() {
            names.push(self.database.clone());
        }
        names.sort_unstable();
        let objects = names.into_iter().map(|name| Object {
            name,
            kind: ObjectKind::Catalog,
        });
        Ok(objects.collect())
    }

    async fn collections(&self, database: &str) -> DbResult<Vec<Object>> {
        let command =
            doc! { "listCollections": 1, "nameOnly": true, "authorizedCollections": true };
        let found = self.outside(self.documents(database, command).await)?;
        let objects = found.iter().filter_map(|info| {
            let name = info.get_str("name").ok()?;
            let kind = match info.get_str("type") {
                Ok("view") => ObjectKind::View,
                _ => ObjectKind::Collection,
            };
            (!name.starts_with("system.")).then(|| Object {
                name: name.to_owned(),
                kind,
            })
        });
        let mut objects: Vec<_> = objects.collect();
        objects.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(objects)
    }

    async fn sample(&self, database: &str, collection: &str) -> DbResult<Sample> {
        let database = self.client.database(database);
        let time = i32::try_from(SAMPLE_TIME.as_millis()).unwrap_or(i32::MAX);
        let random = doc! {
            "aggregate": collection,
            "pipeline": [{ "$sample": { "size": SAMPLE } }],
            "cursor": { "batchSize": SAMPLE },
            "maxTimeMS": time,
        };
        // Al azar puede tardar demasiado: entonces bastan los primeros.
        let first = doc! { "find": collection, "limit": SAMPLE };
        let sampled = match database.run_cursor_command(random).batch().await {
            Ok(cursor) => read_sample(cursor).await,
            Err(error) => Err(error),
        };
        self.outside(match sampled {
            Err(error) if code(&error) == Some(50) => {
                match database.run_cursor_command(first).batch().await {
                    Ok(cursor) => read_sample(cursor).await,
                    Err(error) => Err(error),
                }
            }
            other => other,
        })
    }

    /// Una vista no tiene índices, y una colección puede no existir aún.
    async fn indexes(&self, database: &str, collection: &str) -> DbResult<Vec<Document>> {
        let found = self.documents(database, doc! { "listIndexes": collection });
        match found.await {
            Err(error) if matches!(code(&error), Some(26 | 166)) => Ok(Vec::new()),
            other => self.outside(other),
        }
    }
}

async fn read_sample(mut cursor: RawBatchCursor) -> Result<Sample, Error> {
    let mut sample = Sample::default();
    while let Some(batch) = cursor.try_next().await? {
        for document in batch.doc_slices()? {
            if let Some(document) = document?.as_document() {
                sample.add(document);
            }
        }
    }
    Ok(sample)
}

fn unsupported(message: &str, session: SessionState) -> DbError {
    DbError::new(ErrorKind::Unsupported, message, session)
}

impl Session for MongoSession {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn state(&self) -> SessionState {
        self.state.get()
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(MongoCanceller(self.control.clone()))
    }

    fn execute<'a>(
        &'a mut self,
        request: Request,
    ) -> BoxFuture<'a, DbResult<Box<dyn ResultStream + 'a>>> {
        Box::pin(async move {
            let inner = self.take().await?;
            // Lo que no se entiende ni siquiera llega al servidor.
            let plan = match plan(&request.text) {
                Ok(plan) => plan,
                Err(problem) => {
                    self.link = Link::Idle(inner);
                    return Err(DbError {
                        position: Some(problem.range.start),
                        ..DbError::new(ErrorKind::Syntax, problem.message, self.state())
                    });
                }
            };
            let (state, control) = (self.state.clone(), self.control.clone());
            let (stream, task) = stream::start(inner, request.execution, plan, state, control);
            self.link = Link::Busy(task);
            let stream: Box<dyn ResultStream + 'a> = Box::new(stream);
            Ok(stream)
        })
    }

    fn transaction(&mut self, command: Transaction) -> BoxFuture<'_, DbResult<SessionState>> {
        Box::pin(async move {
            // Hay que saber cómo acabó la operación anterior.
            let inner = self.take().await?;
            self.link = Link::Idle(inner);
            let state = self.state();
            if self.capabilities.transactions.is_none() {
                let message = "Este servidor no admite transacciones: solo las hay en un \
                               conjunto de réplicas o en un clúster.";
                return Err(unsupported(message, state));
            }
            let refused = |message: &str| Err(DbError::new(ErrorKind::Server, message, state));
            match (command, state) {
                (Transaction::Begin, SessionState::Ready) => {
                    self.call(|inner, state| {
                        Box::pin(async move {
                            let started = inner.session.start_transaction().await;
                            started.map_err(|error| state.fail(translate(&error)))?;
                            state.set(SessionState::InTransaction);
                            Ok(())
                        })
                    })
                    .await
                }
                (Transaction::Begin, _) => refused("Ya hay una transacción abierta."),
                (Transaction::Commit, SessionState::FailedTransaction) => {
                    refused("La transacción falló: solo se puede revertir.")
                }
                (Transaction::Commit | Transaction::Rollback, SessionState::Ready) => Ok(state),
                (Transaction::Commit, _) => {
                    self.call(|inner, state| Box::pin(commit(inner, state)))
                        .await
                }
                (Transaction::Rollback, _) => {
                    self.call(|inner, state| {
                        Box::pin(async move {
                            // Si no llega, el servidor la descarta por su cuenta.
                            let _ = inner.session.abort_transaction().await;
                            state.set(SessionState::Ready);
                            Ok(())
                        })
                    })
                    .await
                }
                (
                    Transaction::Savepoint(_)
                    | Transaction::RollbackTo(_)
                    | Transaction::Release(_),
                    _,
                ) => Err(unsupported("MongoDB no tiene puntos de guardado.", state)),
            }
        })
    }

    fn ping(&mut self) -> BoxFuture<'_, DbResult<()>> {
        Box::pin(async {
            self.alive()?;
            let admin = self.client.database("admin");
            self.outside(admin.run_command(doc! { "ping": 1 }).await)?;
            Ok(())
        })
    }

    fn list<'a>(
        &'a mut self,
        parent: &'a [String],
        _: Option<Cursor>,
    ) -> BoxFuture<'a, DbResult<Listing>> {
        Box::pin(async move {
            self.alive()?;
            let objects = match parent {
                [] => self.every_database().await?,
                [database] => self.collections(database).await?,
                _ => Vec::new(),
            };
            Ok(Listing {
                objects,
                next: None,
                note: None,
            })
        })
    }

    fn fields<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Field>>> {
        Box::pin(async move {
            self.alive()?;
            match object {
                [database, collection] => Ok(self.sample(database, collection).await?.fields()),
                _ => Ok(Vec::new()),
            }
        })
    }

    fn keys<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Key>>> {
        Box::pin(async move {
            self.alive()?;
            let [database, collection] = object else {
                return Ok(Vec::new());
            };
            let indexes = self.indexes(database, collection).await?;
            let mut keys: Vec<_> = indexes.iter().filter_map(schema::key).collect();
            keys.sort_by_key(|key| key.kind);
            Ok(keys)
        })
    }

    fn table<'a>(&'a mut self, path: &'a [String]) -> BoxFuture<'a, DbResult<Table>> {
        Box::pin(async move {
            self.alive()?;
            let (mut kind, mut fields) = (None, Vec::new());
            if let [database, collection] = path {
                let command = doc! { "listCollections": 1, "filter": { "name": collection } };
                let found = self.outside(self.documents(database, command).await)?;
                kind = found
                    .first()
                    .and_then(|info| info.get_str("type").ok())
                    .map(str::to_owned);
                if kind.as_deref() == Some("collection") {
                    fields = self.sample(database, collection).await?.columns();
                }
            }
            edit::table(path, kind.as_deref(), fields, self.state())
        })
    }

    fn definition<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<String>> {
        Box::pin(async move {
            self.alive()?;
            let missing = || {
                let message = "La colección ya no existe.";
                DbError::new(ErrorKind::Server, message, self.state())
            };
            let [database, collection] = object else {
                return Err(missing());
            };
            let command = doc! { "listCollections": 1, "filter": { "name": collection } };
            let found = self.outside(self.documents(database, command).await)?;
            let info = found.first().ok_or_else(missing)?;
            let indexes = self.indexes(database, collection).await?;
            Ok(schema::definition(database, info, &indexes))
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let mut this = *self;
            if let Ok(inner) = this.take().await {
                // Al descartarla se revierte lo que tuviera a medias.
                drop(inner);
            }
            let Self { client, link, .. } = &mut this;
            *link = Link::Lost;
            client.clone().shutdown().await;
        })
    }
}

async fn commit(inner: &mut Inner, state: State) -> DbResult<()> {
    let Err(error) = inner.session.commit_transaction().await else {
        state.set(SessionState::Ready);
        return Ok(());
    };
    if error.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT) {
        state.set(SessionState::Lost);
        let message = "Se perdió la conexión al confirmar: no se sabe si los cambios se \
                       guardaron.";
        return Err(DbError::new(
            ErrorKind::OutcomeUnknown,
            message,
            SessionState::Lost,
        ));
    }
    // Ya no queda nada que revertir en el servidor, pero quien la abrió debe enterarse.
    Err(state.fail(translate(&error)))
}
