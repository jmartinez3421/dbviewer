//! Consultas ejecutadas antes con una conexión.

use std::{
    ops::Range,
    time::{Duration, SystemTime},
};

use dbv_app::history::History;
use dbv_core::{
    history::{Ending, Past},
    profile::StorageError,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window,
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

use crate::style::{self, Tone};

/// Principio de la consulta que cabe en una fila.
const MAX_CHARS: usize = 300;

/// Se eligió una consulta, con su texto completo.
pub struct Chosen(pub String);

pub struct HistoryView {
    history: History,
    /// `None` hasta que llega la primera lista.
    entries: Option<Result<Vec<Past>, StorageError>>,
    filter: Entity<InputState>,
    /// Se pidió borrar todo y falta confirmarlo.
    clearing: bool,
    /// Operación en curso. Una nueva la sustituye.
    _working: Task<()>,
    _filtering: Subscription,
}

impl EventEmitter<Chosen> for HistoryView {}

impl HistoryView {
    pub fn new(history: History, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Buscar"));
        filter.update(cx, |input, cx| input.focus(window, cx));
        let filtering = cx.subscribe(&filter, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.search(cx);
            }
        });
        let mut view = Self {
            history,
            entries: None,
            filter,
            clearing: false,
            _working: Task::ready(()),
            _filtering: filtering,
        };
        view.search(cx);
        view
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let found = self.history.search(&self.filter.read(cx).value());
        self._working = cx.spawn(async move |view, cx| {
            let found = found.await;
            let _ = view.update(cx, |view, cx| {
                view.entries = Some(found);
                cx.notify();
            });
        });
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.clearing = false;
        let cleared = self.history.clear();
        self._working = cx.spawn(async move |view, cx| {
            let cleared = cleared.await;
            let _ = view.update(cx, |view, cx| match cleared {
                Ok(()) => view.search(cx),
                Err(error) => {
                    view.entries = Some(Err(error));
                    cx.notify();
                }
            });
        });
        cx.notify();
    }

    fn entries(&self) -> &[Past] {
        match &self.entries {
            Some(Ok(entries)) => entries,
            _ => &[],
        }
    }

    fn render_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let (muted, danger, hover) = (theme.muted_foreground, theme.danger, theme.list_hover);
        let now = SystemTime::now();
        range
            .filter_map(|index| {
                let past = self.entries().get(index)?;
                let (text, when) = (one_line(&past.text), ago(past.started, now));
                let (ending, failed) = match &past.ending {
                    None => ("sin terminar".into(), false),
                    Some((Ending::Done, duration)) => {
                        (format!("{} ms", duration.as_millis()), false)
                    }
                    Some((Ending::Failed, _)) => ("falló".into(), true),
                    Some((Ending::Cancelled, _)) => ("cancelada".into(), false),
                };
                let tone = match &past.ending {
                    Some((Ending::Done, _)) => Tone::Success,
                    Some((Ending::Failed, _)) => Tone::Danger,
                    _ => Tone::Quiet,
                };
                let row = div()
                    .id(("past", index))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(format!("{text}, {when}, {ending}")))
                    .test_support()
                    .w_full()
                    .h(px(28.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_4()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|row| row.bg(hover))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(past) = view.entries().get(index) {
                            cx.emit(Chosen(past.text.clone()));
                        }
                    }))
                    .child(style::dot(tone, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(text),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(if failed { danger } else { muted })
                            .child(ending),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(110.))
                            .text_color(muted)
                            .child(when),
                    );
                Some(row.into_any_element())
            })
            .collect()
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bar = style::bar(cx);
        let muted = cx.theme().muted_foreground;
        if self.clearing {
            return bar
                .text_sm()
                .child("¿Borrar todo el historial de esta conexión?")
                .child(
                    Button::new("confirm-clear")
                        .danger()
                        .small()
                        .label("Borrar")
                        .on_click(cx.listener(|view, _, _, cx| view.clear(cx))),
                )
                .child(
                    Button::new("keep-history")
                        .small()
                        .label("Conservar")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.clearing = false;
                            cx.notify();
                        })),
                );
        }
        bar.child(
            Input::new(&self.filter)
                .id("search")
                .aria_label("Buscar en el historial")
                .small()
                .prefix(Icon::new(IconName::Search).xsmall().text_color(muted))
                .cleanable(true),
        )
        .child(
            Button::new("clear-history")
                .ghost()
                .small()
                .icon(IconName::Trash)
                .label("Borrar todo")
                .on_click(cx.listener(|view, _, _, cx| {
                    view.clearing = true;
                    cx.notify();
                })),
        )
    }
}

/// Principio de una consulta, en una sola línea.
pub(crate) fn one_line(text: &str) -> String {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if line.len() > MAX_CHARS {
            line.push('…');
            break;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.extend(word.chars().take(MAX_CHARS));
    }
    line
}

/// Un reloj que se atrasó no da tiempos negativos.
fn ago(then: SystemTime, now: SystemTime) -> String {
    let minutes = now.duration_since(then).unwrap_or(Duration::ZERO).as_secs() / 60;
    match minutes {
        0 => "ahora".into(),
        1..60 => format!("hace {minutes} min"),
        60..1440 => format!("hace {} h", minutes / 60),
        1440..2880 => "hace 1 día".into(),
        _ => format!("hace {} días", minutes / 1440),
    }
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let filtered = !self.filter.read(cx).value().trim().is_empty();
        let message = match &self.entries {
            Some(Err(error)) => Some((error.0.clone(), danger)),
            Some(Ok(entries)) if entries.is_empty() => {
                let text = match (filtered, self.history.is_enabled()) {
                    (true, _) => "Ninguna consulta coincide.",
                    (false, true) => "Aquí aparecerán las consultas que ejecutes.",
                    (false, false) => "Esta conexión no guarda el historial.",
                };
                Some((text.to_owned(), muted))
            }
            _ => None,
        };
        let count = self.entries().len();
        div()
            .id("history-panel")
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(cx))
            .when_some(message, |panel, (text, color)| {
                let text = SharedString::from(text);
                panel.child(
                    div()
                        .id("history-message")
                        .role(Role::Status)
                        .aria_label(text.clone())
                        .test_support()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(color)
                        .child(text),
                )
            })
            .child(
                uniform_list(
                    "past",
                    count,
                    cx.processor(|view, range, _, cx| view.render_rows(range, cx)),
                )
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_fits_in_a_line() {
        assert_eq!(one_line("select 1\n  from  a\n"), "select 1 from a");
        assert!(one_line(&"ñ".repeat(10_000)).chars().count() <= MAX_CHARS);
        assert!(one_line(&"a ".repeat(10_000)).len() < 2 * MAX_CHARS);
    }

    #[test]
    fn times_are_relative() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let past = |seconds| ago(now - Duration::from_secs(seconds), now);
        assert_eq!(past(59), "ahora");
        assert_eq!(past(60), "hace 1 min");
        assert_eq!(past(2 * 3600), "hace 2 h");
        assert_eq!(past(30 * 3600), "hace 1 día");
        assert_eq!(past(72 * 3600), "hace 3 días");
        assert_eq!(ago(now + Duration::from_secs(90), now), "ahora");
    }
}
