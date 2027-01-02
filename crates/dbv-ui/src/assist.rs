//! Vigila lo que se escribe: señala los errores, los arregla y pone las comillas que
//! faltan.

use std::{mem, ops::Range, rc::Rc, time::Duration};

use dbv_app::complete::Completer;
use dbv_core::capabilities::{Language, Syntax};
use dbv_sql::check::{Problem, Severity};
use gpui_kit::{
    App, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Result, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, WeakEntity, Window,
    base::{TestSupportExt as _, input::DiagnosticSeverity},
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        highlighter::Diagnostic,
        input::{
            AutoClosingPair, CodeActionProvider, EditorState, InputEditsEvent, InputEvent,
            RopeExt as _, SyntaxContext, language_config::LanguageConfig, set_language_config,
        },
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use lsp_types::CodeAction;
use serde_json::json;

use crate::{
    complete::{Suggest, highlighter},
    highlight,
    style::{self, Tone},
};

/// Espera a que se deje de escribir.
pub const CHECK_DELAY: Duration = Duration::from_millis(300);

/// Lenguaje de los editores. Cada motor tiene sus comillas.
fn language(syntax: &Syntax) -> &'static str {
    match syntax.language {
        Language::MongoDb => "mongodb",
        Language::Redis => "redis",
        Language::Sql if syntax.backticks => "mysql",
        Language::Sql => "sql",
    }
}

/// Registra lo que cada lenguaje cierra solo. Se llama una vez.
pub(crate) fn init(cx: &mut App) {
    let mut config = LanguageConfig::default();
    let quote = AutoClosingPair::new("`", "`");
    let quote = quote.not_in([SyntaxContext::String, SyntaxContext::Comment]);
    config
        .auto_closing_pairs
        .get_or_insert_default()
        .push(quote);
    set_language_config("mysql", config, cx);
}

