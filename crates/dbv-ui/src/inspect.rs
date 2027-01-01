//! Panel con el valor entero de una celda.

use std::fmt::Write as _;

use dbv_app::export::full_text;
use dbv_core::{
    page::ValueRef,
    value::{Column, Value},
};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Editor, EditorState},
    },
    div,
};

use crate::style;

/// Más allá solo se ve el principio, para no retrasar la interfaz.
const MAX_TEXT: usize = 1024 * 1024;
const MAX_BYTES: usize = 64 * 1024;

pub enum InspectorEvent {
    Close,
    /// Cambiar el valor que se ve.
    Edit,
}

impl EventEmitter<InspectorEvent> for Inspector {}

pub struct Inspector {
    title: SharedString,
    note: SharedString,
    /// El valor como se copia: entero y tal cual.
    full: Option<String>,
    /// El resultado se puede editar.
    pub editable: bool,
    /// Lo que se enseña.
    shown: Entity<EditorState>,
}

impl Inspector {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            title: "Inspector".into(),
            note: "Elige una celda.".into(),
            full: None,
            editable: false,
            shown: cx.new(|cx| EditorState::new(window, cx).language("json")),
        }
    }

    pub fn show(
        &mut self,
        column: &Column,
        row: String,
        value: ValueRef<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let full = full_text(value);
        let (text, note) = describe(value, full.as_deref());
        self.title = format!("{}, {row}", column.name).into();
        self.note = format!("{}. {note}", column.native_type).into();
        self.full = full;
        self.shown
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        cx.notify();
    }

    pub fn clear(&mut self, note: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.title = "Inspector".into();
        self.note = note.into();
        self.full = None;
        self.shown
            .update(cx, |editor, cx| editor.set_value("", window, cx));
        cx.notify();
    }

    /// Lo que se ve.
    pub fn text(&self, cx: &gpui_kit::App) -> SharedString {
        self.shown.read(cx).value()
    }
}

/// Texto para leer y una nota sobre él.
fn describe(value: ValueRef<'_>, full: Option<&str>) -> (String, String) {
    let Some(full) = full else {
        return (String::new(), "Es nulo".into());
    };
    if let ValueRef::Other(Value::Bytes(bytes)) = value {
        let cut = match bytes.len() > MAX_BYTES {
            true => ", se ven los primeros 64 KB",
            false => "",
        };
        return (dump(bytes), format!("{} bytes{cut}", bytes.len()));
    }
    let size = format!("{} caracteres", full.chars().count());
    if full.len() > MAX_TEXT {
        let end = full.floor_char_boundary(MAX_TEXT);
        let note = format!("{size}, se ve el primer megabyte");
        return (full[..end].to_owned(), note);
    }
    match full.trim_start().starts_with(['{', '[']) && is_json(full) {
        true => (indent(full), format!("JSON, {size}")),
        false => (full.to_owned(), size),
    }
}

fn is_json(text: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// Reparte un JSON válido en líneas sin cambiar sus números, textos ni orden.
fn indent(json: &str) -> String {
    let mut out = String::with_capacity(json.len() * 2);
    let mut depth = 0;
    let mut chars = json.chars().peekable();
    let line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                out.push(c);
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                match chars.next_if(|c| matches!(c, '}' | ']')) {
                    Some(close) => out.push(close),
                    None => {
                        depth += 1;
                        line(&mut out, depth);
                    }
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                line(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                line(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    out
}

/// Posición, bytes y caracteres legibles, de 8 en 8.
fn dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (index, line) in bytes.chunks(8).take(MAX_BYTES / 8).enumerate() {
        let hex: Vec<_> = line.iter().map(|byte| format!("{byte:02x}")).collect();
        let readable = line.iter().map(|byte| match byte {
            b' '..=b'~' => char::from(*byte),
            _ => '.',
        });
        let readable: String = readable.collect();
        let _ = writeln!(out, "{:08x}  {:<23}  {readable}", index * 8, hex.join(" "));
    }
    out
}

impl Render for Inspector {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        div()
            .size_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(border)
            .child(
                style::bar(cx)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.title.clone()),
                    )
                    .children(self.editable.then(|| {
                        Button::new("edit-value")
                            .ghost()
                            .xsmall()
                            .label("Editar")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(InspectorEvent::Edit)))
                    }))
                    .children(self.full.clone().map(|full| {
                        Button::new("copy-value")
                            .ghost()
                            .xsmall()
                            .label("Copiar")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(full.clone()));
                            })
                    }))
                    .child(
                        Button::new("close-inspector")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Cerrar")
                            .tooltip("Cerrar")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(InspectorEvent::Close))),
                    ),
            )
            .child(
                div()
                    .id("value-note")
                    .role(Role::Status)
                    .aria_label(self.note.clone())
                    .test_support()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .child(self.note.clone()),
            )
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.shown)
                        .aria_label("Valor")
                        .bordered(false)
                        .readonly(true)
                        .h_full(),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(value: ValueRef<'_>) -> (String, String) {
        describe(value, full_text(value).as_deref())
    }

    #[test]
    fn json_is_spread_without_changing_it() {
        let json = Value::Json(r#"{"z": 1.10,"a":[1, {}, [ ], "b,\"}"]}"#.into());
        let (text, note) = shown(ValueRef::Other(&json));
        let expected = "{\n  \"z\": 1.10,\n  \"a\": [\n    1,\n    {},\n    [],\n    \
                        \"b,\\\"}\"\n  ]\n}";
        assert_eq!(text, expected);
        assert!(note.starts_with("JSON, "));
        // También si la columna es de texto.
        assert_eq!(shown(ValueRef::Text("[1]")).0, "[\n  1\n]");
        assert_eq!(shown(ValueRef::Text("[1")).0, "[1");
    }

    #[test]
    fn bytes_are_listed_with_their_text() {
        let bytes = Value::Bytes(b"hola, mundo entero\0".to_vec());
        let (text, note) = shown(ValueRef::Other(&bytes));
        let first = "00000000  68 6f 6c 61 2c 20 6d 75  hola, mu";
        assert_eq!(text.lines().next(), Some(first));
        assert!(text.lines().nth(2).unwrap().ends_with("  ro."));
        assert_eq!(note, "19 bytes");
    }

    #[test]
    fn what_cannot_be_shown_whole_says_so() {
        let long = "ñ".repeat(MAX_TEXT);
        let (text, note) = shown(ValueRef::Text(&long));
        assert_eq!(text.len(), MAX_TEXT);
        assert_eq!(
            note,
            format!("{MAX_TEXT} caracteres, se ve el primer megabyte")
        );
        assert_eq!(shown(ValueRef::Null).1, "Es nulo");
        assert_eq!(shown(ValueRef::Text("")).1, "0 caracteres");
    }
}
