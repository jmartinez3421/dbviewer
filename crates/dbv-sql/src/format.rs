//! Formato de las sentencias.
//!
//! Solo cambia espacios y saltos de línea. Como la biblioteca no conoce todo lo que
//! acepta cada motor, se comprueba que el resultado dice lo mismo; si no, la sentencia
//! se queda como estaba.

use dbv_core::capabilities::{Language, Syntax};
use sqlformat::{Dialect, FormatOptions, QueryParams};

use crate::split::{Token, statements, tokens, words};
use crate::{mongo, redis};

/// Funciones de MySQL que dejan de serlo con un espacio antes del paréntesis.
const NO_SPACE: &[&str] = &[
    "adddate",
    "bit_and",
    "bit_or",
    "bit_xor",
    "cast",
    "count",
    "curdate",
    "curtime",
    "date_add",
    "date_sub",
    "extract",
    "group_concat",
    "json_arrayagg",
    "json_objectagg",
    "max",
    "mid",
    "min",
    "now",
    "position",
    "session_user",
    "std",
    "stddev",
    "stddev_pop",
    "stddev_samp",
    "subdate",
    "substr",
    "substring",
    "sum",
    "sysdate",
    "system_user",
    "trim",
    "var_pop",
    "var_samp",
    "variance",
];

/// Caracteres que forman operadores. Juntos o separados no significan lo mismo.
const OPERATORS: &str = "+-*/<>=~!@#%^&|`?:";

fn is_operator(part: &str) -> bool {
    part.len() == 1 && OPERATORS.contains(part)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    /// Sentencias que no se tocaron porque su significado podía cambiar.
    pub skipped: usize,
}

/// Da formato a cada sentencia. Lo que hay entre ellas se conserva.
pub fn format(text: &str, syntax: &Syntax) -> Formatted {
    if syntax.language == Language::MongoDb {
        return mongo::format(text);
    }
    if syntax.language == Language::Redis {
        return redis::format(text);
    }
    let mut out = String::with_capacity(text.len() * 2);
    let (mut copied, mut skipped) = (0, 0);
    for range in statements(text, syntax) {
        out.push_str(&text[copied..range.start]);
        let original = &text[range.clone()];
        match statement(original, syntax) {
            Some(formatted) => out.push_str(&formatted),
            None => {
                out.push_str(original);
                skipped += 1;
            }
        }
        copied = range.end;
    }
    out.push_str(&text[copied..]);
    Formatted { text: out, skipped }
}

fn statement(text: &str, syntax: &Syntax) -> Option<String> {
    let mut words = words(text, syntax);
    let creates = words.next()?.eq_ignore_ascii_case("create");
    if (creates || syntax.brackets) && words.any(|word| word.eq_ignore_ascii_case("begin")) {
        // El cuerpo de un procedimiento no es una consulta.
        return None;
    }
    let (masked, hidden) = mask(text, syntax);
    let options = FormatOptions {
        dialect: match (syntax.dollar_quotes, syntax.brackets) {
            (true, _) => Dialect::PostgreSql,
            (_, true) => Dialect::SQLServer,
            _ => Dialect::Generic,
        },
        ..FormatOptions::default()
    };
    let once = |text: &str| sqlformat::format(text, &QueryParams::None, &options);
    // El resultado depende algo de los espacios que hubiera. Con la segunda vuelta,
    // volver a dar formato ya no cambia nada.
    let mut formatted = once(&once(&masked));
    for (name, original) in hidden.iter().rev() {
        formatted = formatted.replace(name, original);
    }
    (meaning(text, syntax) == meaning(&formatted, syntax)).then_some(formatted)
}

/// Cambia por nombres lo que la biblioteca no entiende: los textos entre dólares y los
/// operadores de PostgreSQL con `#`, que toma por comentarios.
fn mask<'a>(text: &'a str, syntax: &'a Syntax) -> (String, Vec<(String, &'a str)>) {
    let mut masked = String::new();
    let mut hidden = Vec::new();
    let mut hide = |masked: &mut String, part| {
        let name = format!("dbviewer_{}_", hidden.len());
        masked.push_str(&name);
        hidden.push((name, part));
    };
    let mut copied = 0;
    for (_, range) in tokens(text, syntax) {
        if range.start < copied {
            continue;
        }
        let (part, rest) = (&text[range.clone()], &text[range.start..]);
        copied = range.end;
        let operator = &rest[..rest.find(|c| !OPERATORS.contains(c)).unwrap_or(rest.len())];
        if syntax.dollar_quotes && part.starts_with('$') && part.len() > 1 {
            hide(&mut masked, part);
        } else if syntax.dollar_quotes && is_operator(part) && operator.contains('#') {
            masked.push(' ');
            hide(&mut masked, operator);
            masked.push(' ');
            copied = range.start + operator.len();
        } else if syntax.brackets && part.len() > 1 && part.starts_with(['#', '0']) {
            // `#temporal` y `0x0F`
            hide(&mut masked, part);
        } else if syntax.brackets && rest.starts_with("@@") {
            // `@@rowcount`
            let name = rest[2..].find(|c: char| c != '_' && !c.is_alphanumeric());
            let end = name.map_or(rest.len(), |end| end + 2);
            hide(&mut masked, &rest[..end]);
            copied = range.start + end;
        } else {
            masked.push_str(part);
        }
    }
    (masked, hidden)
}

