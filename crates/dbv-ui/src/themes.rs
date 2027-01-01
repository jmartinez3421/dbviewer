//! Temas de la aplicación. Cada uno distingue en el editor las tablas, las columnas, los
//! alias y las funciones.

use std::rc::Rc;

use gpui_kit::{
    App, Global, IntoElement, ParentElement as _, Styled as _, Window,
    assets::IconName,
    component::{
        Sizable as _, Theme, ThemeConfig, ThemeMode, ThemeRegistry,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    div,
};
use serde_json::{Value, json};

/// Nombre con el que se guarda la preferencia.
pub const SETTING: &str = "tema";

/// Clave y nombre de cada tema, en el orden del menú.
pub const THEMES: &[(&str, &str)] = &[
    (AUTOMATIC, "Automático"),
    ("claro", "Claro"),
    ("crema", "Crema"),
    ("oscuro", "Oscuro"),
    ("darcula", "Darcula"),
    ("monokai", "Monokai"),
    ("contraste", "Alto contraste"),
];

/// Claro u oscuro, según el sistema.
const AUTOMATIC: &str = "automatico";
const LIGHT: &str = "claro";
const DARK: &str = "oscuro";

/// Una pantalla de trabajo necesita que quepan muchas filas.
const FONT_SIZE: f32 = 15.;

type Save = Rc<dyn Fn(&str)>;

#[derive(Clone)]
struct Themes {
    current: &'static str,
    /// Último tema de cada modo, para volver a él con el botón.
    light: &'static str,
    dark: &'static str,
    save: Option<Save>,
}

impl Global for Themes {}

impl Default for Themes {
    fn default() -> Self {
        Self {
            current: AUTOMATIC,
            light: LIGHT,
            dark: DARK,
            save: None,
        }
    }
}

/// Aplica el tema guardado. `save` recordará el que se elija.
pub fn init(saved: Option<&str>, save: impl Fn(&str) + 'static, cx: &mut App) {
    cx.set_global(Themes {
        save: Some(Rc::new(save)),
        ..Themes::default()
    });
    apply(saved.unwrap_or(AUTOMATIC), cx);
}

pub fn current(cx: &App) -> &'static str {
    cx.try_global::<Themes>()
        .map_or(AUTOMATIC, |themes| themes.current)
}

/// Cambia el tema y lo recuerda.
pub fn choose(id: &str, cx: &mut App) {
    apply(id, cx);
    let save = cx
        .try_global::<Themes>()
        .and_then(|themes| themes.save.clone());
    if let Some(save) = save {
        save(current(cx));
    }
}

/// Pasa de un tema claro a uno oscuro, o al revés, y lo recuerda.
pub fn toggle_dark(cx: &mut App) {
    let themes = cx.try_global::<Themes>().cloned().unwrap_or_default();
    let next = match Theme::global(cx).is_dark() {
        true => themes.light,
        false => themes.dark,
    };
    choose(next, cx);
}

/// Sigue los cambios del sistema mientras el tema sea el automático.
pub fn follow(window: &mut Window, cx: &mut App) {
    window
        .observe_window_appearance(|window, cx| {
            if current(cx) == AUTOMATIC {
                Theme::sync_system_appearance(Some(window), cx);
            }
        })
        .detach();
    let _ = cx;
}

fn apply(id: &str, cx: &mut App) {
    // El guardado puede ser de otra versión.
    let known = THEMES.iter().find(|(known, _)| *known == id);
    let id = known.map_or(AUTOMATIC, |(id, _)| *id);
    let mut themes = cx.try_global::<Themes>().cloned().unwrap_or_default();
    themes.current = id;
    match id {
        AUTOMATIC => {}
        _ if palette(id).dark => themes.dark = id,
        _ => themes.light = id,
    }
    cx.set_global(themes);
    if id == AUTOMATIC {
        let (light, dark) = (config(LIGHT, cx), config(DARK, cx));
        let theme = Theme::global_mut(cx);
        (theme.light_theme, theme.dark_theme) = (Rc::new(light), Rc::new(dark));
        return Theme::sync_system_appearance(None, cx);
    }
    let config = config(id, cx);
    let mode = config.mode;
    let theme = Theme::global_mut(cx);
    match mode {
        ThemeMode::Dark => theme.dark_theme = Rc::new(config),
        ThemeMode::Light => theme.light_theme = Rc::new(config),
    }
    Theme::change(mode, None, cx);
}

