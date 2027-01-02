//! Sugerencias y ayuda del editor, con los menús de los componentes.

use std::{ops::Range, rc::Rc};

use dbv_app::complete::{Completer, Kind, Suggestion};
use dbv_core::capabilities::Language;
use dbv_sql::functions::call;
use gpui_kit::{
    App, Result, Task, Window,
    component::input::{
        CompletionHighlighter, CompletionProvider, HoverProvider, Rope, RopeExt as _,
        SignatureHelpProvider, highlight_characters, highlight_contains,
    },
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Hover, HoverContents, InsertTextFormat, MarkupContent, MarkupKind, ParameterInformation,
    ParameterLabel, SignatureHelp, SignatureHelpContext, SignatureInformation, TextEdit,
};

#[derive(Clone)]
pub struct Suggest(pub Completer);

pub(crate) fn range(text: &Rope, range: &Range<usize>) -> lsp_types::Range {
    let position = |at| text.offset_to_position(at);
    lsp_types::Range::new(position(range.start), position(range.end))
}

/// Resalta las letras escritas allí donde estén.
pub(crate) fn highlighter() -> Rc<CompletionHighlighter> {
    Rc::new(|query, item| {
        let typed = item.filter_text.as_deref().unwrap_or(query);
        let typed = typed.trim_matches(['"', '`', '\'', '[', ']']);
        match highlight_contains(typed, item) {
            found if found.is_empty() => highlight_characters(typed, item),
            found => found,
        }
    })
}

fn item(suggestion: Suggestion, range: lsp_types::Range, typed: &str) -> CompletionItem {
    // En un fragmento con un hueco para el cursor, estos signos tienen significado.
    let escape = |text: &str| {
        let text = text.replace('\\', "\\\\").replace('$', "\\$");
        text.replace('}', "\\}")
    };
    let (text, format) = match suggestion.cursor {
        Some(at) => {
            let (before, after) = suggestion.text.split_at(at);
            let text = format!("{}$0{}", escape(before), escape(after));
            (text, InsertTextFormat::SNIPPET)
        }
        None => (suggestion.text, InsertTextFormat::PLAIN_TEXT),
    };
    CompletionItem {
        label: suggestion.label,
        kind: Some(match suggestion.kind {
            Kind::Word => CompletionItemKind::KEYWORD,
            Kind::Function => CompletionItemKind::FUNCTION,
            Kind::Type => CompletionItemKind::TYPE_PARAMETER,
            Kind::Column => CompletionItemKind::FIELD,
            Kind::Table => CompletionItemKind::CLASS,
            Kind::Clause => CompletionItemKind::SNIPPET,
        }),
        filter_text: Some(typed.to_owned()),
        detail: (!suggestion.detail.is_empty()).then_some(suggestion.detail),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, text))),
        insert_text_format: Some(format),
        ..CompletionItem::default()
    }
}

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
            let replaced = range(&rope, &(found.start..found.end.max(offset)));
            let typed = rope.slice(found.start.min(offset)..offset).to_string();
            let items = found.items.into_iter();
            let items = items.map(|suggestion| item(suggestion, replaced, &typed));
            Ok(CompletionResponse::Array(items.collect()))
        })
    }

    /// Al escribir un nombre, un punto o unas comillas, pero no al pegar un texto.
    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        let mut chars = new_text.chars();
        let syntax = self.0.syntax();
        let quotes: &[char] = match syntax.language {
            Language::MongoDb => &['"', '\'', '$'],
            // También lo que suele separar las partes de una clave.
            Language::Redis => &['"', '\'', ':', '-', '/', '{'],
            Language::Sql if syntax.backticks => &['`'],
            Language::Sql if syntax.brackets => &['[', '"'],
            Language::Sql => &['"'],
        };
        let names = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.') || quotes.contains(&c);
        matches!((chars.next(), chars.next()), (Some(c), None) if names(c))
    }
}

impl HoverProvider for Suggest {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        let (rope, completer) = (text.clone(), self.0.clone());
        cx.background_executor().spawn(async move {
            let Some(found) = completer.describe(rope.to_string(), offset).await else {
                return Ok(None);
            };
            let code = |text: &str| format!("`{}`", text.replace('`', "'"));
            let mut lines = vec![code(&found.title), String::new()];
            let columns = found.columns.iter();
            lines.extend(columns.map(|(name, kind)| format!("- {} {}", code(name), code(kind))));
            if found.more > 0 {
                lines.push(format!("- y {} más", found.more));
            }
            Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: lines.join("\n"),
                }),
                range: Some(range(&rope, &found.range)),
            }))
        })
    }
}

impl SignatureHelpProvider for Suggest {
    fn signature_help(
        &self,
        text: &Rope,
        offset: usize,
        _: SignatureHelpContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<Option<SignatureHelp>>> {
        let syntax = self.0.syntax();
        let redis = syntax.language == Language::Redis;
        let found = call(&text.to_string(), offset, syntax);
        let help = found.and_then(|(function, argument)| {
            let arguments = function.arguments.filter(|text| !text.is_empty())?;
            let parameters: Vec<_> = arguments
                .split(if redis { " " } else { ", " })
                .map(|name| ParameterInformation {
                    label: ParameterLabel::Simple(name.to_owned()),
                    documentation: None,
                })
                .collect();
            // Las que admiten cualquier número de argumentos acaban en «…».
            let active = argument.min(parameters.len() - 1) as u32;
            Some(SignatureHelp {
                signatures: vec![SignatureInformation {
                    label: match redis {
                        true => format!("{} {arguments}", function.name),
                        false => format!("{}({arguments})", function.name),
                    },
                    documentation: None,
                    parameters: Some(parameters),
                    active_parameter: Some(active),
                }],
                active_signature: Some(0),
                active_parameter: Some(active),
            })
        });
        Task::ready(Ok(help))
    }

    fn is_signature_help_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        match self.0.syntax().language {
            Language::Redis => new_text == " ",
            _ => new_text.starts_with(['(', ',']),
        }
    }
}
