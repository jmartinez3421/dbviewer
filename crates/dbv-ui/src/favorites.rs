//! Consultas guardadas con un nombre: la lista y la barra que pregunta el nombre.

use std::ops::Range;

use dbv_app::favorites::Favorites;
use dbv_core::{
    favorites::{Favorite, Naming},
    profile::StorageError,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, actions,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder as _,
    px, uniform_list,
};

use crate::{history::one_line, query::QueryView, style};

actions!(favorites, [Dismiss]);

/// Envuelve los campos donde se escribe un nombre.
const NAME_CONTEXT: &str = "FavoriteName";

const TAKEN: &str = "Ya hay un favorito con ese nombre.";

pub(crate) fn keys() -> [KeyBinding; 1] {
    [KeyBinding::new(
        "escape",
        Dismiss,
        Some("FavoriteName > Input"),
    )]
}

/// Campo con un nombre ya escrito y seleccionado, listo para cambiarlo.
pub(crate) fn name_input<V: 'static>(
    name: &str,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<InputState> {
    let name = name.to_owned();
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Nombre")
            .default_value(name)
    });
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
    input
}

/// Un aviso que también leen los lectores de pantalla.
fn message(id: &'static str, text: SharedString) -> impl IntoElement + gpui_kit::Styled {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text.clone())
        .test_support()
        .text_sm()
        .child(text)
}

pub enum SaveBarEvent {
    /// Con el nombre que quedó.
    Saved(SharedString),
    Dismissed,
}

/// Pregunta con qué nombre se guarda el texto de una pestaña.
pub struct SaveBar {
    favorites: Favorites,
    query: Entity<QueryView>,
    name: Entity<InputState>,
    /// El nombre ya está en uso y falta confirmar que se sustituye.
    taken: bool,
    failure: Option<SharedString>,
    _saving: Task<()>,
    _typing: Subscription,
}

impl EventEmitter<SaveBarEvent> for SaveBar {}

impl SaveBar {
    pub fn new(
        favorites: Favorites,
        name: &str,
        query: Entity<QueryView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = name_input(name, window, cx);
        let typing = cx.subscribe(&name, |bar, _, event, cx| match event {
            InputEvent::Change => {
                bar.taken = false;
                bar.failure = None;
                cx.notify();
            }
            // Con la pregunta a la vista, no basta con repetir la tecla.
            InputEvent::PressEnter { .. } if !bar.taken => bar.save(false, cx),
            _ => {}
        });
        Self {
            favorites,
            query,
            name,
            taken: false,
            failure: None,
            _saving: Task::ready(()),
            _typing: typing,
        }
    }

    fn save(&mut self, replace: bool, cx: &mut Context<Self>) {
        let name = SharedString::from(self.name.read(cx).value().trim().to_owned());
        let text = self.query.read(cx).text(cx);
        let saved = self.favorites.save(&name, &text, replace);
        self._saving = cx.spawn(async move |bar, cx| {
            let saved = saved.await;
            let _ = bar.update(cx, |bar, cx| {
                match saved {
                    Ok(Naming::Done) => cx.emit(SaveBarEvent::Saved(name)),
                    Ok(Naming::Taken) => bar.taken = true,
                    Err(error) => bar.failure = Some(error.0.into()),
                }
                cx.notify();
            });
        });
    }
}

impl Render for SaveBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let danger = cx.theme().danger;
        let confirm = match self.taken {
            true => Button::new("replace-favorite")
                .danger()
                .label("Sustituir")
                .on_click(cx.listener(|bar, _, _, cx| bar.save(true, cx))),
            false => Button::new("confirm-favorite")
                .primary()
                .label("Guardar")
                .on_click(cx.listener(|bar, _, _, cx| bar.save(false, cx))),
        };
        let notice = self.failure.clone();
        let notice = notice.or_else(|| self.taken.then(|| TAKEN.into()));
        style::bar(cx)
            .gap_2()
            .text_sm()
            .key_context(NAME_CONTEXT)
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(SaveBarEvent::Dismissed)))
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .child("Guardar en favoritos"),
            )
            .child(
                div().w(px(260.)).child(
                    Input::new(&self.name)
                        .id("favorite-name")
                        .aria_label("Nombre del favorito")
                        .small(),
                ),
            )
            .child(confirm.small())
            .child(
                Button::new("dismiss-favorite")
                    .ghost()
                    .small()
                    .label("Cancelar")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SaveBarEvent::Dismissed))),
            )
            .children(notice.map(|text| {
                message("favorite-failure", text)
                    .min_w_0()
                    .text_color(danger)
            }))
    }
}