/// Colores de un tema. Los de la ventana se derivan de unos pocos.
struct Palette {
    dark: bool,
    window: Surfaces,
    syntax: Ink,
}

struct Surfaces {
    /// Donde se lee y se escribe: el editor, la tabla y los campos.
    background: &'static str,
    /// Lo que lo rodea: la barra de título, el árbol y las barras de botones.
    panel: &'static str,
    /// Lo que está bajo el ratón.
    raised: &'static str,
    border: &'static str,
    foreground: &'static str,
    muted: &'static str,
    primary: &'static str,
    on_primary: &'static str,
    selection: &'static str,
    line: &'static str,
    danger: &'static str,
    warning: &'static str,
    success: &'static str,
}

struct Ink {
    keyword: &'static str,
    function: &'static str,
    kind: &'static str,
    schema: &'static str,
    table: &'static str,
    column: &'static str,
    alias: &'static str,
    string: &'static str,
    number: &'static str,
    parameter: &'static str,
    comment: &'static str,
    operator: &'static str,
}

fn palette(id: &str) -> Palette {
    match id {
        "crema" => Palette {
            dark: false,
            window: Surfaces {
                background: "#fdf6e3",
                panel: "#f5edd6",
                raised: "#ece2c6",
                border: "#dccfa9",
                foreground: "#40525a",
                muted: "#66757a",
                primary: "#1f6f9f",
                on_primary: "#fdf6e3",
                selection: "#268bd240",
                line: "#f5edd6",
                danger: "#b3261e",
                warning: "#8a5300",
                success: "#2f7030",
            },
            syntax: Ink {
                keyword: "#5d6b00",
                function: "#1c6ea4",
                kind: "#8a6400",
                schema: "#55666c",
                table: "#b03c0e",
                column: "#6340a8",
                alias: "#14766f",
                string: "#1b7a46",
                number: "#b8246f",
                parameter: "#b8246f",
                comment: "#78827c",
                operator: "#40525a",
            },
        },
        "darcula" => Palette {
            dark: true,
            window: Surfaces {
                background: "#2b2b2b",
                panel: "#313335",
                raised: "#3c3f41",
                border: "#4b4e50",
                foreground: "#bbc3cb",
                muted: "#999da0",
                primary: "#3d6fa5",
                on_primary: "#ffffff",
                selection: "#2f65ca90",
                line: "#323232",
                danger: "#ff8a80",
                warning: "#e5b45a",
                success: "#8cc47c",
            },
            syntax: Ink {
                keyword: "#d9853f",
                function: "#ffc66d",
                kind: "#dd9a5f",
                schema: "#a9b7c6",
                table: "#7fb5dd",
                column: "#c792ea",
                alias: "#5fbfa5",
                string: "#7fa86a",
                number: "#7aa3d0",
                parameter: "#d3ca4a",
                comment: "#8f8f8f",
                operator: "#bbc3cb",
            },
        },
        "monokai" => Palette {
            dark: true,
            window: Surfaces {
                background: "#272822",
                panel: "#2e2f28",
                raised: "#3a3b33",
                border: "#4b4c43",
                foreground: "#f8f8f2",
                muted: "#a9a894",
                primary: "#a6e22e",
                on_primary: "#1e1f1a",
                selection: "#75715e80",
                line: "#32332b",
                danger: "#ff8a9e",
                warning: "#e6db74",
                success: "#a6e22e",
            },
            syntax: Ink {
                keyword: "#ff5c93",
                function: "#a6e22e",
                kind: "#66d9ef",
                schema: "#c4c3b0",
                table: "#fd9f3c",
                column: "#66d9ef",
                alias: "#f5b8d0",
                string: "#e6db74",
                number: "#b995ff",
                parameter: "#b995ff",
                comment: "#9a967f",
                operator: "#f8f8f2",
            },
        },
        "contraste" => Palette {
            dark: true,
            window: Surfaces {
                background: "#000000",
                panel: "#0c0c0c",
                raised: "#3a3a3a",
                border: "#8a8a8a",
                foreground: "#ffffff",
                muted: "#d0d0d0",
                primary: "#ffd60a",
                on_primary: "#000000",
                selection: "#2f6fffa0",
                line: "#1a1a1a",
                danger: "#ff8f8f",
                warning: "#ffd60a",
                success: "#5dff7f",
            },
            syntax: Ink {
                keyword: "#ff9ecb",
                function: "#ffe45c",
                kind: "#ffb86b",
                schema: "#d8d8d8",
                table: "#6ee7ff",
                column: "#c9a7ff",
                alias: "#5dffb0",
                string: "#a8ff78",
                number: "#ffb0a0",
                parameter: "#ffb0a0",
                comment: "#b5b5b5",
                operator: "#ffffff",
            },
        },
        "oscuro" => Palette {
            dark: true,
            window: Surfaces {
                background: "#1e1f22",
                panel: "#2b2d30",
                raised: "#3a3d42",
                border: "#3d4046",
                foreground: "#dfe1e5",
                muted: "#a0a4ac",
                primary: "#2f6be4",
                on_primary: "#ffffff",
                selection: "#3574f060",
                line: "#26282c",
                danger: "#ff8b8b",
                warning: "#e8b44f",
                success: "#7bc47f",
            },
            syntax: Ink {
                keyword: "#ff7b9c",
                function: "#e5c07b",
                kind: "#f0a468",
                schema: "#a9b1bd",
                table: "#79b8ff",
                column: "#c08cff",
                alias: "#56d4bc",
                string: "#8fce7d",
                number: "#f2a272",
                parameter: "#f2a272",
                comment: "#8b929c",
                operator: "#c9d1d9",
            },
        },
        _ => Palette {
            dark: false,
            window: Surfaces {
                background: "#ffffff",
                panel: "#f5f6f8",
                raised: "#e6e8ee",
                border: "#dcdfe6",
                foreground: "#1f2329",
                muted: "#5f6673",
                primary: "#2f6be4",
                on_primary: "#ffffff",
                selection: "#3574f033",
                line: "#f3f6fc",
                danger: "#c62a36",
                warning: "#8f5a00",
                success: "#1d7a36",
            },
            syntax: Ink {
                keyword: "#c0264c",
                function: "#8a5a00",
                kind: "#a04a10",
                schema: "#5c6570",
                table: "#0a5fc2",
                column: "#7a3fb8",
                alias: "#0b7468",
                string: "#2b7a1f",
                number: "#a8420c",
                parameter: "#a8420c",
                comment: "#6b7280",
                operator: "#3a414a",
            },
        },
    }
}

