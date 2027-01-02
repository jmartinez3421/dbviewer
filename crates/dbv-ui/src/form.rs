//! Formulario de una conexión.

use std::path::PathBuf;

use dbv_app::connections::{Connections, Passwords};
use dbv_core::{
    connector::{Secret, Stage, Target, TestReport, Tunnel, TunnelAuth},
    profile::{Color, PasswordMode, Profile, SecretKind},
};
use dbv_driver_mongodb::uri;
use dbv_driver_redis::{sentinel, uri as redis};
use gpui_kit::{
    App, AppContext as _, Axis, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window,
    base::{self, TestSupportExt as _},
    component::{
        ActiveTheme as _, Disableable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        radio::{Radio, RadioGroup},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{icons, style};

const MONGODB: &str = "mongodb";
const REDIS: &str = "redis";
const SQLSERVER: &str = "sqlserver";

struct Engine {
    id: &'static str,
    label: &'static str,
    port: u16,
}

const ENGINES: [Engine; 5] = [
    Engine {
        id: "postgres",
        label: "PostgreSQL o Supabase",
        port: 5432,
    },
    Engine {
        id: "mysql",
        label: "MySQL",
        port: 3306,
    },
    Engine {
        id: SQLSERVER,
        label: "SQL Server",
        port: 1433,
    },
    Engine {
        id: MONGODB,
        label: "MongoDB",
        port: uri::PORT,
    },
    Engine {
        id: REDIS,
        label: "Redis",
        port: redis::PORT,
    },
];

const SSH_PORT: u16 = 22;

/// Valor de la opción `tls` de los conectores y su nombre.
const TLS: [(&str, &str); 4] = [
    ("verify-full", "Cifrar y comprobar el certificado"),
    ("require", "Cifrar sin comprobar"),
    ("disable", "Sin cifrar"),
    (
        PREFER,
        "Cifrar solo si el servidor lo admite, sin comprobar",
    ),
];

/// Solo lo entiende PostgreSQL. Va el último de la lista.
const PREFER: &str = "prefer";

/// Formas de entrar en el servidor SSH: identificador y nombre.
const SSH_AUTH: [(&str, &str); 3] = [
    ("ssh-agent", "Agente SSH"),
    ("ssh-key", "Clave privada"),
    ("ssh-password", "Contraseña"),
];

pub enum FormEvent {
    Saved,
    Closed,
}

enum Message {
    Info(String),
    Error(String),
}

pub struct ConnectionForm {
    connections: Connections,
    /// Conexión que se edita. También conserva lo que el formulario no muestra.
    profile: Profile,
    is_new: bool,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    database: Entity<InputState>,
    password: Entity<InputState>,
    authority: Entity<InputState>,
    /// Base de datos en la que está el usuario. Solo en MongoDB.
    auth_source: Entity<InputState>,
    replica_set: Entity<InputState>,
    /// Los servidores se buscan por DNS. Solo en MongoDB.
    srv: bool,
    /// Los servidores son Sentinel, que dicen cuál es el principal. Solo en Redis.
    sentinel: bool,
    /// Nombre del grupo que vigilan esos Sentinel.
    group: Entity<InputState>,
    /// El árbol enseña todas las bases de datos. Solo se elige en PostgreSQL y SQL
    /// Server: los demás ya lo hacen.
    all_databases: bool,
    ssh_host: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_user: Entity<InputState>,
    ssh_key: Entity<InputState>,
    ssh_secret: Entity<InputState>,
    /// Hay que pasar por un servidor SSH.
    tunnelled: bool,
    ssh_auth: usize,
    engine: usize,
    tls: usize,
    remember: bool,
    history: bool,
    production: bool,
    /// Sin elegir ninguno, el del motor.
    color: Option<Color>,
    messages: Vec<Message>,
    /// Prueba o guardado en curso. Al descartarla se ignora su resultado.
    working: Option<Task<()>>,
    _host: Subscription,
}

impl EventEmitter<FormEvent> for ConnectionForm {}

impl ConnectionForm {
    /// Sin `profile` crea una conexión.
    pub fn new(
        connections: Connections,
        profile: Option<Profile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_new = profile.is_none();
        let profile = profile.unwrap_or_else(|| Profile {
            id: Connections::new_id(),
            name: String::new(),
            engine: ENGINES[0].id.into(),
            target: Target {
                host: "localhost".into(),
                port: ENGINES[0].port,
                ..Target::default()
            },
            password: PasswordMode::Saved,
            history: true,
            production: false,
            color: None,
        });
        let target = &profile.target;
        let option = |name: &str| target.options.get(name).cloned().unwrap_or_default();
        let tunnel = target.tunnel.as_ref();
        let (ssh_auth, ssh_key) = match tunnel.map(|tunnel| &tunnel.auth) {
            None | Some(TunnelAuth::Agent) => (0, String::new()),
            Some(TunnelAuth::Key(path)) => (1, path.display().to_string()),
            Some(TunnelAuth::Password) => (2, String::new()),
        };
        let ssh_port = tunnel.map_or(SSH_PORT, |tunnel| tunnel.port).to_string();
        let host = SharedString::from(target.host.clone());
        let host = cx.new(|cx| InputState::new(window, cx).default_value(host));
        let pasted = Self::watch_uri(&host, window, cx);
        let mut input = |value: &str, masked: bool| {
            let value = SharedString::from(value.to_owned());
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .masked(masked)
            })
        };
        Self {
            name: input(&profile.name, false),
            host,
            port: input(&target.port.to_string(), false),
            user: input(&target.user, false),
            database: input(&target.database, false),
            password: input("", true),
            authority: input(&option("tls_ca"), false),
            auth_source: input(&option("auth_source"), false),
            replica_set: input(&option("replica_set"), false),
            srv: option("srv") == "true",
            sentinel: !option(sentinel::GROUP).is_empty(),
            group: input(&option(sentinel::GROUP), false),
            all_databases: target.shows_all_databases(),
            ssh_host: input(tunnel.map_or("", |tunnel| &tunnel.host), false),
            ssh_port: input(&ssh_port, false),
            ssh_user: input(tunnel.map_or("", |tunnel| &tunnel.user), false),
            ssh_key: input(&ssh_key, false),
            ssh_secret: input("", true),
            tunnelled: tunnel.is_some(),
            ssh_auth,
            engine: position(&ENGINES, |engine| engine.id == profile.engine),
            tls: position(&TLS, |(id, _)| *id == option("tls")),
            remember: profile.password == PasswordMode::Saved,
            history: profile.history,
            production: profile.production,
            color: profile.color,
            messages: Vec::new(),
            working: None,
            _host: pasted,
            connections,
            profile,
            is_new,
        }
    }

    fn choose_engine(&mut self, engine: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.change(|form| form.engine = engine, window, cx);
        if TLS[self.tls].0 == PREFER && !self.is_postgres() {
            self.tls = position(&TLS, |(id, _)| *id == "require");
        }
    }

    /// Reparte la cadena de conexión que se pegue en el servidor.
    fn watch_uri(
        host: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let mut before = host.read(cx).value().len();
        cx.subscribe_in(host, window, move |form, host, event, window, cx| {
            let length = host.read(cx).value().len();
            // Al escribirla letra a letra hay que esperar a que esté entera.
            let whole = match event {
                InputEvent::Change => length > before + 1,
                InputEvent::Blur => true,
                _ => false,
            };
            before = length;
            if whole && let Err(message) = form.read_uri(window, cx) {
                form.fail(message, cx);
            }
        })
    }

    fn is_postgres(&self) -> bool {
        ENGINES[self.engine].id == "postgres"
    }

    fn is_sqlserver(&self) -> bool {
        ENGINES[self.engine].id == SQLSERVER
    }

    fn is_mongo(&self) -> bool {
        ENGINES[self.engine].id == MONGODB
    }

    fn is_redis(&self) -> bool {
        ENGINES[self.engine].id == REDIS
    }

    /// Cada servidor lleva su puerto, o lo dice el DNS.
    fn has_port(&self, cx: &Context<Self>) -> bool {
        let several = self.text(&self.host, cx).contains(',');
        !(self.is_mongo() && (self.srv || several) || self.has_sentinel() && several)
    }

    fn has_sentinel(&self) -> bool {
        self.is_redis() && self.sentinel
    }

    /// El puerto habitual de lo elegido.
    fn usual_port(&self) -> u16 {
        match self.has_sentinel() {
            true => sentinel::PORT,
            false => ENGINES[self.engine].port,
        }
    }

    /// Cambia lo que decide el puerto habitual, y también el puerto si era ese.
    fn change(
        &mut self,
        change: impl FnOnce(&mut Self),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let usual = self.text(&self.port, cx) == self.usual_port().to_string();
        change(self);
        if usual {
            let port = self.usual_port().to_string();
            self.port
                .update(cx, |input, cx| input.set_value(port, window, cx));
        }
        cx.notify();
    }

    /// Si en el servidor hay una cadena de conexión, la reparte por los campos.
    fn read_uri(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let text = self.text(&self.host, cx);
        let (engine, (target, password)) = if uri::is_uri(&text) {
            (MONGODB, uri::parse(&text)?)
        } else if redis::is_uri(&text) {
            (REDIS, redis::parse(&text)?)
        } else {
            return Ok(());
        };
        let option = |name: &str| target.options.get(name).cloned().unwrap_or_default();
        self.engine = position(&ENGINES, |known| known.id == engine);
        self.tls = position(&TLS, |(id, _)| *id == option("tls"));
        self.srv = option("srv") == "true";
        self.sentinel = !option(sentinel::GROUP).is_empty();
        let mut fill = |input: &Entity<InputState>, text: String| {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        };
        fill(&self.port, target.port.to_string());
        fill(&self.authority, option("tls_ca"));
        fill(&self.auth_source, option("auth_source"));
        fill(&self.replica_set, option("replica_set"));
        fill(&self.group, option(sentinel::GROUP));
        fill(&self.host, target.host);
        fill(&self.user, target.user);
        fill(&self.database, target.database);
        if let Some(password) = password {
            fill(&self.password, password);
        }
        self.messages.clear();
        cx.notify();
        Ok(())
    }

    fn text(&self, input: &Entity<InputState>, cx: &Context<Self>) -> String {
        input.read(cx).value().trim().to_owned()
    }

    fn required(
        &self,
        input: &Entity<InputState>,
        message: &str,
        cx: &Context<Self>,
    ) -> Result<String, String> {
        let text = self.text(input, cx);
        match text.is_empty() {
            true => Err(message.to_owned()),
            false => Ok(text),
        }
    }

    fn port(&self, input: &Entity<InputState>, cx: &Context<Self>) -> Result<u16, String> {
        let port = self.text(input, cx).parse().ok().filter(|port| *port > 0);
        port.ok_or_else(|| "El puerto debe ser un número entre 1 y 65535.".into())
    }

    /// Lo escrito, o el primer dato que falta.
    fn read(&self, cx: &Context<Self>) -> Result<(Profile, Passwords), String> {
        let host = self.required(&self.host, "Escribe la dirección del servidor.", cx)?;
        // En un MongoDB de pruebas es habitual que no haya usuarios.
        let mut user = match self.is_mongo() || self.is_redis() {
            true => self.text(&self.user, cx),
            false => self.required(&self.user, "Escribe el usuario.", cx)?,
        };
        let secured = !self.password.read(cx).value().is_empty()
            || self.remember && self.keeps(SecretKind::Database, cx);
        if self.is_redis() && user.is_empty() && secured {
            // Muchos servidores de Redis solo tienen una contraseña, que es la de este.
            user = redis::USER.into();
        }
        let port = match self.has_port(cx) {
            true => self.port(&self.port, cx)?,
            false => self.usual_port(),
        };
        let database = self.text(&self.database, cx);
        let group = match self.has_sentinel() {
            true => self.required(&self.group, "Escribe el nombre del grupo de Sentinel.", cx)?,
            false => String::new(),
        };
        let tunnel = match self.tunnelled {
            true => Some(self.read_tunnel(cx)?),
            false => None,
        };

        let mut profile = self.profile.clone();
        profile.engine = ENGINES[self.engine].id.into();
        profile.name = self.text(&self.name, cx);
        if profile.name.is_empty() {
            profile.name = match database.as_str() {
                "" => host.clone(),
                number if self.is_redis() => match redis::number(number) {
                    Some(0) | None => host.clone(),
                    Some(number) => format!("db{number} en {host}"),
                },
                database => format!("{database} en {host}"),
            };
        }
        let options = &mut profile.target.options;
        options.insert("tls".into(), TLS[self.tls].0.into());
        match self.text(&self.authority, cx) {
            path if path.is_empty() || self.tls != 0 => options.remove("tls_ca"),
            path => options.insert("tls_ca".into(), expand(&path).display().to_string()),
        };
        let srv = if self.srv { "true" } else { "" };
        let only_mongo = [
            ("auth_source", self.text(&self.auth_source, cx)),
            ("replica_set", self.text(&self.replica_set, cx)),
            ("srv", srv.to_owned()),
        ];
        for (name, value) in only_mongo {
            match value.is_empty() || !self.is_mongo() {
                true => options.remove(name),
                false => options.insert(name.into(), value),
            };
        }
        match group.is_empty() {
            true => options.remove(sentinel::GROUP),
            false => options.insert(sentinel::GROUP.into(), group),
        };
        // En Redis las bases de datos no tienen nombre: viéndolas se sabe cuáles se usan.
        let all = match ENGINES[self.engine].id {
            // Sin elegir ninguna se entra en la del sistema, que no suele interesar.
            SQLSERVER => self.all_databases || database.is_empty(),
            "postgres" => self.all_databases,
            id => id == REDIS,
        };
        match all {
            true => options.insert(Target::ALL_DATABASES.into(), "true".into()),
            false => options.remove(Target::ALL_DATABASES),
        };
        profile.target.host = host;
        profile.target.port = port;
        profile.target.user = user;
        profile.target.database = database;
        profile.target.tunnel = tunnel;
        profile.password = match self.remember {
            true => PasswordMode::Saved,
            false => PasswordMode::Ask,
        };

        profile.history = self.history;
        profile.production = self.production;
        profile.color = self.color;

        let typed = |input: &Entity<InputState>, kind| {
            // Se toma tal cual: los espacios cuentan.
            let text = input.read(cx).value();
            let keep = text.is_empty() && self.remember && self.keeps(kind, cx);
            (!keep).then(|| Secret::new(text.to_string()))
        };
        let passwords = Passwords {
            database: typed(&self.password, SecretKind::Database),
            tunnel: typed(&self.ssh_secret, SecretKind::Tunnel),
        };
        Ok((profile, passwords))
    }

    fn read_tunnel(&self, cx: &Context<Self>) -> Result<Tunnel, String> {
        let host = "Escribe la dirección del servidor SSH.";
        let user = "Escribe el usuario del servidor SSH.";
        let auth = self.auth(cx);
        if auth == TunnelAuth::Key(PathBuf::new()) {
            return Err("Escribe dónde está la clave privada.".into());
        }
        let previous = self.profile.target.tunnel.as_ref();
        Ok(Tunnel {
            host: self.required(&self.ssh_host, host, cx)?,
            port: self.port(&self.ssh_port, cx)?,
            user: self.required(&self.ssh_user, user, cx)?,
            auth,
            known_hosts: previous.and_then(|tunnel| tunnel.known_hosts.clone()),
        })
    }

    fn auth(&self, cx: &Context<Self>) -> TunnelAuth {
        match self.ssh_auth {
            0 => TunnelAuth::Agent,
            1 => TunnelAuth::Key(expand(&self.text(&self.ssh_key, cx))),
            _ => TunnelAuth::Password,
        }
    }

    /// Dejar el campo vacío conserva el secreto guardado. El del túnel solo vale
    /// para la misma clave.
    fn keeps(&self, kind: SecretKind, cx: &Context<Self>) -> bool {
        let same = match (kind, &self.profile.target.tunnel) {
            (SecretKind::Database, _) => true,
            (SecretKind::Tunnel, Some(tunnel)) => tunnel.auth == self.auth(cx),
            (SecretKind::Tunnel, None) => false,
        };
        !self.is_new && same && self.profile.saved().contains(&kind)
    }

    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = self.read_uri(window, cx).and_then(|()| self.read(cx));
        let (profile, passwords) = match read {
            Ok(read) => read,
            Err(message) => return self.fail(message, cx),
        };
        self.messages = vec![Message::Info("Probando…".into())];
        let report = self.connections.test(profile, passwords);
        self.working = Some(cx.spawn(async move |form, cx| {
            let report = report.await;
            let _ = form.update(cx, |form, cx| {
                form.working = None;
                form.messages = match report {
                    Ok(report) => describe(&report),
                    Err(error) => vec![Message::Error(error.0)],
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = self.read_uri(window, cx).and_then(|()| self.read(cx));
        let (profile, passwords) = match read {
            Ok(read) => read,
            Err(message) => return self.fail(message, cx),
        };
        self.messages.clear();
        let saved = self.connections.save(profile, passwords);
        self.working = Some(cx.spawn(async move |form, cx| {
            let saved = saved.await;
            let _ = form.update(cx, |form, cx| {
                form.working = None;
                match saved {
                    Ok(()) => cx.emit(FormEvent::Saved),
                    Err(error) => form.fail(error.0, cx),
                }
            });
        }));
        cx.notify();
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.messages = vec![Message::Error(message)];
        cx.notify();
    }

    /// Supabase no conserva la sesión en ese puerto, y sin ella no hay
    /// transacciones ni cancelación fiables.
    fn uses_transaction_pooler(&self, cx: &Context<Self>) -> bool {
        self.is_postgres() && self.text(&self.port, cx) == "6543"
    }

    fn color(&self) -> Color {
        style::connection_color(ENGINES[self.engine].id, self.color)
    }

    /// Botones unidos, con el elegido sombreado.
    fn render_engines(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, radius, ring) = (theme.border, theme.radius, theme.ring);
        let (text, muted) = (theme.foreground, theme.muted_foreground);
        let (shade, hover) = (theme.secondary_active, theme.list_hover);
        let last = ENGINES.len() - 1;
        let buttons = ENGINES.iter().enumerate().map(|(index, engine)| {
            let chosen = index == self.engine;
            let color = match chosen {
                true => self.color(),
                false => style::connection_color(engine.id, None),
            };
            let form = cx.weak_entity();
            let icon = icons::engine(engine.id).size(px(18.));
            base::Radio::new(engine.id)
                .accessibility_label(engine.label)
                .set_position(index + 1, ENGINES.len())
                .checked(chosen)
                .on_change(move |_, _, window, cx| {
                    let _ = form.update(cx, |form, cx| form.choose_engine(index, window, cx));
                })
                .flex()
                .items_center()
                .gap_2()
                .h(px(34.))
                .px_2p5()
                .border_1()
                .border_color(border)
                // Entre dos botones hay una sola raya, y el elegido tiene las suyas enteras:
                // así se ve completo su borde cuando tiene el foco.
                .when(index > self.engine, |button| button.border_l_0())
                .when(index > 0 && index <= self.engine, |button| {
                    button.ml(px(-1.))
                })
                .when(index == 0, |button| button.rounded_l(radius))
                .when(index == last, |button| button.rounded_r(radius))
                .text_sm()
                .text_color(if chosen { text } else { muted })
                .map(|button| match chosen {
                    true => button.bg(shade).font_weight(FontWeight::MEDIUM),
                    false => button.cursor_pointer().hover(|button| button.bg(hover)),
                })
                .focus_visible(|button| button.border_color(ring))
                .child(icon.text_color(style::paint(color, cx)))
                .child(engine.label)
        });
        base::RadioGroup::new("engine")
            .axis(Axis::Horizontal)
            .flex()
            .children(buttons)
    }

    fn render_colors(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (muted, ring) = (cx.theme().muted_foreground, cx.theme().ring);
        let current = self.color();
        let colors = Color::ALL.into_iter().enumerate().map(|(index, color)| {
            let form = cx.weak_entity();
            let paint = style::paint(color, cx);
            base::Radio::new(("color", index))
                .accessibility_label(style::color_name(color))
                .set_position(index + 1, Color::ALL.len())
                .checked(color == current)
                .on_change(move |_, _, _, cx| {
                    let _ = form.update(cx, |form, cx| {
                        form.color = Some(color);
                        cx.notify();
                    });
                })
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded_full()
                .border_2()
                .border_color(paint.opacity(if color == current { 1. } else { 0. }))
                .cursor_pointer()
                .focus_visible(|swatch| swatch.border_color(ring))
                .child(div().size(px(14.)).rounded_full().bg(paint))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_sm().child("Color"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        base::RadioGroup::new("color")
                            .axis(Axis::Horizontal)
                            .flex()
                            .gap_1()
                            .children(colors),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(style::color_name(current)),
                    ),
            )
    }

    /// Lo que solo tiene MongoDB.
    fn render_mongo(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let source = "Base de datos del usuario (vacía: admin)";
        let replica_set = "Conjunto de réplicas (opcional)";
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                row()
                    .child(field("auth-source", source, &self.auth_source))
                    .child(field("replica-set", replica_set, &self.replica_set)),
            )
            .child(
                Checkbox::new("srv")
                    .label("Buscar los servidores por DNS (mongodb+srv, como en Atlas)")
                    .checked(self.srv)
                    .on_change(cx.listener(|form, checked, _, cx| {
                        form.srv = *checked;
                        cx.notify();
                    })),
            )
    }

    /// Lo que solo tiene Redis.
    fn render_redis(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let hint = "En «Servidor» van los Sentinel, separados por comas. Si piden contraseña, \
                    tiene que ser la misma que la de Redis.";
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                Checkbox::new("sentinel")
                    .label("Buscar el servidor principal con Redis Sentinel")
                    .checked(self.sentinel)
                    .on_change(cx.listener(|form, checked, window, cx| {
                        form.change(|form| form.sentinel = *checked, window, cx);
                    })),
            )
            .when(self.sentinel, |form| {
                form.child(div().text_sm().text_color(muted).child(hint))
                    .child(row().child(field("group", "Nombre del grupo", &self.group)))
            })
    }

    fn render_tunnel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let secret = match (self.keeps(SecretKind::Tunnel, cx), self.ssh_auth) {
            (true, _) => "Contraseña (vacía conserva la guardada)",
            (false, 1) => "Contraseña de la clave (vacía si no tiene)",
            (false, _) => "Contraseña del servidor SSH",
        };
        let hint = "La dirección de la base de datos se busca desde este servidor.";
        div()
            .flex()
            .flex_col()
            .gap_4()
            .pl_4()
            .border_l_1()
            .border_color(border)
            .child(div().text_sm().text_color(muted).child(hint))
            .child(
                row()
                    .child(field("ssh-host", "Servidor SSH", &self.ssh_host))
                    .child(
                        div()
                            .w(px(120.))
                            .child(field("ssh-port", "Puerto", &self.ssh_port)),
                    ),
            )
            .child(row().child(field("ssh-user", "Usuario", &self.ssh_user)))
            .child(
                RadioGroup::horizontal("ssh-auth")
                    .children(
                        SSH_AUTH
                            .iter()
                            .map(|(id, label)| Radio::new(*id).label(*label)),
                    )
                    .selected_index(Some(self.ssh_auth))
                    .on_change(cx.listener(|form, index, _, cx| {
                        form.ssh_auth = *index;
                        cx.notify();
                    })),
            )
            .when(self.ssh_auth == 1, |tunnel| {
                let label = "Archivo de la clave privada";
                tunnel.child(row().child(field("ssh-key-path", label, &self.ssh_key)))
            })
            .when(self.ssh_auth != 0, |tunnel| {
                tunnel.child(row().child(field("ssh-secret", secret, &self.ssh_secret)))
            })
    }
}

/// Admite `~` al principio, como el terminal.
fn expand(path: &str) -> PathBuf {
    let home = std::env::home_dir();
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => path.into(),
    }
}

fn position<T>(items: &[T], found: impl Fn(&T) -> bool) -> usize {
    items.iter().position(found).unwrap_or(0)
}

fn describe(report: &TestReport) -> Vec<Message> {
    let mut messages: Vec<_> = report
        .stages
        .iter()
        .map(|(stage, result)| {
            let stage_name = match stage {
                Stage::Tunnel => "Túnel SSH",
                Stage::Network => "Red",
                Stage::Tls => "Cifrado",
                Stage::Authentication => "Usuario y contraseña",
                Stage::Database => "Base de datos",
            };
            match result {
                Ok(()) => Message::Info(format!("✓ {stage_name}")),
                Err(error) => Message::Error(format!("✗ {stage_name}: {error}")),
            }
        })
        .collect();
    if report.is_ok() {
        messages.push(Message::Info("La conexión funciona.".into()));
    }
    if let Some((Stage::Tls, Err(_))) = report.stages.last() {
        let hint = "Si el certificado no es de una autoridad pública, indica su archivo. \
                    En un servidor de tu propio equipo puedes elegir «Cifrar sin comprobar» o, \
                    si no lo admite, «Sin cifrar».";
        messages.push(Message::Info(hint.into()));
    }
    messages
}

pub(crate) fn field(
    id: &'static str,
    label: &'static str,
    input: &Entity<InputState>,
) -> impl IntoElement + use<> {
    let input = Input::new(input).id(id).aria_label(label);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .gap_1()
        .child(div().text_sm().child(label))
        .child(if matches!(id, "password" | "ssh-secret") {
            input.mask_toggle()
        } else {
            input
        })
}

/// Título de un grupo de campos.
fn section(text: &'static str, cx: &App) -> gpui_kit::Div {
    let theme = cx.theme();
    div()
        .mt_1()
        .pt_3()
        .border_t_1()
        .border_color(theme.border)
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn row() -> gpui_kit::Div {
    div().flex().gap_3()
}

impl Render for ConnectionForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, danger, warning) = (theme.border, theme.danger, theme.warning);
        let (panel, muted) = (theme.title_bar, theme.muted_foreground);
        let (user, database) = match ENGINES[self.engine].id {
            MONGODB => ("Usuario (opcional)", "Base de datos"),
            REDIS => ("Usuario (opcional)", "Número de base de datos (vacío: 0)"),
            _ => ("Usuario", "Base de datos"),
        };
        let working = self.working.is_some();
        let title = if self.is_new {
            "Nueva conexión"
        } else {
            "Editar conexión"
        };
        let password = if self.keeps(SecretKind::Database, cx) {
            "Contraseña (vacía conserva la guardada)"
        } else {
            "Contraseña"
        };
        let fields = div()
            .id("form")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_6()
                    .w_full()
                    .max_w(px(640.))
                    .mx_auto()
                    .child(style::heading(title))
                    .child(
                        // Solo ocupa lo que necesita.
                        div().flex().child(self.render_engines(cx)),
                    )
                    .child(row().child(field("name", "Nombre (opcional)", &self.name)))
                    .child(self.render_colors(cx))
                    .child(
                        Checkbox::new("production")
                            .label("Es de producción: avisar antes de borrar o cambiar todo")
                            .checked(self.production)
                            .on_change(cx.listener(|form, checked, _, cx| {
                                form.production = *checked;
                                cx.notify();
                            })),
                    )
                    .child(section("Conexión", cx))
                    .child(row().child(field("host", "Servidor", &self.host)).when(
                        self.has_port(cx),
                        |row| {
                            let port = field("port", "Puerto", &self.port);
                            row.child(div().w(px(120.)).child(port))
                        },
                    ))
                    .when(self.is_mongo(), |form| {
                        let hint = "También puedes pegar aquí una cadena mongodb:// o \
                                    mongodb+srv:// y se rellena lo demás.";
                        form.child(div().text_sm().text_color(muted).child(hint))
                    })
                    .when(self.is_redis(), |form| {
                        let hint = "También puedes pegar aquí una cadena redis:// o rediss:// y \
                                    se rellena lo demás.";
                        form.child(div().text_sm().text_color(muted).child(hint))
                    })
                    .when(self.uses_transaction_pooler(cx), |form| {
                        form.child(div().text_sm().text_color(warning).child(
                            "El puerto 6543 de Supabase no conserva la sesión entre consultas. \
                             Usa el 5432 del mismo servidor.",
                        ))
                    })
                    .child(row().child(field("user", user, &self.user)).child(field(
                        "database",
                        database,
                        &self.database,
                    )))
                    .when(self.is_postgres() || self.is_sqlserver(), |form| {
                        form.child(
                            Checkbox::new("all-databases")
                                .label("Mostrar todas las bases de datos del servidor")
                                .checked(self.all_databases)
                                .on_change(cx.listener(|form, checked, _, cx| {
                                    form.all_databases = *checked;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(row().child(field("password", password, &self.password)))
                    .when(self.is_mongo(), |form| form.child(self.render_mongo(cx)))
                    .when(self.is_redis(), |form| form.child(self.render_redis(cx)))
                    .child(
                        Checkbox::new("remember")
                            .label("Guardar las contraseñas en el llavero")
                            .checked(self.remember)
                            .on_change(cx.listener(|form, checked, _, cx| {
                                form.remember = *checked;
                                cx.notify();
                            })),
                    )
                    .child(section("Seguridad", cx))
                    .child(
                        RadioGroup::vertical("tls")
                            .children(
                                TLS.iter()
                                    .filter(|(id, _)| *id != PREFER || self.is_postgres())
                                    .map(|(id, label)| Radio::new(*id).label(*label)),
                            )
                            .selected_index(Some(self.tls))
                            .on_change(cx.listener(|form, index, _, cx| {
                                form.tls = *index;
                                cx.notify();
                            })),
                    )
                    .when(self.tls == 0, |form| {
                        let label = match ENGINES[self.engine].id {
                            "postgres" => {
                                "Archivo de la autoridad (opcional, hace falta en Supabase)"
                            }
                            SQLSERVER => "Archivo del certificado del servidor (opcional)",
                            _ => "Archivo de la autoridad (opcional)",
                        };
                        form.child(row().child(field("authority", label, &self.authority)))
                    })
                    .child(
                        Checkbox::new("tunnel")
                            .label("Conectar a través de un servidor SSH")
                            .checked(self.tunnelled)
                            .on_change(cx.listener(|form, checked, _, cx| {
                                form.tunnelled = *checked;
                                cx.notify();
                            })),
                    )
                    .when(self.tunnelled, |form| form.child(self.render_tunnel(cx)))
                    .child(section("Este equipo", cx))
                    .child(
                        Checkbox::new("history")
                            .label("Guardar el historial de consultas en este equipo")
                            .checked(self.history)
                            .on_change(cx.listener(|form, checked, _, cx| {
                                form.history = *checked;
                                cx.notify();
                            })),
                    ),
            );
        // Siempre a la vista, por largo que sea el formulario.
        let footer = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .border_t_1()
            .border_color(border)
            .bg(panel)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w_full()
                    .max_w(px(640.))
                    .mx_auto()
                    .px_6()
                    .py_3()
                    .children(self.messages.iter().enumerate().map(|(index, message)| {
                        let (text, failed) = match message {
                            Message::Info(text) => (text, false),
                            Message::Error(text) => (text, true),
                        };
                        let text = SharedString::from(text.clone());
                        div()
                            .id(("message", index))
                            .role(Role::Status)
                            .test_support()
                            .aria_label(text.clone())
                            .text_sm()
                            .when(failed, |message| message.text_color(danger))
                            .child(text)
                    }))
                    .child(
                        row()
                            .child(
                                Button::new("save")
                                    .primary()
                                    .label("Guardar")
                                    .disabled(working)
                                    .on_click(
                                        cx.listener(|form, _, window, cx| form.save(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("test")
                                    .label("Probar")
                                    .disabled(working)
                                    .on_click(
                                        cx.listener(|form, _, window, cx| form.test(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("close").label("Cancelar").on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed)),
                                ),
                            ),
                    ),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(fields)
            .child(footer)
    }
}