/// Un editor para ese motor.
pub(crate) fn editor(
    text: SharedString,
    syntax: Syntax,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> EditorState {
    let mut editor = EditorState::new(window, cx)
        .language(language(&syntax))
        .default_value(text);
    editor.set_highlighter_factory(highlight::factory(syntax), cx);
    editor
}

pub(crate) struct Assist {
    editor: Entity<EditorState>,
    completer: Option<Completer>,
    /// Lo que se ha encontrado, en el sitio que ocupa ahora.
    problems: Vec<Problem>,
    /// Por qué falló lo último que se ejecutó.
    failure: Option<Problem>,
    /// Lo que se ha escrito desde que se abrió. Solo ahí se corrige sin preguntar.
    fresh: Option<Range<usize>>,
    /// El texto antes de la última corrección: si vuelve, es que se ha deshecho.
    corrected: Option<SharedString>,
    cursor: usize,
    checking: Option<Task<()>>,
    _changes: Option<Task<()>>,
    _subscriptions: [Subscription; 3],
}

impl Assist {
    pub fn new(editor: Entity<EditorState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let edits = cx.subscribe_in(
            &editor,
            window,
            |assist, _, event: &InputEditsEvent, window, cx| {
                assist.edited(event, window, cx);
            },
        );
        let blurred = cx.subscribe_in(
            &editor,
            window,
            |assist, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    assist.schedule(window, cx);
                }
            },
        );
        // Lo que se deja a medias se señala al llevar el cursor a otra parte.
        let moved = cx.observe_in(&editor, window, |assist, editor, window, cx| {
            let cursor = editor.read(cx).cursor();
            if mem::replace(&mut assist.cursor, cursor) != cursor {
                assist.schedule(window, cx);
                cx.notify();
            }
        });
        Self {
            editor,
            completer: None,
            problems: Vec::new(),
            failure: None,
            fresh: None,
            corrected: None,
            cursor: 0,
            checking: None,
            _changes: None,
            _subscriptions: [edits, blurred, moved],
        }
    }

    /// Ayuda con los objetos de una conexión.
    pub fn connect(&mut self, completer: Completer, window: &mut Window, cx: &mut Context<Self>) {
        let suggest = Rc::new(Suggest(completer.clone()));
        let actions = Rc::new(Fixes(cx.entity().downgrade()));
        self.editor.update(cx, |editor, _| {
            let lsp = editor.lsp_mut();
            lsp.completion_provider = Some(suggest.clone());
            lsp.hover_provider = Some(suggest.clone());
            lsp.signature_help_provider = Some(suggest);
            lsp.code_action_providers = vec![actions];
            lsp.set_completion_highlighter(highlighter());
            // Una unión con su condición es larga.
            lsp.completion_menu.max_width = px(520.);
        });
        let mut changes = completer.changes();
        self.completer = Some(completer);
        self._changes = Some(cx.spawn_in(window, async move |assist, cx| {
            while changes.changed().await.is_ok() {
                changes.borrow_and_update();
                let scheduled =
                    assist.update_in(cx, |assist, window, cx| assist.schedule(window, cx));
                if scheduled.is_err() {
                    break;
                }
            }
        }));
        self.schedule(window, cx);
    }

    fn edited(&mut self, event: &InputEditsEvent, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        self.failure = None;
        for (edit, _) in event.edits() {
            let (start, old, new) = (edit.start_byte, edit.old_end_byte, edit.new_end_byte);
            let moved = |at: usize| match at {
                at if at >= old => at - old + new,
                at => at.min(start),
            };
            self.problems
                .retain(|problem| problem.range.end < start || problem.range.start > old);
            for problem in &mut self.problems {
                problem.range = moved(problem.range.start)..moved(problem.range.end);
            }
            let kept = self.fresh.take();
            let kept = kept.map(|range| moved(range.start)..moved(range.end));
            self.fresh = match kept {
                Some(range) if new > start => Some(range.start.min(start)..range.end.max(new)),
                None if new > start => Some(start..new),
                kept => kept,
            };
        }
        if self.corrected.as_ref() == Some(&text) {
            // Si se deshace es que no se quería.
            self.fresh = None;
            self.corrected = None;
        }
        self.mark(cx);
        self.schedule(window, cx);
    }

    /// Lo último que cambió no lo ha escrito nadie.
    pub fn forget(&mut self) {
        self.fresh = None;
    }

    fn schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(completer) = self.completer.clone() else {
            return;
        };
        self.checking = Some(cx.spawn_in(window, async move |assist, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let asked = assist.update_in(cx, |assist, window, cx| {
                let editor = assist.editor.read(cx);
                // Sin el foco, nadie está a punto de terminar una palabra.
                let writing = editor.focus_handle(cx).is_focused(window);
                (editor.value(), writing.then(|| editor.cursor()))
            });
            let Ok((text, cursor)) = asked else { return };
            let found = completer.check(text.to_string(), cursor).await;
            let _ = assist.update_in(cx, |assist, window, cx| {
                assist.checking = None;
                if assist.editor.read(cx).value() == text {
                    assist.problems = found;
                    assist.correct(cursor, window, cx);
                    assist.mark(cx);
                }
            });
        }));
    }

    /// Pone las comillas que faltan en lo que se acaba de escribir.
    fn correct(&mut self, cursor: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fresh) = self.fresh.clone() else {
            return;
        };
        let editor = self.editor.read(cx);
        let busy = editor.is_composing()
            || editor.completion_menu_state().open
            || editor.selections().len() > 1
            || !editor.selected_range().is_empty();
        if busy {
            return;
        }
        let fixes: Vec<_> = self
            .problems
            .iter()
            .filter(|problem| problem.certain)
            .filter(|problem| fresh.start <= problem.range.start && problem.range.end <= fresh.end)
            .filter(|problem| cursor != Some(problem.range.end))
            .cloned()
            .collect();
        self.fix(&fixes, window, cx);
    }

    /// Termina lo pendiente antes de ejecutar, sin esperar a que se deje de escribir.
    pub fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.correct(None, window, cx);
    }

    /// Cambia el texto de una vez, y el cursor se queda donde estaba.
    fn fix(&mut self, problems: &[Problem], window: &mut Window, cx: &mut Context<Self>) {
        let edits: Vec<_> = problems
            .iter()
            .filter_map(|problem| Some((problem.range.clone(), problem.fix.clone()?)))
            .collect();
        if let Some(before) = replace(&self.editor, edits, window, cx) {
            self.corrected = Some(before);
        }
    }

    /// Señala dónde falló lo que se ejecutó. `at` es una posición del texto.
    pub fn fail(&mut self, at: Option<(usize, String)>, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        self.failure = at.and_then(|(at, message)| {
            let rest = text.get(at..)?;
            let word = rest.find(|c: char| !c.is_alphanumeric() && c != '_');
            let first = rest.chars().next().map_or(0, char::len_utf8);
            let end = at + word.unwrap_or(rest.len()).max(first);
            Some(Problem {
                range: at..end,
                severity: Severity::Error,
                message,
                fix: None,
                certain: false,
            })
        });
        self.mark(cx);
    }

    fn all(&self) -> impl Iterator<Item = &Problem> {
        self.failure.iter().chain(&self.problems)
    }

    /// Lo que se enseña: lo escrito a medias todavía no es un error.
    fn shown(&self, cx: &App) -> Vec<&Problem> {
        let cursor = self.editor.read(cx).cursor();
        let writing = |problem: &Problem| {
            let fresh = self.fresh.as_ref();
            let fresh = fresh.is_some_and(|fresh| fresh.contains(&problem.range.start));
            problem.certain && fresh && problem.range.end == cursor
        };
        self.all().filter(|problem| !writing(problem)).collect()
    }

    /// Subraya los errores.
    fn mark(&mut self, cx: &mut Context<Self>) {
        let shown: Vec<_> = self.shown(cx).into_iter().cloned().collect();
        self.editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let Some(marks) = editor.diagnostics_mut() else {
                return;
            };
            marks.reset(&text);
            marks.extend(shown.into_iter().map(|problem| {
                let position = |at| text.offset_to_position(at);
                let range = position(problem.range.start)..position(problem.range.end);
                Diagnostic::new(range, problem.message).with_severity(match problem.severity {
                    Severity::Error => DiagnosticSeverity::Error,
                    Severity::Warning => DiagnosticSeverity::Warning,
                })
            }));
            cx.notify();
        });
        cx.notify();
    }
}

