//! Ventana principal: la lista de conexiones y lo que se abre desde ella.

use dbv_app::connections::{Connections, Opened, Passwords, Source};
use dbv_core::{
    connector::{Secret, Target},
    profile::{Profile, SecretKind, StorageError},
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, actions,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, InputState},
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    form::{ConnectionForm, FormEvent, field},
    icons::LOGO,
    migrate::{Finished, MigrateView},
    style::{self, Tone},
    themes,
    update::{RestartRequested, Updater},
    workbench::{Left, Workbench, production},
};

enum Screen {
    List,
    Form {
        form: Entity<ConnectionForm>,
        _events: Subscription,
    },
    Migrate {
        view: Entity<MigrateView>,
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
    updater: Option<Entity<Updater>>,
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
            updater: None,
        };
        shell.reload(cx);
        shell
    }

    /// Enseña en la ventana los avisos de versiones nuevas.
    pub fn show_updates(&mut self, updater: Entity<Updater>, cx: &mut Context<Self>) {
        cx.subscribe(&updater, |shell, updater, _: &RestartRequested, cx| {
            let may_close = shell.may_close(cx);
            updater.update(cx, |updater, cx| match may_close {
                true => updater.restart(cx),
                // Falta lo que responda a la pregunta que acaba de salir.
                false => updater.reopen_after_exit(true),
            });
        })
        .detach();
        self.updater = Some(updater);
        cx.notify();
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
        if let Some(updater) = &self.updater {
            updater.update(cx, |updater, _| updater.reopen_after_exit(false));
        }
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

    fn migrate(&mut self, cx: &mut Context<Self>) {
        let (connections, saved) = (self.connections.clone(), self.profiles.clone());
        let view = cx.new(|cx| MigrateView::new(connections, saved, cx));
        let events = cx.subscribe(&view, |shell, _, _: &Finished, cx| shell.reload(cx));
        self.notice = None;
        // Como en el formulario: la lista no debe taparlo al llegar.
        self.working = None;
        self.screen = Screen::Migrate {
            view,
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
            Ok(Opened::Ready(source)) => self.show_workbench(profile, *source, window, cx),
            Ok(Opened::NeedsPassword(reason)) => self.ask_password(profile, reason, window, cx),
            Err(error) => self.notice = Some(error.0),
        }
        cx.notify();
    }

    fn show_workbench(
        &mut self,
        profile: Profile,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let color = style::connection_color(&profile.engine, profile.color);
        let workbench = cx.new(|cx| Workbench::new(profile.name, color, source, window, cx));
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
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let (panel, accent, radius) = (theme.title_bar, theme.primary, theme.radius_lg);
        let empty = self.profiles.is_empty();
        div()
            .id("connections")
            .size_full()
            .overflow_y_scroll()
            .child(
            div()
                .w_full()
                .min_h_full()
                .max_w(px(820.))
                .mx_auto()
                .p_6()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .mb_2()
                        .child(style::heading("Conexiones"))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    Button::new("migrate")
                                        .icon(IconName::Download)
                                        .label("Importar de DBeaver")
                                        .on_click(cx.listener(|shell, _, _, cx| shell.migrate(cx))),
                                )
                                .child(
                                    Button::new("new")
                                        .primary()
                                        .icon(IconName::Plus)
                                        .label("Nueva conexión")
                                        .on_click(cx.listener(|shell, _, window, cx| {
                                            shell.edit(None, window, cx);
                                        })),
                                ),
                        ),
                )
                .when(empty, |list| {
                    let title = "Todavía no hay conexiones guardadas";
                    let hint =
                        "Crea una para explorar sus tablas y consultarlas, o trae las de DBeaver.";
                    let empty = style::empty(IconName::Database, title, hint, cx);
                    list.child(div().flex_1().child(empty))
                })
                .children(self.profiles.iter().enumerate().map(|(index, profile)| {
                    let target = &profile.target;
                    let address = address(target);
                    let address = match &target.tunnel {
                        Some(tunnel) => format!("{address} por {}", tunnel.host),
                        None => address,
                    };
                    let color = style::connection_color(&profile.engine, profile.color);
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
                        .gap_3()
                        .px_3()
                        .py_2p5()
                        .border_1()
                        .border_color(border)
                        .rounded(radius)
                        .bg(panel)
                        .hover(|row| row.border_color(accent))
                        .child(style::engine(&profile.engine, color, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(name),
                                        )
                                        .children(mark),
                                )
                                .child(div().truncate().text_sm().text_color(muted).child(address)),
                        )
                        .child(self.render_actions(index, profile, cx))
                })),
        )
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
                .text_sm()
                .child("¿Borrar también su contraseña y sus favoritos?")
                .child(
                    Button::new("confirm-delete")
                        .danger()
                        .small()
                        .label("Borrar")
                        .on_click(cx.listener(move |shell, _, _, cx| shell.delete(index, cx))),
                )
                .child(
                    Button::new("keep")
                        .small()
                        .label("Conservar")
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.deleting = None;
                            cx.notify();
                        })),
                );
        }
        let (opened, edited) = (profile.clone(), profile.clone());
        actions
            .child(
                Button::new(("open", index))
                    .small()
                    .label("Abrir")
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.open(opened.clone(), Passwords::default(), window, cx);
                    })),
            )
            .child(
                Button::new(("edit", index))
                    .ghost()
                    .small()
                    .icon(IconName::Pencil)
                    .accessibility_label("Editar")
                    .tooltip("Editar")
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.edit(Some(edited.clone()), window, cx);
                    })),
            )
            .child(
                Button::new(("delete", index))
                    .ghost()
                    .small()
                    .icon(IconName::Trash)
                    .accessibility_label("Borrar")
                    .tooltip("Borrar")
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.deleting = Some(index);
                        cx.notify();
                    })),
            )
    }
}

/// `usuario@servidor:puerto/base`, sin lo que no tenga.
pub(crate) fn address(target: &Target) -> String {
    let mut address = match target.user.as_str() {
        "" => target.host.clone(),
        user => format!("{user}@{}", target.host),
    };
    // Con varios servidores cada uno lleva su puerto, y por DNS no se escribe.
    let srv = target.options.get("srv").is_some_and(|srv| srv == "true");
    if !srv && !target.host.contains(',') {
        address.push_str(&format!(":{}", target.port));
    }
    if !target.database.is_empty() {
        address.push_str(&format!("/{}", target.database));
    }
    address
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.screen {
            Screen::List => self.render_list(cx).into_any_element(),
            Screen::Form { form, .. } => form.clone().into_any_element(),
            Screen::Migrate { view, .. } => view.clone().into_any_element(),
            Screen::Password {
                profile,
                password,
                tunnel,
                reason,
                ..
            } => {
                let title = match profile.target.user.as_str() {
                    "" => format!("Contraseña de «{}»", profile.name),
                    user => format!("Contraseña de {user} en «{}»", profile.name),
                };
                div()
                    .w_full()
                    .max_w(px(480.))
                    .mx_auto()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(style::heading(title))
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
        // Una conexión abierta pone en la barra su nombre.
        let bar = match &self.screen {
            Screen::Workbench { .. } => None,
            _ => Some(
                style::title_bar(cx)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(img(LOGO).size(px(24.)))
                            .child("Ferroquery"),
                    )
                    .child(themes::picker(cx)),
            ),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(bar)
            .children(
                self.notice
                    .clone()
                    .map(|notice| style::notice("notice", Tone::Danger, notice, cx)),
            )
            .child(div().flex_1().min_h_0().child(content))
            .children(self.updater.clone())
    }
}
