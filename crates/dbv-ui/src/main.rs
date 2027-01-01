//! Interfaz GPUI y raíz de composición.

use dbv_app as _;
use dbv_core as _;
use dbv_driver_mock as _;
use dbv_driver_mysql as _;
use dbv_driver_postgres as _;
use dbv_sql as _;
use dbv_storage as _;
use dbv_transport as _;
use gpui_kit::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, TaskExt as _,
    Window, WindowOptions, div,
};

struct Shell;

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child("DBViewer")
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Shell))
                .detach_and_log_err(cx);
        });
}
