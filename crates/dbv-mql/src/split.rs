//! Separación de un script en órdenes.

use std::ops::Range;

use crate::lex::tokens;

/// Lugar de cada orden, sin el separador ni los espacios de alrededor. Además de un `;`, las
/// separa un salto de línea si lo que sigue empieza otra. Los comentarios de delante forman
/// parte de ella; los que están solos se ignoran.
pub fn statements(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut depth = 0usize;
    // Principio de la orden, contando los comentarios, y final de lo último que dice algo.
    let (mut start, mut end): (Option<usize>, Option<usize>) = (None, None);
    let mut new_line = false;
    // Un comentario en medio puede ser de la siguiente.
    let mut comment: Option<usize> = None;
    let mut last = "";
    for token in tokens(text) {
        if !token.is_code() {
            let is_comment = !token.text.trim().is_empty();
            if is_comment && start.is_none() {
                start = Some(token.range.start);
            } else if is_comment && new_line && comment.is_none() {
                comment = Some(token.range.start);
            }
            new_line |= token.text.contains('\n') || token.text.starts_with("//");
            continue;
        }
        if depth == 0 && token.text == ";" {
            if let (Some(start), Some(end)) = (start, end) {
                found.push(start..end);
            }
            (start, end, comment, new_line) = (None, None, None, false);
            last = ";";
            continue;
        }
        let begins = matches!(token.text, "db" | "use" | "show" | "explain");
        let complete = end.is_some() && !matches!(last, "." | "explain");
        // Con un paréntesis sin cerrar, `db` al principio de la línea empieza otra: así un
        // error no se lleva por delante lo que viene detrás.
        let margin = text[..token.range.start].ends_with('\n') && token.text == "db";
        if new_line && begins && complete && (depth == 0 || margin) {
            if let (Some(start), Some(end)) = (start, end) {
                found.push(start..end);
            }
            start = comment;
            depth = 0;
        }
        match token.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.saturating_sub(1),
            _ => {}
        }
        start = start.or(Some(token.range.start));
        end = Some(token.range.end);
        (comment, new_line) = (None, false);
        last = token.text;
    }
    if let (Some(start), Some(end)) = (start, end) {
        found.push(start..end);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<&str> {
        statements(text).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn a_line_break_is_enough() {
        let text = "use tienda\ndb.a.find({\n  x: 1\n})\n  .sort({ x: 1 })\n\nshow collections; db.b.drop()";
        let expected = [
            "use tienda",
            "db.a.find({\n  x: 1\n})\n  .sort({ x: 1 })",
            "show collections",
            "db.b.drop()",
        ];
        assert_eq!(split(text), expected);
    }

    #[test]
    fn separators_inside_a_value_do_not_count() {
        let text = "db.a.insertOne({ t: 'x; y', u: `a\ndb.b`, r: /;/ })";
        assert_eq!(split(text), [text]);
        assert_eq!(split("db.\ndb.find()"), ["db.\ndb.find()"]);
    }

    #[test]
    fn a_comment_belongs_to_what_follows() {
        let text = "// uno\ndb.a.find()\n// dos\ndb.b.find() // fin\n// nada";
        assert_eq!(split(text), ["// uno\ndb.a.find()", "// dos\ndb.b.find()"]);
        assert!(split(" ;; // solo\n").is_empty());
    }

    #[test]
    fn something_left_open_does_not_swallow_the_rest() {
        assert_eq!(
            split("db.a.find({\ndb.b.find()"),
            ["db.a.find({", "db.b.find()"]
        );
    }
}
