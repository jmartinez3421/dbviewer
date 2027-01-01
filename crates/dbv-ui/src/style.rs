//! Piezas comunes a todas las pantallas. Lo que se parece se dibuja igual.

use gpui_kit::{
    AnyElement, App, Div, ElementId, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TitlebarOptions, WindowOptions,
    assets::IconName,
    base::TestSupportExt as _,
    component::{ActiveTheme as _, Icon, Sizable as _, TitleBar},
    div, point,
    prelude::FluentBuilder as _,
    px, size,
};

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

/// Cuadro con el color y las iniciales de un motor.
pub(crate) fn engine(id: &str, cx: &App) -> Div {
    let theme = cx.theme();
    let (letters, color) = match id {
        "postgres" => ("Pg", theme.blue),
        "mysql" => ("My", theme.yellow),
        "mongodb" => ("Mg", theme.green),
        _ => ("DB", theme.muted_foreground),
    };
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(34.))
        .rounded(theme.radius)
        .bg(color.opacity(0.15))
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(letters)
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
