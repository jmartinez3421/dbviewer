//! Ventana principal: la lista de conexiones y lo que se abre desde ella.

use dbv_app::connections::{Connections, Opened, Passwords, Source};
use dbv_core::{
    connector::Secret,
    profile::{Profile, SecretKind, StorageError},
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, actions,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    form::{ConnectionForm, FormEvent, field},
    workbench::{Left, Workbench, production},
};

enum Screen {
    List,
    Form {
        form: Entity<ConnectionForm>,
        _events: Subscription,
    },
    Password {
        profile: Box<Profile>,
        password: Entity<InputState>,
        /// Del servidor SSH o de su clave, si hace falta.
        tunnel: Option<Entity<InputState>>,
        reason: Option<String>,
        _events: Vec<Subscription>,
    },
    Workbench {
        workbench: Entity<Workbench>,
        _events: Subscription,
    },
}

actions!(shell, [Quit]);

/// Atajo para salir de la aplicación.
pub const QUIT_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-q"
} else {
    "ctrl-q"
};

/// Al cerrar la ventana o salir, pregunta antes si se perdería una transacción.
pub fn guard(shell: &Entity<Shell>, window: &Window, cx: &mut App) {
    cx.bind_keys([KeyBinding::new(QUIT_KEYS, Quit, None)]);
    let asked = shell.downgrade();
    let may_close = move |cx: &mut App| {
        let may_close = asked.update(cx, |shell, cx| shell.may_close(cx));
        may_close.unwrap_or(true)
    };
    let quitting = may_close.clone();
    window.on_window_should_close(cx, move |_, cx| may_close(cx));
    cx.on_action(move |_: &Quit, cx| {
        if quitting(cx) {
            cx.quit();
        }
    });
}

pub struct Shell {
    connections: Connections,
    profiles: Vec<Profile>,
    screen: Screen,
    /// Conexión que se pidió borrar y falta confirmar.
    deleting: Option<usize>,
    notice: Option<String>,
    /// Operación en curso. Una nueva la sustituye y su resultado se ignora.
    working: Option<Task<()>>,
}

impl Shell {
    pub fn new(connections: Connections, notice: Option<String>, cx: &mut Context<Self>) -> Self {
        let mut shell = Self {
            connections,
            profiles: Vec::new(),
            screen: Screen::List,
            deleting: None,
            notice,
            working: None,
        };
        shell.reload(cx);
        shell
    }

