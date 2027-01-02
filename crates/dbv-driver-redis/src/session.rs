use std::{collections::HashSet, io, sync::Arc, time::Duration};

use dbv_core::{
    capabilities::{Cancellation, Capabilities, Level},
    connector::{
        BoxFuture, Canceller, Cursor, DbResult, Field, Key, Listing, Request, ResultStream,
        Session, SessionState, Transaction,
    },
    edit::Table,
    error::{DbError, ErrorKind},
    value::Value,
};
use dbv_rql::{
    commands::{Family, find},
    plan::{self, Expected, Order, Words, plan},
    source::{self, Source},
    write,
};
use tokio::{select, time::timeout};

use crate::{
    browse,
    cancel::{Control, RedisCanceller},
    connect::Access,
    edit,
    error::{lost, server},
    keys::{self, Tree, full_name, is_folder},
    link::Link,
    resp::{Head, Reply},
    rows::{self, Rows},
    stream::{Out, RedisStream},
};

/// Cada cuánto se insiste a una orden abandonada que sigue esperando.
const NUDGE: Duration = Duration::from_millis(500);

pub(crate) struct RedisSession {
    pub(crate) link: Link,
    access: Arc<Access>,
    control: Arc<Control>,
    state: SessionState,
    capabilities: Capabilities,
    pub(crate) database: u32,
    pub(crate) tree: Option<Tree>,
    cleanup: Cleanup,
    /// Cómo quedará la sesión cuando se lea lo que falta.
    coming: Option<SessionState>,
}

