//! Reparte una orden en líneas. Solo cambia espacios, saltos de línea y comas sobrantes.

use crate::lex::{Kind, Token, tokens};

/// Ancho que se intenta no pasar.
const WIDTH: usize = 80;

const INDENT: usize = 2;

enum Part<'a> {
    Token(Token<'a>),
    /// Lo que hay entre dos signos, separado por comas.
    Group {
        open: &'a str,
        items: Vec<Vec<Part<'a>>>,
        close: &'a str,
    },
}

/// `None` si no se entiende o si tiene comentarios, que podrían acabar donde no deben.
pub fn format(text: &str) -> Option<String> {
    let statement = crate::parse::parse(text).ok()?;
    let all = tokens(text);
    if all.iter().any(|token| token.kind == Kind::Comment) {
        return None;
    }
    if !matches!(statement.order, crate::parse::Order::Calls { .. }) {
        // Los nombres sin comillas pueden llevar cualquier cosa.
        return Some(text.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    let mut code = all.into_iter().filter(Token::is_code);
    let (items, _) = group(&mut code);
    let mut out = String::new();
    for part in &items {
        write(part, 0, WIDTH, &mut out);
    }
    Some(out)
}

/// Como [`format`], con un valor suelto.
pub fn value(text: &str) -> Option<String> {
    crate::parse::value(text).ok()?;
    let all = tokens(text);
    if all.iter().any(|token| token.kind == Kind::Comment) {
        return None;
    }
    let (items, _) = group(&mut all.into_iter().filter(Token::is_code));
    let mut out = String::new();
    write(items.first()?, 0, WIDTH, &mut out);
    Some(out)
}

/// Lee hasta el cierre. En el primer nivel, hasta el final.
fn group<'a>(code: &mut impl Iterator<Item = Token<'a>>) -> (Vec<Vec<Part<'a>>>, &'a str) {
    let mut items = vec![Vec::new()];
    let mut close = "";
    while let Some(token) = code.next() {
        let item = items.last_mut().expect("siempre hay uno");
        match token.text {
            "(" | "[" | "{" if token.kind == Kind::Symbol => {
                let (items, close) = group(code);
                item.push(Part::Group {
                    open: token.text,
                    items,
                    close,
                });
            }
            ")" | "]" | "}" if token.kind == Kind::Symbol => {
                close = token.text;
                break;
            }
            "," if token.kind == Kind::Symbol => items.push(Vec::new()),
            _ => item.push(Part::Token(token)),
        }
    }
    // La coma del final no hace falta.
    if items.last().is_some_and(Vec::is_empty) {
        items.pop();
    }
    (items, close)
}

/// Escribe seguidas las partes de un valor o de la propia orden. Lo que no cabe en `width`
/// se reparte en varias líneas.
fn write(parts: &[Part<'_>], indent: usize, width: usize, out: &mut String) {
    let mut last_word = false;
    for part in parts {
        match part {
            Part::Token(token) => {
                let word = matches!(token.kind, Kind::Word | Kind::Number | Kind::Text);
                if word && last_word {
                    out.push(' ');
                }
                last_word = word;
                out.push_str(token.text);
                if token.is(":") {
                    out.push(' ');
                }
            }
            Part::Group { open, items, close } => {
                last_word = false;
                write_group(open, items, close, indent, width, out);
            }
        }
    }
}

fn write_group(
    open: &str,
    items: &[Vec<Part<'_>>],
    close: &str,
    indent: usize,
    width: usize,
    out: &mut String,
) {
    let fits = width == usize::MAX || items.is_empty() || {
        let mut flat = String::new();
        write_group(open, items, close, indent, usize::MAX, &mut flat);
        let line = out.rfind('\n').map_or(0, |at| at + 1);
        out[line..].chars().count() + flat.chars().count() <= width
    };
    let inner = indent + INDENT;
    let line = |indent: usize, out: &mut String| {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', indent));
    };
    // Los argumentos de una función siguen en su línea y se reparten por dentro.
    let spread = !fits && open != "(";
    let space = if open == "{" && !items.is_empty() {
        " "
    } else {
        ""
    };
    out.push_str(open);
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        match (spread, index) {
            (true, _) => line(inner, out),
            (false, 0) => out.push_str(space),
            (false, _) => out.push(' '),
        }
        let indent = if spread { inner } else { indent };
        write(item, indent, if fits { usize::MAX } else { width }, out);
    }
    match spread {
        true => line(indent, out),
        false => out.push_str(space),
    }
    out.push_str(close);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_orders_stay_in_one_line() {
        for (text, expected) in [
            (
                "db . a.find( {x:1,\n'y':[1,2,],} ) .sort({x:-1}) ",
                "db.a.find({ x: 1, 'y': [1, 2] }).sort({ x: -1 })",
            ),
            ("db.a.find({})", "db.a.find({})"),
            (
                "db.a.find({d:new  Date( )})",
                "db.a.find({ d: new Date() })",
            ),
            ("use   mi-base", "use mi-base"),
            ("explain   db.a.find()", "explain db.a.find()"),
        ] {
            assert_eq!(format(text).as_deref(), Some(expected));
        }
    }

    #[test]
    fn long_orders_are_spread() {
        let text = "db.ventas.aggregate([{$match:{estado:'pagado',total:{$gt:100}}},{$group:{_id:\
                    '$cliente',total:{$sum:'$total'}}}]).maxTimeMS(5000)";
        let expected = "\
db.ventas.aggregate([
  { $match: { estado: 'pagado', total: { $gt: 100 } } },
  { $group: { _id: '$cliente', total: { $sum: '$total' } } }
]).maxTimeMS(5000)";
        assert_eq!(format(text).as_deref(), Some(expected));
        assert_eq!(format(expected).as_deref(), Some(expected));
    }

    #[test]
    fn what_is_not_understood_is_left_alone() {
        assert_eq!(format("db.a.find({ x: })"), None);
        assert_eq!(format("db.a.find() // todo"), None);
    }
}