/// Se eligió un favorito.
pub struct Opened(pub Favorite);

/// Lo que ocupa la barra de la lista en lugar del buscador.
enum Asking {
    Delete(String),
    Rename {
        from: String,
        to: Entity<InputState>,
        failure: Option<SharedString>,
        _typing: Subscription,
    },
}

pub struct FavoritesView {
    favorites: Favorites,
    /// `None` hasta que llega la lista.
    all: Option<Result<Vec<Favorite>, StorageError>>,
    /// Posiciones de los que coinciden con el filtro.
    shown: Vec<usize>,
    filter: Entity<InputState>,
    asking: Option<Asking>,
    /// Operación en curso. Una nueva la sustituye.
    _working: Task<()>,
    _filtering: Subscription,
}

impl EventEmitter<Opened> for FavoritesView {}

impl FavoritesView {
    pub fn new(favorites: Favorites, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Buscar"));
        filter.update(cx, |input, cx| input.focus(window, cx));
        let filtering = cx.subscribe(&filter, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.filter(cx);
            }
        });
        let mut view = Self {
            favorites,
            all: None,
            shown: Vec::new(),
            filter,
            asking: None,
            _working: Task::ready(()),
            _filtering: filtering,
        };
        view.load(cx);
        view
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let all = self.favorites.list();
        self._working = cx.spawn(async move |view, cx| {
            let all = all.await;
            let _ = view.update(cx, |view, cx| {
                view.all = Some(all);
                view.filter(cx);
            });
        });
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.read(cx).value().trim().to_lowercase();
        let has = |text: &str| filter.is_empty() || text.to_lowercase().contains(&filter);
        let all = match &self.all {
            Some(Ok(all)) => all.as_slice(),
            _ => &[],
        };
        let found = all.iter().enumerate();
        let found = found.filter(|(_, favorite)| has(&favorite.name) || has(&favorite.text));
        self.shown = found.map(|(index, _)| index).collect();
        cx.notify();
    }

    fn get(&self, row: usize) -> Option<&Favorite> {
        match &self.all {
            Some(Ok(all)) => all.get(*self.shown.get(row)?),
            _ => None,
        }
    }

    fn ask_rename(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.get(row).map(|favorite| favorite.name.clone()) else {
            return;
        };
        let to = name_input(&from, window, cx);
        let typing = cx.subscribe(&to, |view, _, event, cx| match event {
            InputEvent::Change => view.refuse(None, cx),
            InputEvent::PressEnter { .. } => view.rename(cx),
            _ => {}
        });
        self.asking = Some(Asking::Rename {
            from,
            to,
            failure: None,
            _typing: typing,
        });
        cx.notify();
    }

    fn refuse(&mut self, reason: Option<SharedString>, cx: &mut Context<Self>) {
        if let Some(Asking::Rename { failure, .. }) = &mut self.asking {
            *failure = reason;
        }
        cx.notify();
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let Some(Asking::Rename { from, to, .. }) = &self.asking else {
            return;
        };
        let renamed = self.favorites.rename(from, &to.read(cx).value());
        self._working = cx.spawn(async move |view, cx| {
            let renamed = renamed.await;
            let _ = view.update(cx, |view, cx| match renamed {
                Ok(Naming::Done) => {
                    view.asking = None;
                    view.load(cx);
                }
                Ok(Naming::Taken) => view.refuse(Some(TAKEN.into()), cx),
                Err(error) => view.refuse(Some(error.0.into()), cx),
            });
        });
    }

    fn delete(&mut self, name: &str, cx: &mut Context<Self>) {
        self.asking = None;
        let deleted = self.favorites.delete(name);
        self._working = cx.spawn(async move |view, cx| {
            let deleted = deleted.await;
            let _ = view.update(cx, |view, cx| match deleted {
                Ok(()) => view.load(cx),
                Err(error) => {
                    view.all = Some(Err(error));
                    view.filter(cx);
                }
            });
        });
        cx.notify();
    }

    fn stop_asking(&mut self, cx: &mut Context<Self>) {
        self.asking = None;
        cx.notify();
    }

    fn render_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.list_hover);
        let mono = theme.mono_font_family.clone();
        range
            .filter_map(|row| {
                let favorite = self.get(row)?;
                let text = one_line(&favorite.text);
                let label = SharedString::from(format!("{}: {text}", favorite.name));
                let element = div()
                    .id(("favorite", row))
                    .role(Role::ListItem)
                    .aria_label(label)
                    .test_support()
                    .w_full()
                    .h(px(28.))
                    .pl_3()
                    .pr_2()
                    .flex()
                    .items_center()
                    .gap_4()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|row| row.bg(hover))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(favorite) = view.get(row) {
                            cx.emit(Opened(favorite.clone()));
                        }
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(200.))
                            .truncate()
                            .child(favorite.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_color(muted)
                            .child(text),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .child(
                                Button::new(("rename-favorite", row))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Pencil)
                                    .label("Renombrar")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.ask_rename(row, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("delete-favorite", row))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Trash)
                                    .label("Borrar")
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        let name = view.get(row).map(|old| old.name.clone());
                                        view.asking = name.map(Asking::Delete);
                                        cx.notify();
                                    })),
                            ),
                    );
                Some(element.into_any_element())
            })
            .collect()
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let bar = style::bar(cx).gap_2().text_sm();
        let muted = cx.theme().muted_foreground;
        let stop = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            Button::new(id)
                .small()
                .label(label)
                .on_click(cx.listener(|view, _, _, cx| view.stop_asking(cx)))
        };
        match &self.asking {
            None => bar.child(
                Input::new(&self.filter)
                    .id("search")
                    .aria_label("Buscar en los favoritos")
                    .small()
                    .prefix(Icon::new(IconName::Search).xsmall().text_color(muted))
                    .cleanable(true),
            ),
            Some(Asking::Delete(name)) => {
                let question = format!("¿Borrar «{name}» de los favoritos?");
                let name = name.clone();
                bar.child(div().min_w_0().truncate().child(question))
                    .child(
                        Button::new("confirm-delete-favorite")
                            .danger()
                            .small()
                            .label("Borrar")
                            .on_click(cx.listener(move |view, _, _, cx| view.delete(&name, cx))),
                    )
                    .child(stop("keep-favorite", "Conservar", cx))
            }
            Some(Asking::Rename { to, failure, .. }) => {
                let danger = cx.theme().danger;
                bar.key_context(NAME_CONTEXT)
                    .on_action(cx.listener(|view, _: &Dismiss, _, cx| view.stop_asking(cx)))
                    .child(
                        div().w(px(260.)).child(
                            Input::new(to)
                                .id("new-name")
                                .aria_label("Nombre nuevo")
                                .small(),
                        ),
                    )
                    .child(
                        Button::new("confirm-rename")
                            .primary()
                            .small()
                            .label("Renombrar")
                            .on_click(cx.listener(|view, _, _, cx| view.rename(cx))),
                    )
                    .child(stop("keep-name", "Cancelar", cx))
                    .children(
                        failure.clone().map(|text| {
                            message("rename-failure", text).min_w_0().text_color(danger)
                        }),
                    )
            }
        }
        .into_any_element()
    }
}

impl Render for FavoritesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let notice = match &self.all {
            Some(Err(error)) => Some((error.0.clone(), danger)),
            Some(Ok(all)) if all.is_empty() => {
                let text = "Aquí aparecerán las consultas que guardes con la estrella.";
                Some((text.to_owned(), muted))
            }
            Some(Ok(_)) if self.shown.is_empty() => {
                Some(("Ningún favorito coincide.".to_owned(), muted))
            }
            _ => None,
        };
        div()
            .id("favorites-panel")
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(cx))
            .when_some(notice, |panel, (text, color)| {
                panel.child(
                    message("favorites-message", text.into())
                        .px_3()
                        .py_2()
                        .text_color(color),
                )
            })
            .child(
                uniform_list(
                    "favorites-list",
                    self.shown.len(),
                    cx.processor(|view, range, _, cx| view.render_rows(range, cx)),
                )
                .flex_1(),
            )
    }
}