/// Lo que cuenta de una sentencia: todo menos los espacios que se pueden cambiar.
fn meaning(text: &str, syntax: &Syntax) -> Vec<String> {
    // `a.b`, `$1` y, en MySQL y SQL Server, `@variable`.
    let variables = syntax.hash_comments || syntax.brackets;
    let prefix = |c: char| matches!(c, '.' | '$') || (variables && c == '@');
    let quoted = |part: &str| part.starts_with(['\'', '"']);
    let mut found: Vec<String> = Vec::new();
    let mut joined = false;
    let mut previous_operator = false;
    let mut previous_word = false;
    for (token, range) in tokens(text, syntax) {
        let part = &text[range];
        if part.trim().is_empty() {
            joined = false;
            continue;
        }
        let last = found.last().map_or("", String::as_str);
        let together = (previous_operator && is_operator(part))
            || last.ends_with(prefix)
            || part == "."
            // `N'…'` o `x'…'`.
            || (previous_word && quoted(part))
            || (part == "("
                && syntax.hash_comments
                && NO_SPACE.iter().any(|name| name.eq_ignore_ascii_case(last)));
        match found.last_mut() {
            Some(last) if joined && together => last.push_str(part),
            _ => found.push(part.trim_end().to_owned()),
        }
        joined = true;
        previous_operator = is_operator(part);
        previous_word = matches!(token, Token::Word(_));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str, syntax: &Syntax) -> String {
        let formatted = format(text, syntax);
        assert_eq!(formatted.skipped, 0, "{text}");
        // Repetirlo no cambia nada.
        assert_eq!(format(&formatted.text, syntax).text, formatted.text);
        formatted.text
    }

    #[test]
    fn a_query_is_laid_out_in_lines() {
        let text = "select id,Nombre from clientes where id>1 and b is null;\n\nselect 1";
        let expected = "select\n  id,\n  Nombre\nfrom\n  clientes\nwhere\n  id > 1\n  and b is null;\
                        \n\nselect\n  1";
        assert_eq!(lines(text, &Syntax::POSTGRES), expected);
        // `#` no empieza un comentario en PostgreSQL.
        let expected = "select\n  a #>> '{x}',\n  b # 1\nfrom\n  t";
        assert_eq!(
            lines("select a#>>'{x}',b#1 from t", &Syntax::POSTGRES),
            expected
        );
    }

    #[test]
    fn what_each_engine_writes_is_kept() {
        for text in [
            "select a::text,b->>'k',c#>>'{x}',d@>'{}',e[1:2],E'a\\'b',U&'x',1.5e-3,$1 from \"Mi T\"",
            "select $$x;y  z$$, $a$ -- no $$ es $a$ from t -- fin\n where a=-1 /* c */",
            "create function f() returns int language sql as $$ select   1; $$",
            "insert into t(a,b) values(1,'x')on conflict(a)do update set b=excluded.b returning *",
        ] {
            lines(text, &Syntax::POSTGRES);
        }
        for text in [
            "select `a b`,count(*),@v:=1,x'0F',N'a','it\\'s',\"t\" from t # com\n where a<=>null",
            "select j->'$.a',j->>'$.b' from `t`.`u` limit 3,4",
        ] {
            lines(text, &Syntax::MYSQL);
        }
        for text in [
            "select top 5 [a b],@v,@@rowcount,N'ñ',0x0F,x.[c]]d] from #t x with(nolock) where a<>1",
            "declare @a int=1 select @a+1 as b",
            "select * from t cross apply f(t.a) for json path,root('x')",
        ] {
            lines(text, &Syntax::SQLSERVER);
        }
    }

    #[test]
    fn a_body_with_statements_is_left_alone() {
        let text = "create procedure p() begin select   1; end";
        let expected = Formatted {
            text: text.into(),
            skipped: 1,
        };
        assert_eq!(format(text, &Syntax::MYSQL), expected);
    }

    #[test]
    fn a_change_of_meaning_is_noticed() {
        let same = |a: &str, b: &str, syntax| meaning(a, syntax) == meaning(b, syntax);
        let postgres = &Syntax::POSTGRES;
        assert!(same("a=1 -- x\nand b", "a = 1 -- x\n  and b", postgres));
        for (a, b) in [
            ("a->>'x'", "a - >> 'x'"),
            ("a.b", "a . b"),
            ("'a  b'", "'a b'"),
            ("1 -- x\n, 2", "1 -- x, 2"),
            ("x'0F'", "x '0F'"),
            ("a < > b", "a <> b"),
        ] {
            assert!(!same(a, b, postgres), "{a} {b}");
        }
        assert!(!same("count(*)", "count (*)", &Syntax::MYSQL));
        assert!(same("values(1)", "values (1)", &Syntax::MYSQL));
    }
}