fn config(id: &str, cx: &App) -> ThemeConfig {
    let palette = palette(id);
    let name = THEMES.iter().find(|(known, _)| *known == id);
    let registry = ThemeRegistry::global(cx);
    let base = match palette.dark {
        true => registry.default_dark_theme(),
        false => registry.default_light_theme(),
    };
    let mut config = serde_json::to_value(&**base).expect("el tema de siempre");
    config["name"] = name.map_or("", |(_, name)| *name).into();
    config["is_default"] = false.into();
    let ink = &palette.syntax;
    let highlight = &mut config["highlight"];
    let styles = [
        ("keyword", ink.keyword),
        ("function", ink.function),
        ("type", ink.kind),
        ("label", ink.schema),
        ("title", ink.table),
        ("property", ink.column),
        ("variable.special", ink.alias),
        ("string", ink.string),
        ("number", ink.number),
        ("attribute", ink.parameter),
        ("comment", ink.comment),
        ("operator", ink.operator),
        ("punctuation", ink.operator),
    ];
    for (name, color) in styles {
        highlight["syntax"][name] = json!({ "color": color });
    }
    highlight["syntax"]["keyword"]["font_weight"] = 700.into();
    highlight["syntax"]["comment"]["font_style"] = "italic".into();
    paint(&palette, &mut config);
    serde_json::from_value(config).expect("un tema válido")
}

