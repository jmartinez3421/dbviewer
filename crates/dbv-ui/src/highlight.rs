//! Colores del editor, según lo que es cada palabra y no solo cómo se escribe.

use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc};

use dbv_core::capabilities::Syntax;
use dbv_sql::roles::{Role, read, segments};
use gpui_kit::{
    Context, HighlightStyle, SharedString, Window,
    component::input::{
        EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
        InputHighlighterFactory, Rope, RopeExt as _, SyntaxContext,
    },
};

/// Con qué nombre busca un tema el color de cada cosa.
pub(crate) fn style_name(role: Role) -> Option<&'static str> {
    Some(match role {
        Role::Keyword => "keyword",
        Role::Function => "function",
        Role::Type => "type",
        Role::Schema => "label",
        Role::Table => "title",
        Role::Column => "property",
        Role::Alias => "variable.special",
        Role::String => "string",
        Role::Number => "number",
        Role::Parameter => "attribute",
        Role::Comment => "comment",
        Role::Operator => "operator",
        Role::Punctuation => "punctuation",
        Role::Plain => return None,
    })
}

pub fn factory(syntax: Syntax) -> InputHighlighterFactory {
    Rc::new(move |_| {
        Some(Box::new(Highlighter {
            syntax,
            text: String::new(),
            segments: Vec::new(),
            read: RefCell::default(),
        }))
    })
}

type Roles = Rc<Vec<(Range<usize>, Role)>>;

struct Highlighter {
    syntax: Syntax,
    text: String,
    segments: Vec<Range<usize>>,
    /// Solo se analizan las sentencias que se ven.
    read: RefCell<HashMap<usize, Roles>>,
}

impl Highlighter {
    fn roles(&self, segment: usize) -> Roles {
        let mut read_ones = self.read.borrow_mut();
        let roles = read_ones.entry(segment).or_insert_with(|| {
            let range = self.segments[segment].clone();
            Rc::new(read(&self.text, range, &self.syntax).roles)
        });
        roles.clone()
    }

    /// Lo que toca `range`, recortado a él.
    fn inside(&self, range: &Range<usize>) -> Vec<(Range<usize>, Role)> {
        let first = self.segments.partition_point(|s| s.end <= range.start);
        let last = self.segments.partition_point(|s| s.start < range.end);
        let mut found = Vec::new();
        for segment in first..last {
            let roles = self.roles(segment);
            let start = roles.partition_point(|(role, _)| role.end <= range.start);
            for (at, role) in &roles[start..] {
                if at.start >= range.end {
                    break;
                }
                found.push((at.start.max(range.start)..at.end.min(range.end), *role));
            }
        }
        found
    }
}

impl InputHighlighter for Highlighter {
    fn language(&self) -> SharedString {
        "sql".into()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
        self.text = text.to_string();
        self.segments = segments(&self.text, &self.syntax);
        self.read.get_mut().clear();
    }

    fn update_batch(
        &mut self,
        edits: &[(InputEdit, Rope)],
        folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some((edit, text)) = edits.last() {
            self.update(Some(*edit), text, folding, window, cx);
        }
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut styles = Vec::new();
        let mut at = range.start;
        for (range, role) in self.inside(range) {
            if at < range.start {
                styles.push((at..range.start, HighlightStyle::default()));
            }
            let style = style_name(role).and_then(|name| resolver.style(name));
            at = range.end;
            styles.push((range, style.unwrap_or_default()));
        }
        if at < range.end {
            styles.push((at..range.end, HighlightStyle::default()));
        }
        styles
    }

    /// Las sentencias de varias líneas se pueden plegar.
    fn fold_ranges(&self, text: &Rope) -> Vec<FoldRange> {
        let line = |at: usize| text.offset_to_point(at.min(text.len())).row;
        let folds = self.segments.iter().filter_map(|range| {
            let inside = self.text.get(range.clone())?;
            let start = inside.trim_start_matches([';', ' ', '\t', '\r', '\n']);
            let start = range.end - start.len();
            let end = start + self.text[start..range.end].trim_end().len();
            let (first, last) = (line(start), line(end));
            (first < last).then(|| FoldRange::new(first, last))
        });
        folds.collect()
    }

    fn syntax_contexts(&self, range: &Range<usize>) -> Option<Vec<(Range<usize>, SyntaxContext)>> {
        let inside = self.inside(range).into_iter().filter_map(|(range, role)| {
            let quoted = || self.text[range.clone()].starts_with(['"', '`']);
            let context = match role {
                Role::Comment => SyntaxContext::Comment,
                Role::String => SyntaxContext::String,
                _ if quoted() => SyntaxContext::String,
                _ => return None,
            };
            Some((range, context))
        });
        Some(inside.collect())
    }
}
