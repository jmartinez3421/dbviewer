//! Traer las conexiones y las consultas de DBeaver.

use std::{collections::BTreeSet, path::PathBuf};

use dbv_app::{
    connections::Connections,
    migrate::{Report, known},
};
use dbv_core::{
    migrate::{Found, FoundConnection},
    profile::{Profile, StorageError},
};
use gpui_kit::{
    AnyElement, Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    shell::address,
    style::{self, Tone},
    workbench::production,
};

pub struct Finished;

enum State {
    Looking,
    /// No está donde suele, o no se pudo leer.
    Nothing(Option<String>),
    Found(Box<Found>),
    Saving,
    Done(Report),
}

pub struct MigrateView {
    connections: Connections,
    /// Las que ya están guardadas.
    saved: Vec<Profile>,
    state: State,
    /// Por su posición entre las encontradas.
    chosen: BTreeSet<usize>,
    known: BTreeSet<usize>,
    with_loose: bool,
    working: Option<Task<()>>,
}

impl EventEmitter<Finished> for MigrateView {}

impl MigrateView {
    pub fn new(connections: Connections, saved: Vec<Profile>, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            connections,
            saved,
            state: State::Looking,
            chosen: BTreeSet::new(),
            known: BTreeSet::new(),
            with_loose: true,
            working: None,
        };
        view.look(None, cx);
        view
    }

    fn look(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        let found = self.connections.find_others(folder);
        self.state = State::Looking;
        self.working = Some(cx.spawn(async move |view, cx| {
            let found = found.await;
            let _ = view.update(cx, |view, cx| view.show(found, cx));
        }));
        cx.notify();
    }

    fn show(&mut self, found: Result<Option<Found>, StorageError>, cx: &mut Context<Self>) {
        self.working = None;
        self.state = match found {
            Ok(Some(found)) => {
                self.known = known(&found.connections, &self.saved);
                let all = 0..found.connections.len();
                // Las que ya están no se repiten sin pedirlo.
                self.chosen = all.filter(|index| !self.known.contains(index)).collect();
                State::Found(Box::new(found))
            }
            Ok(None) => State::Nothing(None),
            Err(error) => State::Nothing(Some(error.0)),
        };
        cx.notify();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Buscar aquí".into()),
        });
        self.working = Some(cx.spawn(async move |view, cx| {
            let chosen = chosen.await;
            let _ = view.update(cx, |view, cx| match chosen {
                Ok(Ok(Some(paths))) => view.look(paths.into_iter().next(), cx),
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(error)) => {
                    let message = format!("No se pudo elegir la carpeta: {error}");
                    view.state = State::Nothing(Some(message));
                    cx.notify();
                }
            });
        }));
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let State::Found(found) = std::mem::replace(&mut self.state, State::Saving) else {
            return;
        };
        let chosen = found.connections.into_iter().enumerate();
        let chosen = chosen.filter(|(index, _)| self.chosen.contains(index));
        let chosen = chosen.map(|(_, connection)| connection).collect();
        let loose = match self.with_loose {
            true => found.loose,
            false => Vec::new(),
        };
        let adopted = self.connections.adopt(chosen, loose);
        self.working = Some(cx.spawn(async move |view, cx| {
            let report = adopted.await;
            let _ = view.update(cx, |view, cx| {
                view.working = None;
                view.state = State::Done(report);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_connection(
        &self,
        index: usize,
        found: &FoundConnection,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted, panel) = (theme.border, theme.muted_foreground, theme.title_bar);
        let (warning, radius) = (theme.warning, theme.radius_lg);
        let color = style::connection_color(&found.engine, found.color);
        let mut details = vec![address(&found.target)];
        if let Some(tunnel) = &found.target.tunnel {
            details[0].push_str(&format!(" por {}", tunnel.host));
        }
        details.push(match found.password {
            Some(_) => "con contraseña".into(),
            None => "sin contraseña guardada".into(),
        });
        if !found.scripts.is_empty() {
            details.push(scripts(found.scripts.len()));
        }
        let name = SharedString::from(found.name.clone());
        let known = self.known.contains(&index);
        let mark = found.production;
        let mark = mark.then(|| production(("found-production", index), cx));
        div()
            .id(("found", index))
            .role(Role::ListItem)
            .test_support()
            .aria_label(name.clone())
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2p5()
            .border_1()
            .border_color(border)
            .rounded(radius)
            .bg(panel)
            .child(
                Checkbox::new(("choose", index))
                    .accessibility_label(name.clone())
                    .checked(self.chosen.contains(&index))
                    .on_change(cx.listener(move |view, checked, _, cx| {
                        match *checked {
                            true => view.chosen.insert(index),
                            false => view.chosen.remove(&index),
                        };
                        cx.notify();
                    })),
            )
            .child(style::engine(&found.engine, color, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                            .children(mark)
                            .when(known, |row| {
                                let text = "Ya la tienes";
                                row.child(div().text_sm().text_color(muted).child(text))
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(muted)
                            .child(details.join(" · ")),
                    )
                    .children(
                        found
                            .warnings
                            .iter()
                            .map(|text| div().text_sm().text_color(warning).child(text.clone())),
                    ),
            )
    }

    fn render_found(&self, found: &Found, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let loose = found.loose.len();
        let with_loose = loose > 0 && self.with_loose;
        let chosen = self.chosen.len();
        let label = match (chosen, with_loose) {
            (0, true) => format!("Importar {}", scripts(loose)),
            (0, false) => "Importar".into(),
            (count, _) => format!("Importar {}", connections(count)),
        };
        let unsupported = found.unsupported.iter();
        let unsupported = unsupported.map(|(name, engine)| format!("«{name}» ({engine})"));
        let unsupported = unsupported.collect::<Vec<_>>().join(", ");
        let rows = found.connections.iter().enumerate();
        let rows: Vec<_> = rows
            .map(|(index, found)| self.render_connection(index, found, cx))
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .mb_2()
                    .text_sm()
                    .text_color(muted)
                    .child("DBeaver no cambia. Las contraseñas pasan al llavero de macOS."),
            )
            .children(rows)
            .when(loose > 0, |list| {
                let label = format!("Guardar también {} sin conexión importable", scripts(loose));
                list.child(
                    div().mt_2().child(
                        Checkbox::new("loose")
                            .label(label)
                            .checked(self.with_loose)
                            .on_change(cx.listener(|view, checked, _, cx| {
                                view.with_loose = *checked;
                                cx.notify();
                            })),
                    ),
                )
            })
            .when(!unsupported.is_empty(), |list| {
                let text = format!("Ferroquery todavía no se conecta a {unsupported}.");
                list.child(style::notice("unsupported", Tone::Quiet, text, cx))
            })
            .when(!found.problems.is_empty(), |list| {
                let text = found.problems.join(" ");
                list.child(style::notice("problems", Tone::Warning, text, cx))
            })
            .child(
                div()
                    .mt_2()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("import")
                            .primary()
                            .label(label)
                            .disabled(chosen == 0 && !with_loose)
                            .on_click(cx.listener(|view, _, _, cx| view.import(cx))),
                    )
                    .child(leave("Cancelar", cx))
                    .child(div().flex_1())
                    .child(other_folder(cx)),
            )
            .into_any_element()
    }

    fn render_done(report: &Report, cx: &mut Context<Self>) -> AnyElement {
        let mut text = format!(
            "Importado: {} y {}.",
            connections(report.connections),
            scripts(report.scripts)
        );
        if report.scripts > 0 {
            text.push_str(" Los scripts de cada conexión están en su pestaña «Archivos».");
        }
        if let Some(folder) = &report.loose {
            let folder = folder.display();
            text.push_str(&format!(" Los que no son de ninguna, en {folder}."));
        }
        let failures = report.failures.join(" ");
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(style::notice("imported", Tone::Success, text, cx))
            .when(!failures.is_empty(), |done| {
                done.child(style::notice("failures", Tone::Danger, failures, cx))
            })
            .child(
                div()
                    .flex()
                    .child(leave("Ver las conexiones", cx).primary()),
            )
            .into_any_element()
    }
}

fn leave(label: &'static str, cx: &mut Context<MigrateView>) -> Button {
    Button::new("leave")
        .label(label)
        .on_click(cx.listener(|_, _, _, cx| cx.emit(Finished)))
}

fn other_folder(cx: &mut Context<MigrateView>) -> Button {
    Button::new("other-folder")
        .ghost()
        .icon(IconName::FolderOpen)
        .label("Buscar en otra carpeta")
        .on_click(cx.listener(|view, _, _, cx| view.choose_folder(cx)))
}

fn connections(count: usize) -> String {
    match count {
        1 => "1 conexión".into(),
        _ => format!("{count} conexiones"),
    }
}

fn scripts(count: usize) -> String {
    match count {
        1 => "1 script".into(),
        _ => format!("{count} scripts"),
    }
}

impl Render for MigrateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let wait = |text: &'static str| div().text_color(muted).child(text).into_any_element();
        let content = match &self.state {
            State::Looking => wait("Buscando los datos de DBeaver…"),
            State::Saving => wait("Importando…"),
            State::Found(found) => self.render_found(found, cx),
            State::Done(report) => Self::render_done(report, cx),
            State::Nothing(reason) => {
                let text = reason.clone().unwrap_or_else(|| {
                    "DBeaver no tiene datos en su carpeta habitual. Si los guardas en otra, \
                     búscala."
                        .into()
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(style::notice("nothing", Tone::Warning, text, cx))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(other_folder(cx))
                            .child(leave("Volver", cx)),
                    )
                    .into_any_element()
            }
        };
        div().id("migrate").size_full().overflow_y_scroll().child(
            div()
                .w_full()
                .max_w(px(820.))
                .mx_auto()
                .p_6()
                .flex()
                .flex_col()
                .gap_2()
                .child(style::heading("Importar de DBeaver"))
                .child(content),
        )
    }
}