fn paint(palette: &Palette, config: &mut Value) {
    let (window, ink) = (&palette.window, &palette.syntax);
    config["font.size"] = FONT_SIZE.into();
    let highlight = &mut config["highlight"];
    highlight["editor.background"] = window.background.into();
    highlight["editor.foreground"] = window.foreground.into();
    highlight["editor.active_line.background"] = window.line.into();
    highlight["editor.line_number"] = window.muted.into();
    highlight["editor.active_line_number"] = window.foreground.into();
    let groups: [(&str, &[&str]); 18] = [
        (
            window.background,
            &[
                "background",
                "table.background",
                "list.background",
                "tab.active.background",
                "accordion.background",
            ],
        ),
        (
            window.panel,
            &[
                "title_bar.background",
                "popover.background",
                "sidebar.background",
                "tab_bar.background",
                "table.head.background",
                "table.even.background",
                "list.head.background",
                "list.even.background",
                "status_bar.background",
                "group_box.background",
            ],
        ),
        (
            window.raised,
            &[
                "muted.background",
                "accent.background",
                "secondary.background",
                "secondary.active.background",
                "table.hover.background",
                "list.hover.background",
                "sidebar.accent.background",
                "skeleton.background",
            ],
        ),
        (
            window.border,
            &[
                "border",
                "input.border",
                "table.row.border",
                "title_bar.border",
                "sidebar.border",
                "status_bar.border",
                "window.border",
            ],
        ),
        (
            window.foreground,
            &[
                "foreground",
                "popover.foreground",
                "accent.foreground",
                "secondary.foreground",
                "sidebar.foreground",
                "sidebar.accent.foreground",
                "tab.active.foreground",
                "caret",
                "link",
                "link.hover",
                "link.active",
            ],
        ),
        (
            window.muted,
            &[
                "muted.foreground",
                "table.head.foreground",
                "tab.foreground",
            ],
        ),
        (
            window.primary,
            &[
                "primary.background",
                "slider.background",
                "ring",
                "drag.border",
                "table.active.border",
                "list.active.border",
                "progress.bar.background",
            ],
        ),
        (window.on_primary, &["primary.foreground"]),
        // Los que escriben sobre estos colores lo hacen con el del fondo.
        (window.danger, &["danger.background", "base.red"]),
        (window.warning, &["warning.background"]),
        (window.success, &["success.background"]),
        (
            window.background,
            &[
                "danger.foreground",
                "warning.foreground",
                "success.foreground",
            ],
        ),
        // Cada cosa tiene en el árbol el mismo color que en el editor.
        (ink.table, &["base.blue"]),
        (ink.column, &["base.magenta"]),
        (ink.alias, &["base.cyan"]),
        (ink.function, &["base.yellow"]),
        (ink.string, &["base.green"]),
        (
            window.selection,
            &[
                "selection.background",
                "table.active.background",
                "list.active.background",
            ],
        ),
    ];
    let colors = config["colors"].as_object_mut().expect("los colores");
    for (color, names) in groups {
        for name in names {
            colors.insert((*name).into(), color.into());
        }
    }
    // Estos se calculan a partir del color de partida, que ya no es el de siempre.
    for name in [
        "primary.hover.background",
        "primary.active.background",
        "secondary.hover.background",
    ] {
        colors.remove(name);
    }
}