    /// Vuelve a leer las conexiones y las muestra. Hasta entonces no cambia la
    /// pantalla: en la lista anterior se podría abrir una conexión ya modificada.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let list = self.connections.list();
        self.working = Some(cx.spawn(async move |shell, cx| {
            let list = list.await;
            let _ = shell.update(cx, |shell, cx| {
                match list {
                    Ok(profiles) => shell.profiles = profiles,
                    Err(error) => shell.notice = Some(error.0),
                }
                shell.screen = Screen::List;
                shell.deleting = None;
                cx.notify();
            });
        }));
    }

    fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        match &self.screen {
            Screen::Workbench { workbench, .. } => {
                workbench.update(cx, |workbench, cx| workbench.may_close(cx))
            }
            _ => true,
        }
    }

    fn edit(&mut self, profile: Option<Profile>, window: &mut Window, cx: &mut Context<Self>) {
        let connections = self.connections.clone();
        let form = cx.new(|cx| ConnectionForm::new(connections, profile, window, cx));
        let events = cx.subscribe(&form, |shell, _, event, cx| match event {
            FormEvent::Saved | FormEvent::Closed => shell.reload(cx),
        });
        self.notice = None;
        // Si la lista aún se está leyendo, no debe tapar el formulario al llegar.
        self.working = None;
        self.screen = Screen::Form {
            form,
            _events: events,
        };
        cx.notify();
    }

    fn delete(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(profile) = self.profiles.get(index) else {
            return;
        };
        let deleted = self.connections.delete(profile.id.clone());
        self.deleting = None;
        self.working = Some(cx.spawn(async move |shell, cx| {
            let deleted = deleted.await;
            let _ = shell.update(cx, |shell, cx| {
                shell.notice = deleted.err().map(|error| error.0);
                shell.reload(cx);
            });
        }));
        cx.notify();
    }

    fn open(
        &mut self,
        profile: Profile,
        passwords: Passwords,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        let opened = self.connections.open(profile.clone(), passwords);
        self.working = Some(cx.spawn_in(window, async move |shell, cx| {
            let opened = opened.await;
            let _ = shell.update_in(cx, |shell, window, cx| {
                shell.opened(profile, opened, window, cx);
            });
        }));
        cx.notify();
    }

    fn opened(
        &mut self,
        profile: Profile,
        opened: Result<Opened, StorageError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match opened {
            Ok(Opened::Ready(source)) => self.show_workbench(profile.name, *source, window, cx),
            Ok(Opened::NeedsPassword(reason)) => self.ask_password(profile, reason, window, cx),
            Err(error) => self.notice = Some(error.0),
        }
        cx.notify();
    }

    fn show_workbench(
        &mut self,
        name: String,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workbench = cx.new(|cx| Workbench::new(name, source, window, cx));
        let events = cx.subscribe_in(
            &workbench,
            window,
            |shell, _, left, window, cx| match left {
                Left::Connection => shell.reload(cx),
                Left::Window => window.remove_window(),
            },
        );
        self.screen = Screen::Workbench {
            workbench,
            _events: events,
        };
    }

    fn ask_password(
        &mut self,
        profile: Profile,
        reason: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut events = Vec::new();
        let mut input = || {
            let input = cx.new(|cx| InputState::new(window, cx).masked(true));
            events.push(
                cx.subscribe_in(&input, window, |shell, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        shell.submit_password(window, cx);
                    }
                }),
            );
            input
        };
        let password = input();
        let tunnel = profile.needs().contains(&SecretKind::Tunnel).then(input);
        password.update(cx, |input, cx| input.focus(window, cx));
        self.screen = Screen::Password {
            profile: Box::new(profile),
            password,
            tunnel,
            reason,
            _events: events,
        };
    }

    fn submit_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Password {
            profile,
            password,
            tunnel,
            ..
        } = &self.screen
        {
            let read = |input: &Entity<InputState>| Secret::new(input.read(cx).value().to_string());
            let passwords = Passwords {
                database: Some(read(password)),
                tunnel: tunnel.as_ref().map(read),
            };
            self.open(Profile::clone(profile), passwords, window, cx);
        }
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let empty = self.profiles.is_empty();
        div()
            .id("connections")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(div().text_xl().child("Conexiones"))
                    .child(
                        Button::new("new")
                            .primary()
                            .label("Nueva conexión")
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.edit(None, window, cx);
                            })),
                    ),
            )
            .when(empty, |list| {
                let text = "Todavía no hay conexiones guardadas.";
                list.child(div().text_color(muted).child(text))
            })
            .children(self.profiles.iter().enumerate().map(|(index, profile)| {
                let target = &profile.target;
                let address = match target.database.as_str() {
                    "" => format!("{}@{}:{}", target.user, target.host, target.port),
                    database => {
                        format!("{}@{}:{}/{database}", target.user, target.host, target.port)
                    }
                };
                let address = match &target.tunnel {
                    Some(tunnel) => format!("{address} por {}", tunnel.host),
                    None => address,
                };
                let mark = profile.production;
                let mark = mark.then(|| production(("production", index), cx));
                let name = SharedString::from(profile.name.clone());
                let label = SharedString::from(format!("{name}, {address}"));
                div()
                    .id(("profile", index))
                    .role(Role::ListItem)
                    .test_support()
                    .aria_label(label)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p_3()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .child(
                        div()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().truncate().child(name))
                                    .children(mark),
                            )
                            .child(div().truncate().text_sm().text_color(muted).child(address)),
                    )
                    .child(self.render_actions(index, profile, cx))
            }))
    }

    fn render_actions(
        &self,
        index: usize,
        profile: &Profile,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let actions = div().flex().flex_shrink_0().items_center().gap_2();
        if self.deleting == Some(index) {
            return actions
                .child("¿Borrar también su contraseña y sus favoritos?")
                .child(
                    Button::new("confirm-delete")
                        .danger()
                        .label("Borrar")
                        .on_click(cx.listener(move |shell, _, _, cx| shell.delete(index, cx))),
                )
                .child(Button::new("keep").label("Conservar").on_click(cx.listener(
                    |shell, _, _, cx| {
                        shell.deleting = None;
                        cx.notify();
                    },
                )));
        }
        let (opened, edited) = (profile.clone(), profile.clone());
        actions
            .child(
                Button::new(("open", index))
                    .label("Abrir")
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.open(opened.clone(), Passwords::default(), window, cx);
                    })),
            )
            .child(
                Button::new(("edit", index))
                    .ghost()
                    .label("Editar")
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.edit(Some(edited.clone()), window, cx);
                    })),
            )
            .child(
                Button::new(("delete", index))
                    .ghost()
                    .label("Borrar")
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.deleting = Some(index);
                        cx.notify();
                    })),
            )
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        let content = match &self.screen {
            Screen::List => self.render_list(cx).into_any_element(),
            Screen::Form { form, .. } => form.clone().into_any_element(),
            Screen::Password {
                profile,
                password,
                tunnel,
                reason,
                ..
            } => {
                let title = format!(
                    "Contraseña de {} en «{}»",
                    profile.target.user, profile.name
                );
                div()
                    .p_6()
                    .max_w(px(480.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_xl().child(title))
                    .children(reason.clone().map(|reason| div().text_sm().child(reason)))
                    .child(field("password", "Contraseña", password))
                    .children(tunnel.as_ref().map(|input| {
                        let label = "Contraseña de SSH (vacía si la clave no tiene)";
                        field("ssh-secret", label, input)
                    }))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(Button::new("submit").primary().label("Abrir").on_click(
                                cx.listener(|shell, _, window, cx| {
                                    shell.submit_password(window, cx);
                                }),
                            ))
                            .child(
                                Button::new("back")
                                    .label("Cancelar")
                                    .on_click(cx.listener(|shell, _, _, cx| shell.reload(cx))),
                            ),
                    )
                    .into_any_element()
            }
            Screen::Workbench { workbench, .. } => workbench.clone().into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(self.notice.clone().map(|notice| {
                let notice = SharedString::from(notice);
                div()
                    .id("notice")
                    .role(Role::Status)
                    .test_support()
                    .aria_label(notice.clone())
                    .p_2()
                    .text_sm()
                    .text_color(danger)
                    .child(notice)
            }))
            .child(div().flex_1().min_h_0().child(content))
    }
}
