//! Sugerencias del editor, con el menú de los componentes.

use dbv_app::complete::Completer;
use gpui_kit::{
    App, Result, Task, Window,
    component::input::{CompletionProvider, Rope, RopeExt as _},
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, Range, TextEdit,
};

pub struct Suggest(pub Completer);

impl CompletionProvider for Suggest {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let (rope, completer) = (text.clone(), self.0.clone());
        cx.background_executor().spawn(async move {
            let found = completer.suggest(rope.to_string(), offset).await;
            let range = Range::new(
                rope.offset_to_position(found.start),
                rope.offset_to_position(offset),
            );
            // El menú resalta tantas letras como tenga esto.
            let typed = rope.slice(found.start..offset).to_string();
            let items = found.items.into_iter().map(|suggestion| CompletionItem {
                label: suggestion.label,
                filter_text: Some(typed.clone()),
                detail: (!suggestion.detail.is_empty()).then_some(suggestion.detail),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                    range,
                    suggestion.text,
                ))),
                ..CompletionItem::default()
            });
            Ok(CompletionResponse::Array(items.collect()))
        })
    }

    /// Al escribir un nombre o un punto, pero no al pegar un texto.
    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        let mut chars = new_text.chars();
        matches!((chars.next(), chars.next()), (Some(c), None) if c.is_alphanumeric() || "_.".contains(c))
    }
}