/// Botón para cambiar entre claro y oscuro, y otro con todos los temas.
pub fn picker(cx: &App) -> impl IntoElement {
    let (icon, tip) = match Theme::global(cx).is_dark() {
        true => (IconName::Sun, "Pasar al modo claro"),
        false => (IconName::Moon, "Pasar al modo oscuro"),
    };
    let button = |id: &'static str, icon| Button::new(id).ghost().small().icon(icon);
    div()
        .flex()
        .flex_shrink_0()
        .child(
            button("dark", icon)
                .accessibility_label(tip)
                .tooltip(tip)
                .on_click(|_, _, cx| toggle_dark(cx)),
        )
        .child(
            button("theme", IconName::Palette)
                .accessibility_label("Tema")
                .tooltip("Colores de la aplicación y del editor")
                .dropdown_menu(|menu, _, cx| menu_of_themes(menu, cx)),
        )
}

fn menu_of_themes(menu: PopupMenu, cx: &App) -> PopupMenu {
    let current = current(cx);
    let item = |id: &'static str, name: &'static str| {
        PopupMenuItem::new(name)
            .checked(id == current)
            .on_click(move |_, _, cx| choose(id, cx))
    };
    let group = |menu: PopupMenu, title: &'static str, dark: bool| {
        let themes = THEMES.iter().filter(|(id, _)| *id != AUTOMATIC);
        let themes = themes.filter(|(id, _)| palette(id).dark == dark);
        themes.fold(menu.separator().label(title), |menu, (id, name)| {
            menu.item(item(id, name))
        })
    };
    let menu = menu.item(item(AUTOMATIC, "Automático, como el sistema"));
    let menu = group(menu, "Claros", false);
    group(menu, "Oscuros", true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: &str) -> f64 {
        let channel = |at: usize| {
            let value = u8::from_str_radix(&color[at..at + 2], 16).unwrap();
            let value = f64::from(value) / 255.;
            match value <= 0.03928 {
                true => value / 12.92,
                false => ((value + 0.055) / 1.055).powf(2.4),
            }
        };
        0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
    }

    fn contrast(a: &str, b: &str) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Distancia entre dos colores, de 0 a 765.
    fn distance(a: &str, b: &str) -> i32 {
        let channel = |color: &str, at: usize| i32::from_str_radix(&color[at..at + 2], 16).unwrap();
        let apart = |at| (channel(a, at) - channel(b, at)).abs();
        apart(1) + apart(3) + apart(5)
    }

    #[test]
    fn everything_can_be_read_and_told_apart() {
        for (id, _) in &THEMES[1..] {
            let palette = palette(id);
            let ink = &palette.syntax;
            let window = &palette.window;
            let background = window.background;
            assert!(contrast(window.foreground, background) > 7., "{id}");
            assert!(contrast(window.foreground, window.raised) > 4.5, "{id}");
            assert!(contrast(window.muted, window.panel) > 4., "{id}");
            assert!(contrast(window.on_primary, window.primary) > 4.5, "{id}");
            for color in [window.danger, window.warning, window.success] {
                assert!(contrast(color, background) > 4.5, "{id} {color}");
                assert!(contrast(color, window.panel) > 4.5, "{id} {color}");
            }
            for color in [
                ink.keyword,
                ink.function,
                ink.kind,
                ink.schema,
                ink.table,
                ink.column,
                ink.alias,
                ink.string,
                ink.number,
                ink.parameter,
                ink.operator,
            ] {
                assert!(contrast(color, background) > 4.5, "{id} {color}");
            }
            assert!(contrast(ink.comment, background) > 3.5, "{id}");
            // Las columnas se confunden fácilmente con lo que tienen al lado.
            for other in [
                ink.keyword,
                ink.function,
                ink.table,
                ink.alias,
                ink.string,
                ink.number,
                ink.operator,
            ] {
                assert!(distance(ink.column, other) > 90, "{id} {other}");
            }
        }
    }
}