/// Aplica varios cambios como uno solo. Devuelve el texto de antes si ha cambiado algo.
fn replace(
    editor: &Entity<EditorState>,
    edits: Vec<(Range<usize>, String)>,
    window: &mut Window,
    cx: &mut App,
) -> Option<SharedString> {
    if edits.is_empty() {
        return None;
    }
    editor.update(cx, |editor, cx| {
        let (before, cursor) = (editor.value(), editor.cursor());
        let shift = |at: usize| {
            let mut moved = at;
            for (range, text) in &edits {
                if range.end <= at {
                    moved = moved + text.len() - range.len();
                }
            }
            moved
        };
        let inside = edits
            .iter()
            .find(|(range, _)| range.start < cursor && cursor < range.end);
        let cursor = shift(inside.map_or(cursor, |(range, _)| range.end));
        editor.replace_ranges(edits, window, cx);
        editor.set_selected_range(cursor..cursor, cx);
        Some(before)
    })
}

/// Arreglos que se ofrecen en el sitio del cursor.
struct Fixes(WeakEntity<Assist>);

impl CodeActionProvider for Fixes {
    fn id(&self) -> SharedString {
        "dbviewer".into()
    }

    fn code_actions(
        &self,
        editor: Entity<EditorState>,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let Some(assist) = self.0.upgrade() else {
            return Task::ready(Ok(Vec::new()));
        };
        let assist = assist.read(cx);
        let action = |title: String, range: &Range<usize>, text: &str| CodeAction {
            title,
            data: Some(json!({ "start": range.start, "end": range.end, "text": text })),
            ..CodeAction::default()
        };
        let near = |problem: &&Problem| {
            problem.range.start <= range.end && range.start <= problem.range.end
        };
        let mut found: Vec<_> = assist
            .all()
            .filter(near)
            .filter_map(|problem| {
                let fix = problem.fix.as_ref()?;
                Some(action(format!("Cambiar por {fix}"), &problem.range, fix))
            })
            .collect();
        let text = editor.read(cx).value().to_string();
        let expanded = assist
            .completer
            .as_ref()
            .map(|completer| completer.expand(text, range.end));
        cx.background_executor().spawn(async move {
            if let Some(expanded) = expanded
                && let Some(change) = expanded.await
            {
                let title = "Cambiar * por sus columnas".into();
                found.push(action(title, &change.range, &change.text));
            }
            Ok(found)
        })
    }