/// Lo que hay que deshacer antes de usar otra vez la conexión.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cleanup {
    None,
    /// Dejar de recibir mensajes, con la orden que toque.
    Unsubscribe(&'static str),
    /// Dejar de ver las órdenes de los demás.
    Reset,
    /// Ya se pidió: llegará esto cuando no quede nada anterior.
    Until(&'static str),
    Greet,
    Discard,
    Unwatch,
}

pub(crate) fn words(text: &[&str]) -> Words {
    text.iter().map(|word| word.as_bytes().to_vec()).collect()
}

impl RedisSession {
    pub(crate) fn new(link: Link, access: Arc<Access>, id: Option<i64>, database: u32) -> Self {
        Self {
            link,
            control: Control::new(access.clone(), id),
            access,
            state: SessionState::Ready,
            capabilities: Capabilities {
                // Las suyas no se pueden revertir ni ver a medias: solo ponen órdenes en cola.
                transactions: None,
                cancellation: Cancellation::OnServer,
                server_read_only: false,
                hierarchy: vec![Level::Schema],
                query_language: "redis",
            },
            database,
            tree: None,
            cleanup: Cleanup::None,
            coming: None,
        }
    }

    /// Anota que se ha perdido la conexión.
    pub(crate) fn read<T>(&mut self, result: io::Result<T>) -> DbResult<T> {
        result.map_err(|error| {
            self.state = SessionState::Lost;
            lost(&error)
        })
    }

    pub(crate) fn error(&self, kind: ErrorKind, message: impl Into<String>) -> DbError {
        DbError::new(kind, message, self.state)
    }

    fn cancelled(&self) -> DbError {
        self.error(ErrorKind::Cancelled, "Se ha cancelado.")
    }

    /// Falla si se ha pedido cancelar.
    pub(crate) fn check(&self) -> DbResult<()> {
        match self.control.is_cancelled() {
            true => Err(self.cancelled()),
            false => Ok(()),
        }
    }

    /// Deja la conexión lista: termina o descarta lo que dejara a medias la operación anterior.
    async fn prepare(&mut self) -> DbResult<()> {
        if self.state == SessionState::Lost {
            return Err(DbError::connection_lost());
        }
        self.control.end().await;
        self.tidy().await
    }

    async fn tidy(&mut self) -> DbResult<()> {
        // Detrás de una orden que los deja de recibir se pregunta algo: al llegar su
        // respuesta ya no quedan mensajes.
        match self.cleanup {
            Cleanup::Unsubscribe(order) => {
                self.link.send_quietly(&[order]);
                self.link.send_quietly(&["PING"]);
                self.cleanup = Cleanup::Until("PONG");
            }
            Cleanup::Reset => {
                self.link.send_quietly(&["RESET"]);
                self.cleanup = Cleanup::Until("RESET");
            }
            _ => {}
        }
        if let Cleanup::Until(last) = self.cleanup {
            loop {
                let frame = self.link.frame().await;
                match self.read(frame)? {
                    Reply::Status(text) if text == last => break,
                    Reply::Error(_) if last == "RESET" => {
                        // Un servidor antiguo no sabe volver atrás.
                        self.state = SessionState::Lost;
                        return Err(DbError::connection_lost());
                    }
                    _ => {}
                }
            }
            self.link.forget();
            self.cleanup = match last {
                "RESET" => Cleanup::Greet,
                _ => Cleanup::None,
            };
        }
        let drained = self.drain().await;
        self.read(drained)?;
        if let Some(state) = self.coming.take() {
            self.state = state;
        }
        match self.cleanup {
            Cleanup::Greet => {
                let greeted = self.access.greet(&mut self.link).await;
                if let Err((_, error)) = greeted {
                    self.state = SessionState::Lost;
                    return Err(error);
                }
            }
            Cleanup::Discard => drop(self.raw(&["DISCARD"]).await?),
            Cleanup::Unwatch => drop(self.raw(&["UNWATCH"]).await?),
            _ => {}
        }
        self.cleanup = Cleanup::None;
        Ok(())
    }

    /// Una orden abandonada puede seguir esperando algo que no llega.
    async fn drain(&mut self) -> io::Result<()> {
        loop {
            match timeout(NUDGE, self.link.drain()).await {
                Ok(drained) => return drained,
                Err(_) => self.control.unblock().await,
            }
        }
    }

    /// La respuesta a una orden, aunque sea un error.
    pub(crate) async fn raw(&mut self, words: &[impl AsRef<[u8]>]) -> DbResult<Reply> {
        self.link.send(words);
        let reply = self.link.reply().await;
        self.read(reply)
    }

    pub(crate) async fn ask(&mut self, words: &[impl AsRef<[u8]>]) -> DbResult<Reply> {
        match self.raw(words).await? {
            Reply::Error(message) => Err(server(&message, self.state)),
            reply => Ok(reply),
        }
    }

    /// Las respuestas a varias órdenes que se envían juntas.
    pub(crate) async fn all(&mut self, orders: &[Words]) -> DbResult<Vec<Reply>> {
        for order in orders {
            self.link.send(order);
        }
        let mut replies = Vec::with_capacity(orders.len());
        for _ in orders {
            let reply = self.link.reply().await;
            replies.push(self.read(reply)?);
        }
        Ok(replies)
    }

    /// Lo que se lee para el árbol acabaría en la cola de la transacción.
    async fn outside(&mut self) -> DbResult<()> {
        self.prepare().await?;
        match self.state {
            SessionState::Ready => Ok(()),
            _ => {
                let message = "Hay órdenes en cola: haz antes EXEC o DISCARD.";
                Err(self.error(ErrorKind::Unsupported, message))
            }
        }
    }

    async fn run(&mut self, orders: Vec<Order>, out: &mut Out) -> DbResult<()> {
        if let [order] = orders.as_slice()
            && order.checks.is_empty()
        {
            return self.single(&order.commands[0], out).await;
        }
        if self.state != SessionState::Ready {
            let message = "Una orden con condiciones usa su propia transacción: haz antes EXEC \
                           o DISCARD.";
            return Err(self.error(ErrorKind::Unsupported, message));
        }
        self.together(&orders, out).await
    }

    async fn single(&mut self, words: &Words, out: &mut Out) -> DbResult<()> {
        let name = find(words).map_or_else(
            || String::from_utf8_lossy(&words[0]).to_ascii_uppercase(),
            |command| command.name.to_owned(),
        );
        let refused = match name.as_str() {
            "SELECT" => "Cada pestaña trabaja con una base de datos. Elígela arriba, en la barra.",
            "HELLO" | "RESET" | "CLIENT REPLY" | "QUIT" | "SYNC" | "PSYNC" => {
                "Esta orden cambiaría la conexión que usa la aplicación."
            }
            _ => "",
        };
        if !refused.is_empty() {
            return Err(self.error(ErrorKind::Unsupported, refused));
        }
        let ready = self.state == SessionState::Ready;
        match name.as_str() {
            "SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "MONITOR" if ready => {
                return self.listen(&name, words, out).await;
            }
            "KEYS" if ready && words.len() == 2 => return browse::run(self, &words[1], out).await,
            _ => {}
        }
        let source = source::of(words).filter(|_| ready);
        self.coming = match name.as_str() {
            "MULTI" => Some(SessionState::InTransaction),
            "EXEC" | "DISCARD" => Some(SessionState::Ready),
            _ => None,
        };
        self.link.send(words);
        let head = self.link.start().await;
        match self.read(head)? {
            Head::Whole => {
                let reply = self.link.reply().await;
                let reply = self.read(reply)?;
                self.whole(&name, words, source, reply, out).await
            }
            head => {
                if let Some(state) = self.coming.take() {
                    self.state = state;
                }
                self.parts(&name, words, source, head, out).await
            }
        }
    }

    /// Una respuesta que no es una lista.
    async fn whole(
        &mut self,
        name: &str,
        words: &Words,
        source: Option<Source>,
        reply: Reply,
        out: &mut Out,
    ) -> DbResult<()> {
        let coming = self.coming.take();
        let queued = self.state == SessionState::InTransaction;
        match &reply {
            Reply::Error(message) => {
                if name == "EXEC" && message.starts_with("EXECABORT") {
                    self.state = SessionState::Ready;
                } else if queued && !matches!(name, "MULTI" | "WATCH") {
                    // El servidor ya no hará ninguna.
                    self.state = SessionState::FailedTransaction;
                }
                return Err(server(message, self.state));
            }
            Reply::Status(text) if queued && text == "QUEUED" => {
                out.notice("En cola: se hará con EXEC.").await;
                out.done(None).await;
                return Ok(());
            }
            _ => {}
        }
        if let Some(state) = coming {
            self.state = state;
        }
        if name == "EXEC" {
            out.notice("No se ha hecho nada: ha cambiado alguna clave vigilada.")
                .await;
            out.done(Some(0)).await;
            return Ok(());
        }
        let affected = rows::affected(name, words, &reply);
        let is_ok = matches!(&reply, Reply::Status(text) if text == "OK");
        if is_ok || affected.is_some() && !matches!(reply, Reply::Bulk(_)) {
            out.done(affected).await;
            return Ok(());
        }
        if name == "INFO" {
            return self.table(rows::info(&reply), out).await;
        }
        if source.is_some() && reply == Reply::Nil {
            out.notice("Esa clave no existe.").await;
        }
        out.open(rows::single(source.as_ref())).await;
        let is_json = source.is_some_and(|source| source.family == Family::Json);
        let value = match rows::value(reply) {
            Value::Text(text) if is_json => Value::Json(text),
            value => value,
        };
        out.row(vec![value]).await;
        out.close().await;
        out.done(affected).await;
        Ok(())
    }

    async fn table(&mut self, table: rows::Table, out: &mut Out) -> DbResult<()> {
        if let Some(notice) = table.notice {
            out.notice(notice).await;
        }
        out.open(table.columns).await;
        for row in table.rows {
            out.row(row).await;
        }
        out.close().await;
        out.done(None).await;
        Ok(())
    }

    /// El siguiente elemento de una lista, si no se cancela antes.
    async fn item(&mut self) -> DbResult<Option<Reply>> {
        let item = select! {
            biased;
            () = self.control.cancelled() => return Err(self.cancelled()),
            item = self.link.item() => item,
        };
        self.read(item)
    }

    async fn parts(
        &mut self,
        name: &str,
        words: &Words,
        source: Option<Source>,
        head: Head,
        out: &mut Out,
    ) -> DbResult<()> {
        if matches!(name, "SCAN" | "HSCAN" | "SSCAN" | "ZSCAN") {
            let mut items = Vec::new();
            while let Some(item) = self.item().await? {
                items.push(item);
            }
            return self
                .table(rows::scanned(name, Reply::List(items)), out)
                .await;
        }
        let mut rows = Rows::new(name, words, source.as_ref(), head);
        if source.is_some() && matches!(head, Head::List(0) | Head::Map(0)) {
            out.notice("No hay nada: la clave no existe o no tiene nada en ese tramo.")
                .await;
        }
        out.open(std::mem::take(&mut rows.columns)).await;
        while let Some(item) = self.item().await? {
            if let Some(row) = rows.push(item) {
                out.row(row).await;
            }
        }
        out.close().await;
        out.done(None).await;
        Ok(())
    }

    /// Enseña lo que vaya llegando hasta que se cancele.
    async fn listen(&mut self, name: &str, words: &Words, out: &mut Out) -> DbResult<()> {
        self.link.send_quietly(words);
        let (cleanup, columns) = match name {
            "MONITOR" => (Cleanup::Reset, rows::orders()),
            "SUBSCRIBE" => (Cleanup::Unsubscribe("UNSUBSCRIBE"), rows::messages(false)),
            "PSUBSCRIBE" => (Cleanup::Unsubscribe("PUNSUBSCRIBE"), rows::messages(true)),
            _ => (Cleanup::Unsubscribe("SUNSUBSCRIBE"), rows::messages(false)),
        };
        self.cleanup = cleanup;
        let mut count = 0;
        loop {
            let frame = select! {
                biased;
                () = self.control.cancelled() => return Err(self.cancelled()),
                frame = self.link.frame() => frame,
            };
            let row = match self.read(frame)? {
                Reply::Error(message) => return Err(server(&message, self.state)),
                Reply::Status(text) if name == "MONITOR" && text != "OK" => {
                    Some(vec![Value::Text(text)])
                }
                Reply::Status(_) => None,
                message => {
                    let mut parts = message.items().into_iter();
                    let kind = parts.next().map(|kind| kind.text()).unwrap_or_default();
                    kind.ends_with("message")
                        .then(|| parts.map(rows::value).collect())
                }
            };
            if count == 0 {
                out.notice("Escuchando. Cancela para terminar.").await;
                out.open(columns.clone()).await;
            }
            count += 1;
            if let Some(row) = row {
                out.row(row).await;
            }
            if !self.link.has_input() {
                out.flush().await;
            }
        }
    }

    /// Hace varias órdenes en una sola transacción, si se cumple lo que piden.
    async fn together(&mut self, orders: &[Order], out: &mut Out) -> DbResult<()> {
        let several = orders.len() > 1;
        // Otro puede cambiar algo justo entre la comprobación y el cambio.
        for _ in 0..3 {
            if let Some(failed) = self.unmet(orders).await? {
                let message = "No se ha hecho nada: lo que había ha cambiado, o ya existía.";
                if several {
                    return Err(DbError {
                        position: Some(failed.start),
                        ..self.error(ErrorKind::Conflict, message)
                    });
                }
                out.notice(message).await;
                out.done(Some(0)).await;
                return Ok(());
            }
            self.check()?;
            self.cleanup = Cleanup::Discard;
            let mut all = vec![words(&["MULTI"])];
            let mut owners = vec![&orders[0]];
            for order in orders {
                all.extend(order.commands.iter().cloned());
                owners.extend(order.commands.iter().map(|_| order));
            }
            all.push(words(&["EXEC"]));
            let mut replies = self.all(&all).await?;
            self.cleanup = Cleanup::None;
            let done = replies.pop().unwrap_or(Reply::Nil);
            let failed = |replies: &[Reply], owners: &[&Order]| {
                let mut all = replies.iter().zip(owners);
                all.find_map(|(reply, order)| match reply {
                    Reply::Error(message) => Some((message.clone(), order.start)),
                    _ => None,
                })
            };
            // Si alguna ni siquiera se entiende, no se hace ninguna.
            if let Some((message, start)) = failed(&replies, &owners) {
                return Err(DbError {
                    position: several.then_some(start),
                    ..server(&message, self.state)
                });
            }
            if done == Reply::Nil {
                continue;
            }
            if let Reply::Error(message) = done {
                return Err(server(&message, self.state));
            }
            if let Some((message, start)) = failed(&done.items(), &owners[1..]) {
                let error = server(&message, self.state);
                let more = " Redis no deshace las demás órdenes que iban con esta.";
                let rest = if replies.len() > 2 { more } else { "" };
                return Err(DbError {
                    position: several.then_some(start),
                    message: format!("{}{rest}", error.message),
                    ..error
                });
            }
            out.done(Some(orders.len() as u64)).await;
            return Ok(());
        }
        let message = "Las claves cambian todo el rato: no se ha podido hacer.";
        Err(self.error(ErrorKind::Conflict, message))
    }

    /// Vigila las claves y busca la primera orden cuyas condiciones no se cumplen.
    async fn unmet<'o>(&mut self, orders: &'o [Order]) -> DbResult<Option<&'o Order>> {
        let checks = || {
            let all = orders.iter();
            all.flat_map(|order| order.checks.iter().map(move |check| (order, check)))
        };
        let mut watched = HashSet::new();
        let mut all = vec![words(&["WATCH"])];
        for (_, check) in checks() {
            let Some(key) = plan::key(&check.command) else {
                let message = "Solo se pueden comprobar órdenes que leen una clave.";
                return Err(self.error(ErrorKind::Unsupported, message));
            };
            if watched.insert(key) {
                all[0].push(key.to_vec());
            }
        }
        if watched.is_empty() {
            return Ok(None);
        }
        self.cleanup = Cleanup::Unwatch;
        all.extend(checks().map(|(_, check)| check.command.clone()));
        let replies = self.all(&all).await?;
        // Dos órdenes que piden lo mismo se pisarían.
        let mut seen = HashSet::new();
        for ((order, check), reply) in checks().zip(&replies[1..]) {
            if let Reply::Error(message) = reply {
                return Err(DbError {
                    position: (orders.len() > 1).then_some(order.start),
                    ..server(message, self.state)
                });
            }
            if !meets(reply, &check.expected) || !seen.insert(check) {
                return Ok(Some(order));
            }
        }
        Ok(None)
    }

    async fn commit(&mut self) -> DbResult<()> {
        self.coming = Some(SessionState::Ready);
        let reply = self.raw(&["EXEC"]).await?;
        self.coming = None;
        self.state = SessionState::Ready;
        match reply {
            Reply::Error(message) => Err(server(&message, self.state)),
            Reply::Nil => {
                let message = "No se ha hecho nada: ha cambiado alguna clave vigilada.";
                Err(self.error(ErrorKind::Conflict, message))
            }
            done => {
                let mut all = done.items().into_iter();
                let error = all.find_map(|reply| match reply {
                    Reply::Error(message) => Some(server(&message, self.state)),
                    _ => None,
                });
                error.map_or(Ok(()), Err)
            }
        }
    }
}

