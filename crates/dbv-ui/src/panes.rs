//! Paneles que recuerdan su tamaño.

use std::ops::Range;

use dbv_app::panes::Panes;
use gpui_kit::{
    App, Entity, Pixels, Window,
    component::resizable::{ResizablePanel, ResizablePanelGroup, ResizableState, resizable_panel},
    px,
};

/// Uno de los dos paneles de un grupo. El otro ocupa lo que quede.
pub(crate) struct Pane {
    pub name: &'static str,
    pub index: usize,
    pub default: f32,
    pub range: Range<f32>,
}

impl Pane {
    /// Con el tamaño que se le dio la última vez.
    pub fn panel(&self, panes: Option<&Panes>) -> ResizablePanel {
        let saved = panes.and_then(|panes| panes.size(self.name));
        let size = saved.map_or(self.default, |size| size as f32);
        resizable_panel()
            .size(px(size.clamp(self.range.start, self.range.end)))
            .size_range(px(self.range.start)..px(self.range.end))
    }

    /// Recuerda el tamaño cuando se suelta el separador.
    pub fn remember(
        &self,
        group: ResizablePanelGroup,
        panes: Option<&Panes>,
    ) -> ResizablePanelGroup {
        let (name, index, panes) = (self.name, self.index, panes.cloned());
        group.on_resize(
            move |state: &Entity<ResizableState>, _: &mut Window, cx: &mut App| {
                let size = state.read(cx).sizes().get(index).copied();
                if let (Some(panes), Some(size)) = (&panes, size.map(Pixels::as_f32)) {
                    panes.resize(name, size.round() as u32);
                }
            },
        )
    }
}
