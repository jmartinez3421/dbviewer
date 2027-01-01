//! Formulario de una conexión.

use dbv_app::connections::Connections;
use dbv_core::{
    connector::{Secret, Stage, Target, TestReport},
    profile::{PasswordMode, Profile},
};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, Window,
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

/// Valor de la opción `tls` de los conectores y su nombre.
const TLS: [(&str, &str); 3] = [
    ("verify-full", "Cifrar y comprobar el certificado"),
    ("require", "Cifrar sin comprobar"),
    ("disable", "Sin cifrar"),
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
    engine: usize,
    tls: usize,
    remember: bool,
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
        });
        let target = &profile.target;
        let option = |name: &str| target.options.get(name).cloned().unwrap_or_default();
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
            engine: position(&ENGINES, |engine| engine.id == profile.engine),
            tls: position(&TLS, |(id, _)| *id == option("tls")),
            remember: profile.password == PasswordMode::Saved,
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

    /// Lo escrito, o el primer dato que falta.
    fn read(&self, cx: &Context<Self>) -> Result<(Profile, Option<Secret>), String> {
        let required = |input, message: &str| {
            let text = self.text(input, cx);
            if text.is_empty() {
                return Err(message.to_owned());
            }
            Ok(text)
        };
        let host = required(&self.host, "Escribe la dirección del servidor.")?;
        let user = required(&self.user, "Escribe el usuario.")?;
        let port = self.text(&self.port, cx).parse().ok().filter(|p| *p > 0);
        let port: u16 = port.ok_or("El puerto debe ser un número entre 1 y 65535.")?;
        let database = self.text(&self.database, cx);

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
            path => options.insert("tls_ca".into(), path),
        };
        profile.target.host = host;
        profile.target.port = port;
        profile.target.user = user;
        profile.target.database = database;

        // La contraseña se toma tal cual: los espacios cuentan.
        let password = self.password.read(cx).value();
        let was_saved = !self.is_new && self.profile.password == PasswordMode::Saved;
        let keep = password.is_empty() && was_saved && self.remember;
        profile.password = match self.remember {
            true => PasswordMode::Saved,
            false => PasswordMode::Ask,
        };
        Ok((profile, (!keep).then(|| Secret::new(password.to_string()))))
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let (profile, password) = match self.read(cx) {
            Ok(read) => read,
            Err(message) => return self.fail(message, cx),
        };
        self.messages = vec![Message::Info("Probando…".into())];
        let report = self.connections.test(profile, password);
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
        let (profile, password) = match self.read(cx) {
            Ok(read) => read,
            Err(message) => return self.fail(message, cx),
        };
        self.messages.clear();
        let saved = self.connections.save(profile, password);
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

fn field(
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
        .child(if id == "password" {
            input.mask_toggle()
        } else {
            input
        })
}

fn row() -> gpui_kit::Div {
    div().flex().gap_3()
}

impl Render for ConnectionForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (danger, warning) = (cx.theme().danger, cx.theme().warning);
        let working = self.working.is_some();
        let title = if self.is_new {
            "Nueva conexión"
        } else {
            "Editar conexión"
        };
        let password = if !self.is_new && self.profile.password == PasswordMode::Saved {
            "Contraseña (vacía conserva la guardada)"
        } else {
            "Contraseña"
        };
        div().id("form").size_full().overflow_y_scroll().child(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .p_6()
                .max_w(px(640.))
                .child(div().text_xl().child(title))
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
                        .label("Guardar la contraseña en el llavero")
                        .checked(self.remember)
                        .on_change(cx.listener(|form, checked, _, cx| {
                            form.remember = *checked;
                            cx.notify();
                        })),
                )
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
                        .child(
                            Button::new("close")
                                .label("Cancelar")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Closed))),
                        ),
                )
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
                })),
        )
    }
}