/// Un número vale igual se escriba como se escriba.
fn meets(reply: &Reply, expected: &Expected) -> bool {
    let (found, expected) = match (reply.bytes(), expected) {
        (None, expected) => return *reply == Reply::Nil && *expected == Expected::Nil,
        (Some(_), Expected::Nil) => return false,
        (Some(found), Expected::Value(value)) => (found, value),
    };
    let number = || {
        let expected = std::str::from_utf8(expected).ok()?.parse::<f64>().ok()?;
        Some(match reply {
            Reply::Double(number) => *number == expected,
            _ => false,
        })
    };
    found == *expected || number().unwrap_or(false)
}

impl Session for RedisSession {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn state(&self) -> SessionState {
        self.state
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(RedisCanceller(self.control.clone()))
    }

    fn execute<'a>(
        &'a mut self,
        request: Request,
    ) -> BoxFuture<'a, DbResult<Box<dyn ResultStream + 'a>>> {
        Box::pin(async move {
            self.prepare().await?;
            let orders = plan(&request.text).map_err(|problem| DbError {
                position: Some(problem.range.start),
                ..self.error(ErrorKind::Syntax, problem.message)
            })?;
            self.control.begin(request.execution);
            let stream = RedisStream::new(move |mut out| async move {
                let result = self.run(orders, &mut out).await;
                let tidied = match self.state {
                    SessionState::Lost => Ok(()),
                    _ if self.cleanup == Cleanup::None => Ok(()),
                    _ => self.tidy().await,
                };
                self.control.end().await;
                result.and(tidied).map(|()| self.state)
            });
            Ok(Box::new(stream) as Box<dyn ResultStream + 'a>)
        })
    }

    fn transaction(&mut self, command: Transaction) -> BoxFuture<'_, DbResult<SessionState>> {
        Box::pin(async move {
            self.prepare().await?;
            match (command, self.state) {
                (Transaction::Commit | Transaction::Rollback, SessionState::Ready) => {}
                (Transaction::Commit, SessionState::FailedTransaction) => {
                    let message = "Una de las órdenes en cola tiene un error: solo se puede \
                                   descartar.";
                    return Err(self.error(ErrorKind::Server, message));
                }
                (Transaction::Commit, _) => self.commit().await?,
                (Transaction::Rollback, _) => {
                    self.coming = Some(SessionState::Ready);
                    self.raw(&["DISCARD"]).await?;
                    self.coming = None;
                    self.state = SessionState::Ready;
                }
                _ => {
                    let message = "En Redis no se abre una transacción así: escribe MULTI, las \
                                   órdenes y EXEC.";
                    return Err(self.error(ErrorKind::Unsupported, message));
                }
            }
            Ok(self.state)
        })
    }

    fn ping(&mut self) -> BoxFuture<'_, DbResult<()>> {
        Box::pin(async {
            self.prepare().await?;
            // Dentro de una transacción se quedaría en la cola.
            if self.state == SessionState::Ready {
                self.raw(&["PING"]).await?;
            }
            Ok(())
        })
    }

    fn databases(&mut self) -> BoxFuture<'_, DbResult<Vec<String>>> {
        Box::pin(async {
            self.outside().await?;
            let reply = self.raw(&["INFO", "keyspace"]).await?;
            let text = reply.text();
            let found = text.lines().filter_map(|line| {
                let (name, _) = line.split_once(':')?;
                name.strip_prefix("db")?.parse().ok()
            });
            let mut all: Vec<u32> = found.chain([0, self.database]).collect();
            all.sort_unstable();
            all.dedup();
            Ok(all.iter().map(|number| format!("db{number}")).collect())
        })
    }

    fn list<'a>(
        &'a mut self,
        parent: &'a [String],
        cursor: Option<Cursor>,
    ) -> BoxFuture<'a, DbResult<Listing>> {
        Box::pin(async move {
            self.outside().await?;
            if !parent.is_empty() && !is_folder(parent) {
                return Ok(Listing {
                    objects: Vec::new(),
                    next: None,
                    note: None,
                });
            }
            keys::list(self, &parent.concat(), cursor).await
        })
    }

    fn fields<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Field>>> {
        Box::pin(async move {
            self.outside().await?;
            keys::fields(self, &full_name(object)).await
        })
    }

    fn keys<'a>(&'a mut self, _: &'a [String]) -> BoxFuture<'a, DbResult<Vec<Key>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn table<'a>(&'a mut self, origin: &'a [String]) -> BoxFuture<'a, DbResult<Table>> {
        Box::pin(async move {
            if let [mark, name] = origin
                && let Some(family) = edit::marked(mark)
            {
                return Ok(edit::table(family, name.clone()));
            }
            if origin.is_empty() || is_folder(origin) {
                let name = origin.concat();
                return Ok(edit::table(Family::Other, name));
            }
            self.outside().await?;
            let key = full_name(origin);
            let kind = self.ask(&[b"TYPE", &key[..]]).await?.text();
            match keys::family(&kind) {
                Some(family) => Ok(edit::table(family, write::name(&key))),
                None if kind == "none" => {
                    Err(self.error(ErrorKind::Server, "Esa clave ya no existe."))
                }
                None => {
                    let message = format!("Las claves de tipo {kind} no se pueden cambiar aquí.");
                    Err(self.error(ErrorKind::Unsupported, message))
                }
            }
        })
    }

    fn definition<'a>(&'a mut self, object: &'a [String]) -> BoxFuture<'a, DbResult<String>> {
        Box::pin(async move {
            self.outside().await?;
            keys::definition(self, &full_name(object)).await
        })
    }

    fn close(self: Box<Self>) -> BoxFuture<'static, ()> {
        // Al cerrarse, el servidor descarta lo que estuviera en cola.
        Box::pin(async move { drop(self) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_the_same_however_it_is_written() {
        let value = |text: &str| Expected::Value(text.into());
        assert!(meets(
            &Reply::Double(1e21),
            &value("1000000000000000000000")
        ));
        assert!(meets(&Reply::Int(0), &value("0")));
        assert!(!meets(&Reply::Bulk(b"1.0".to_vec()), &value("1")));
        assert!(meets(&Reply::Nil, &Expected::Nil));
        assert!(!meets(&Reply::Bulk(Vec::new()), &Expected::Nil));
    }
}