    fn perform_code_action(
        &self,
        editor: Entity<EditorState>,
        action: CodeAction,
        _: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        if let Some(data) = action.data {
            let at = |name: &str| data[name].as_u64().unwrap_or_default() as usize;
            let text = data["text"].as_str().unwrap_or_default().to_owned();
            let edits = vec![(at("start")..at("end"), text)];
            // El menú llama desde dentro del editor, que aún no se puede cambiar.
            window.defer(cx, move |window, cx| {
                replace(&editor, edits, window, cx);
            });
        }
        Task::ready(Ok(()))
    }
}

impl Render for Assist {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.editor.read(cx);
        let (text, cursor) = (editor.text().clone(), editor.cursor());
        let shown = self.shown(cx);
        // El de la línea del cursor o, si no tiene, el primero.
        let line = |at: usize| text.offset_to_point(at.min(text.len())).row;
        let here = line(cursor);
        let near = shown
            .iter()
            .find(|problem| line(problem.range.start) == here);
        let Some(problem) = near.or(shown.first()).map(|problem| (*problem).clone()) else {
            return div();
        };
        let theme = cx.theme();
        let border = theme.border;
        let tone = match problem.severity {
            Severity::Error => Tone::Danger,
            Severity::Warning => Tone::Warning,
        };
        let place = format!("Línea {}", line(problem.range.start) + 1);
        let message = SharedString::from(format!("{place}: {}", problem.message));
        let more = match shown.len() - 1 {
            0 => None,
            1 => Some("y otro más".to_owned()),
            more => Some(format!("y otros {more}")),
        };
        let quotes: Vec<_> = shown.into_iter().filter(|p| p.certain).cloned().collect();
        let several = quotes.len() > 1;
        let muted = theme.muted_foreground;
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(border)
            .bg(theme.title_bar)
            .text_sm()
            .child(style::dot(tone, cx))
            .child(
                div()
                    .id("problem")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .child(message),
            )
            .children(more.map(|more| div().flex_shrink_0().text_color(muted).child(more)))
            .child(div().flex_1())
            .when(problem.fix.is_some(), |bar| {
                let fix = problem.fix.clone().unwrap_or_default();
                bar.child(
                    Button::new("fix")
                        .ghost()
                        .xsmall()
                        .label(format!("Cambiar por {fix}"))
                        .on_click(cx.listener(move |assist, _, window, cx| {
                            assist.fix(std::slice::from_ref(&problem), window, cx);
                        })),
                )
            })
            .when(several, |bar| {
                bar.child(
                    Button::new("fix-quotes")
                        .ghost()
                        .xsmall()
                        .label("Poner todas las comillas")
                        .on_click(cx.listener(move |assist, _, window, cx| {
                            assist.fix(&quotes, window, cx);
                        })),
                )
            })
    }
}
