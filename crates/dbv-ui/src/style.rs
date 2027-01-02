//! Piezas comunes a todas las pantallas. Lo que se parece se dibuja igual.

use dbv_core::profile::Color;
use gpui_kit::{
    AnyElement, App, Div, ElementId, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TitlebarOptions, WindowOptions,
    assets::IconName,
    base::TestSupportExt as _,
    component::{ActiveTheme as _, Icon, Sizable as _, TitleBar},
    div, point,
    prelude::FluentBuilder as _,
    px, rgb, size,
};

use crate::icons;

/// Alto de la barra de título, que también lleva el nombre de la conexión.
const TITLE_HEIGHT: f32 = 40.;
/// Alto de las barras que van encima de un panel.
pub(crate) const BAR_HEIGHT: f32 = 38.;

/// Importancia de un aviso.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Danger,
    Warning,
    Success,
    Quiet,
}

impl Tone {
    pub fn color(self, cx: &App) -> Hsla {
        let theme = cx.theme();
        match self {
            Self::Danger => theme.danger,
            Self::Warning => theme.warning,
            Self::Success => theme.success,
            Self::Quiet => theme.muted_foreground,
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Danger => IconName::CircleX,
            Self::Warning => IconName::TriangleAlert,
            Self::Success => IconName::CircleCheck,
            Self::Quiet => IconName::Info,
        }
    }
}

/// La ventana, con la barra de título dibujada por la aplicación.
pub fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Ferroquery".into()),
            traffic_light_position: Some(point(px(13.), px(13.))),
            ..TitleBar::title_bar_options()
        }),
        window_min_size: Some(size(px(720.), px(480.))),
        ..TitleBar::window_options()
    }
}

pub(crate) fn title_bar(cx: &App) -> TitleBar {
    TitleBar::new()
        .h(px(TITLE_HEIGHT))
        .pr_2()
        .bg(cx.theme().title_bar)
}

/// Barra de botones o de campos encima de un panel.
pub(crate) fn bar(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_1()
        .h(px(BAR_HEIGHT))
        .px_2()
        .border_b_1()
        .border_color(theme.border)
        .bg(theme.title_bar)
}

/// Raya entre dos grupos de botones.
pub(crate) fn divider(cx: &App) -> Div {
    div()
        .flex_shrink_0()
        .w(px(1.))
        .h(px(18.))
        .mx_1()
        .bg(cx.theme().border)
}

/// Aviso a todo el ancho. Los botones se añaden detrás.
pub(crate) fn notice(
    id: impl Into<ElementId>,
    tone: Tone,
    text: impl Into<SharedString>,
    cx: &App,
) -> Div {
    let (text, color) = (text.into(), tone.color(cx));
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_2()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(cx.theme().border)
        .when(tone != Tone::Quiet, |bar| bar.bg(color.opacity(0.1)))
        .text_sm()
        .child(Icon::new(tone.icon()).small().text_color(color))
        .child(
            div()
                .id(id)
                .role(Role::Status)
                .aria_label(text.clone())
                .test_support()
                .min_w_0()
                .child(text),
        )
}

/// Etiqueta corta junto a un nombre.
pub(crate) fn badge(
    id: impl Into<ElementId>,
    tone: Tone,
    text: &'static str,
    cx: &App,
) -> AnyElement {
    let color = tone.color(cx);
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(text)
        .test_support()
        .flex_shrink_0()
        .px_1p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(color.opacity(0.5))
        .bg(color.opacity(0.12))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(text)
        .into_any_element()
}

/// Punto de color que resume un estado.
pub(crate) fn dot(tone: Tone, cx: &App) -> Div {
    div()
        .flex_shrink_0()
        .size(px(7.))
        .rounded_full()
        .bg(tone.color(cx))
}

/// El color elegido para una conexión o, sin él, el de su motor.
pub(crate) fn connection_color(engine: &str, chosen: Option<Color>) -> Color {
    chosen.unwrap_or(match engine {
        "postgres" => Color::Blue,
        "mysql" => Color::Orange,
        "mongodb" => Color::Green,
        "redis" => Color::Red,
        "sqlserver" => Color::Purple,
        _ => Color::Gray,
    })
}

pub(crate) fn color_name(color: Color) -> &'static str {
    match color {
        Color::Red => "Rojo",
        Color::Orange => "Naranja",
        Color::Yellow => "Amarillo",
        Color::Green => "Verde",
        Color::Teal => "Turquesa",
        Color::Blue => "Azul",
        Color::Purple => "Morado",
        Color::Pink => "Rosa",
        Color::Gray => "Gris",
    }
}

/// No sale del tema: en algunos hay colores que casi no se distinguen entre sí.
pub(crate) fn paint(color: Color, cx: &App) -> Hsla {
    let (light, dark) = match color {
        Color::Red => (0xd93036, 0xff6b6f),
        Color::Orange => (0xd96b00, 0xff9d42),
        Color::Yellow => (0xb08900, 0xf0cc4a),
        Color::Green => (0x2b8a3e, 0x5fd07a),
        Color::Teal => (0x0b8793, 0x4fd0db),
        Color::Blue => (0x2468c9, 0x6caaff),
        Color::Purple => (0x7c4ddb, 0xb794f6),
        Color::Pink => (0xcb3690, 0xf582c4),
        Color::Gray => (0x69727d, 0x9ca6b1),
    };
    rgb(if cx.theme().is_dark() { dark } else { light }).into()
}

/// Cuadro con el logotipo de un motor.
pub(crate) fn engine(id: &str, color: Color, cx: &App) -> Div {
    let color = paint(color, cx);
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(34.))
        .rounded(cx.theme().radius)
        .bg(color.opacity(0.15))
        .child(icons::engine(id).size(px(22.)).text_color(color))
}

/// Lo que se ve en un panel que aún no tiene nada.
pub(crate) fn empty(
    icon: IconName,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .p_6()
        .child(
            Icon::new(icon)
                .size(px(28.))
                .mb_2()
                .text_color(muted.opacity(0.6)),
        )
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_center()
                .child(title.into()),
        )
        .child(
            div()
                .text_sm()
                .text_center()
                .text_color(muted)
                .child(hint.into()),
        )
        .into_any_element()
}

/// Título de una pantalla.
pub(crate) fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_xl()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}
