//! Formulario de una conexión.

use std::path::PathBuf;

use dbv_app::connections::{Connections, Passwords};
use dbv_core::{
    connector::{Secret, Stage, Target, TestReport, Tunnel, TunnelAuth},
    profile::{PasswordMode, Profile, SecretKind},
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, Window,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputState},
        radio::{Radio, RadioGroup},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::style;

struct Engine {
    id: &'static str,
    label: &'static str,
    port: u16,
}

const ENGINES: [Engine; 2] = [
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
];

const SSH_PORT: u16 = 22;

/// Valor de la opción `tls` de los conectores y su nombre.
const TLS: [(&str, &str); 3] = [
    ("verify-full", "Cifrar y comprobar el certificado"),
    ("require", "Cifrar sin comprobar"),
    ("disable", "Sin cifrar"),
];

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
    messages: Vec<Message>,
    /// Prueba o guardado en curso. Al descartarla se ignora su resultado.
    working: Option<Task<()>>,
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
            host: input(&target.host, false),
            port: input(&target.port.to_string(), false),
            user: input(&target.user, false),
            database: input(&target.database, false),
            password: input("", true),
            authority: input(&option("tls_ca"), false),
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
            messages: Vec::new(),
            working: None,
            connections,
            profile,
            is_new,
        }
    }

    fn choose_engine(&mut self, engine: usize, window: &mut Window, cx: &mut Context<Self>) {
        // El puerto solo cambia si era el habitual del otro motor.
        if self.text(&self.port, cx) == ENGINES[self.engine].port.to_string() {
            let port = ENGINES[engine].port.to_string();
            self.port
                .update(cx, |input, cx| input.set_value(port, window, cx));
        }
        self.engine = engine;
        cx.notify();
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
        let user = self.required(&self.user, "Escribe el usuario.", cx)?;
        let port = self.port(&self.port, cx)?;
        let database = self.text(&self.database, cx);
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
                database => format!("{database} en {host}"),
            };
        }
        let options = &mut profile.target.options;
        options.insert("tls".into(), TLS[self.tls].0.into());
        match self.text(&self.authority, cx) {
            path if path.is_empty() || self.tls != 0 => options.remove("tls_ca"),
            path => options.insert("tls_ca".into(), expand(&path).display().to_string()),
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

    fn test(&mut self, cx: &mut Context<Self>) {
        let (profile, passwords) = match self.read(cx) {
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

    fn save(&mut self, cx: &mut Context<Self>) {
        let (profile, passwords) = match self.read(cx) {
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
        ENGINES[self.engine].id == "postgres" && self.text(&self.port, cx) == "6543"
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
                    En un servidor de tu propio equipo puedes elegir «Sin cifrar».";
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
        let panel = theme.title_bar;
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
                        RadioGroup::horizontal("engine")
                            .children(
                                ENGINES
                                    .iter()
                                    .map(|engine| Radio::new(engine.id).label(engine.label)),
                            )
                            .selected_index(Some(self.engine))
                            .on_change(cx.listener(|form, index, window, cx| {
                                form.choose_engine(*index, window, cx);
                            })),
                    )
                    .child(row().child(field("name", "Nombre (opcional)", &self.name)))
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
                    .child(
                        row()
                            .child(field("host", "Servidor", &self.host))
                            .child(div().w(px(120.)).child(field("port", "Puerto", &self.port))),
                    )
                    .when(self.uses_transaction_pooler(cx), |form| {
                        form.child(div().text_sm().text_color(warning).child(
                            "El puerto 6543 de Supabase no conserva la sesión entre consultas. \
                             Usa el 5432 del mismo servidor.",
                        ))
                    })
                    .child(
                        row()
                            .child(field("user", "Usuario", &self.user))
                            .child(field("database", "Base de datos", &self.database)),
                    )
                    .child(row().child(field("password", password, &self.password)))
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
                            .children(TLS.iter().map(|(id, label)| Radio::new(*id).label(*label)))
                            .selected_index(Some(self.tls))
                            .on_change(cx.listener(|form, index, _, cx| {
                                form.tls = *index;
                                cx.notify();
                            })),
                    )
                    .when(self.tls == 0, |form| {
                        let label = "Archivo de la autoridad (opcional, hace falta en Supabase)";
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
        let footer =
            div()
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
                                        .on_click(cx.listener(|form, _, _, cx| form.save(cx))),
                                )
                                .child(
                                    Button::new("test")
                                        .label("Probar")
                                        .disabled(working)
                                        .on_click(cx.listener(|form, _, _, cx| form.test(cx))),
                                )
                                .child(Button::new("close").label("Cancelar").on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed)),
                                )),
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
