//! Ventana principal: la lista de conexiones y lo que se abre desde ella.

use dbv_app::{
    connections::{Connections, Opened},
    tab::Tab,
};
use dbv_core::{
    connector::{Secret, SessionState},
    profile::{Profile, StorageError},
};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    Window,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    form::{ConnectionForm, FormEvent},
    query::QueryView,
};

enum Screen {
    List,
    Form {
        form: Entity<ConnectionForm>,
        _events: Subscription,
    },
    Password {
        profile: Box<Profile>,
        input: Entity<InputState>,
        reason: Option<String>,
        _events: Subscription,
    },
    Query {
        name: SharedString,
        query: Entity<QueryView>,
        /// Se pidió salir con una transacción abierta.
        leaving: bool,
    },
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

    fn reload(&mut self, cx: &mut Context<Self>) {
        let list = self.connections.list();
        self.working = Some(cx.spawn(async move |shell, cx| {
            let list = list.await;
            let _ = shell.update(cx, |shell, cx| {
                match list {
                    Ok(profiles) => shell.profiles = profiles,
                    Err(error) => shell.notice = Some(error.0),
                }
                cx.notify();
            });
        }));
    }

    fn show_list(&mut self, cx: &mut Context<Self>) {
        self.screen = Screen::List;
        self.deleting = None;
        self.reload(cx);
        cx.notify();
    }

    fn edit(&mut self, profile: Option<Profile>, window: &mut Window, cx: &mut Context<Self>) {
        let connections = self.connections.clone();
        let form = cx.new(|cx| ConnectionForm::new(connections, profile, window, cx));
        let events = cx.subscribe(&form, |shell, _, event, cx| match event {
            FormEvent::Saved | FormEvent::Closed => shell.show_list(cx),
        });
        self.notice = None;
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
        password: Option<Secret>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = None;
        let opened = self.connections.open(profile.clone(), password);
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
            Ok(Opened::Tab(tab)) => self.show_query(profile.name, tab, window, cx),
            Ok(Opened::NeedsPassword(reason)) => self.ask_password(profile, reason, window, cx),
            Err(error) => self.notice = Some(error.0),
        }
        cx.notify();
    }

    fn show_query(&mut self, name: String, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.screen = Screen::Query {
            name: name.into(),
            query: cx.new(|cx| QueryView::new(tab, "select 1", window, cx)),
            leaving: false,
        };
    }

    fn ask_password(
        &mut self,
        profile: Profile,
        reason: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        input.update(cx, |input, cx| input.focus(window, cx));
        let events = cx.subscribe_in(&input, window, |shell, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                shell.submit_password(window, cx);
            }
        });
        self.screen = Screen::Password {
            profile: Box::new(profile),
            input,
            reason,
            _events: events,
        };
    }

    fn submit_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Password { profile, input, .. } = &self.screen {
            let password = Secret::new(input.read(cx).value().to_string());
            self.open(Profile::clone(profile), Some(password), window, cx);
        }
    }

    /// Cierra la consulta. Con una transacción abierta hay que confirmarlo.
    fn leave(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        if let Screen::Query { query, leaving, .. } = &mut self.screen {
            let session = query.read(cx).tab().snapshot().session;
            let in_transaction = matches!(
                session,
                Some(SessionState::InTransaction | SessionState::FailedTransaction)
            );
            if in_transaction && !confirmed {
                *leaving = true;
                cx.notify();
                return;
            }
        }
        self.show_list(cx);
    }

    fn stay(&mut self, cx: &mut Context<Self>) {
        if let Screen::Query { leaving, .. } = &mut self.screen {
            *leaving = false;
            cx.notify();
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
                            .child(div().truncate().child(name))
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
                .child("¿Borrar también su contraseña?")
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
                        shell.open(opened.clone(), None, window, cx);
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
                input,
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
                    .child(
                        Input::new(input)
                            .id("password")
                            .aria_label("Contraseña")
                            .mask_toggle(),
                    )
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
                                    .on_click(cx.listener(|shell, _, _, cx| shell.show_list(cx))),
                            ),
                    )
                    .into_any_element()
            }
            Screen::Query {
                name,
                query,
                leaving,
            } => div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .p_2()
                        .child(
                            Button::new("back")
                                .ghost()
                                .label("‹ Conexiones")
                                .on_click(cx.listener(|shell, _, _, cx| shell.leave(false, cx))),
                        )
                        .child(name.clone())
                        .when(*leaving, |bar| {
                            bar.child("Hay una transacción abierta. Si sales, se revertirá.")
                                .child(
                                    Button::new("leave")
                                        .danger()
                                        .label("Revertir y salir")
                                        .on_click(cx.listener(|shell, _, _, cx| {
                                            shell.leave(true, cx);
                                        })),
                                )
                                .child(
                                    Button::new("stay")
                                        .label("Seguir aquí")
                                        .on_click(cx.listener(|shell, _, _, cx| shell.stay(cx))),
                                )
                        }),
                )
                .child(div().flex_1().min_h_0().child(query.clone()))
                .into_any_element(),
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
