//! Separación de un script en sentencias.
//!
//! Solo reconoce lo necesario para no confundir un `;` dentro de un texto, de un
//! comentario o del cuerpo de una función con el final de la sentencia.

use std::ops::Range;

use dbv_core::capabilities::{Language, Syntax};

use crate::{mongo, redis, tsql};

/// Lugar de cada sentencia, sin el separador ni los espacios de alrededor. Los
/// comentarios de delante forman parte de ella; los que están solos se ignoran.
pub fn statements(text: &str, syntax: &Syntax) -> Vec<Range<usize>> {
    if syntax.language == Language::MongoDb {
        return dbv_mql::split::statements(text);
    }
    if syntax.language == Language::Redis {
        return dbv_rql::lex::statements(text);
    }
    if syntax.brackets {
        return tsql::statements(text);
    }
    let mut lexer = Lexer {
        bytes: text.as_bytes(),
        text,
        syntax,
        at: 0,
    };
    let mut found = Vec::new();
    let mut statement = Statement::default();
    let mut separator = ";".to_owned();
    loop {
        if text[lexer.at..].starts_with(&separator) {
            found.extend(statement.range(text, lexer.at));
            lexer.at += separator.len();
            statement = Statement::starting(lexer.at);
            continue;
        }
        match lexer.next() {
            None => break,
            Some(Token::Space) => {}
            Some(Token::Word(word)) => {
                if syntax.delimiter_command
                    && statement.words == 0
                    && !statement.has_code
                    && word.eq_ignore_ascii_case("delimiter")
                {
                    let line = lexer.rest_of_line();
                    if !line.is_empty() {
                        separator = line.to_owned();
                    }
                    statement = Statement::starting(lexer.at);
                    continue;
                }
                statement.word(word, syntax);
            }
            Some(Token::Symbol) => statement.has_code = true,
        }
        // Dentro de un cuerpo, el `;` normal separa sus propias sentencias.
        while statement.depth > 0 && separator == ";" && text[lexer.at..].starts_with(';') {
            lexer.at += 1;
            statement.after_end = false;
        }
    }
    found.extend(statement.range(text, text.len()));
    found
}

/// Sentencia que corresponde al cursor: la que lo contiene o, si está entre dos, la
/// anterior. Ejecutar la siguiente, que quizá no se ha visto, sería una sorpresa.
pub fn at(statements: &[Range<usize>], cursor: usize) -> Option<usize> {
    let before = statements.iter().take_while(|range| range.start <= cursor);
    let count = before.count();
    (!statements.is_empty()).then(|| count.saturating_sub(1))
}

/// Indica si una sentencia empieza por esa palabra, sin contar los comentarios.
pub fn statement_is(statement: &str, word: &str, syntax: &Syntax) -> bool {
    if syntax.language == Language::MongoDb {
        return mongo::first_word(statement) == Some(word);
    }
    if syntax.language == Language::Redis {
        return redis::first_word(statement).is_some_and(|first| first.eq_ignore_ascii_case(word));
    }
    let mut tokens =
        tokens(statement, syntax).skip_while(|(token, _)| matches!(token, Token::Space));
    matches!(tokens.next(), Some((Token::Word(first), _)) if first.eq_ignore_ascii_case(word))
}

/// Palabras de un texto, sin las de comentarios ni las entrecomilladas.
pub(crate) fn words<'a>(text: &'a str, syntax: &'a Syntax) -> impl Iterator<Item = &'a str> {
    tokens(text, syntax).filter_map(|(token, _)| match token {
        Token::Word(word) => Some(word),
        Token::Space | Token::Symbol => None,
    })
}

/// Todas las partes de un texto, en orden y sin dejarse nada.
pub(crate) fn tokens<'a>(
    text: &'a str,
    syntax: &'a Syntax,
) -> impl Iterator<Item = (Token<'a>, Range<usize>)> {
    let mut lexer = Lexer {
        text,
        bytes: text.as_bytes(),
        syntax,
        at: 0,
    };
    std::iter::from_fn(move || {
        let start = lexer.at;
        let token = lexer.next()?;
        Some((token, start..lexer.at))
    })
}

pub(crate) enum Token<'a> {
    /// Espacios o un comentario.
    Space,
    Word(&'a str),
    /// Cualquier otra cosa, incluidos los textos y los nombres entrecomillados.
    Symbol,
}

#[derive(Default)]
struct Statement {
    start: usize,
    /// Contiene algo más que comentarios.
    has_code: bool,
    words: usize,
    creates: bool,
    /// Crea una función, un procedimiento o algo con un cuerpo parecido.
    routine: bool,
    after_begin: bool,
    /// La última palabra fue `end`, que aún puede ser `end if`.
    after_end: bool,
    /// Bloques abiertos en el cuerpo de una función.
    depth: usize,
}

impl Statement {
    fn starting(start: usize) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }

    fn range(&self, text: &str, end: usize) -> Option<Range<usize>> {
        let text = &text[self.start..end];
        let start = self.start + text.len() - text.trim_start().len();
        self.has_code
            .then(|| start..self.start + text.trim_end().len())
    }

    fn word(&mut self, word: &str, syntax: &Syntax) {
        let is = |other: &str| word.eq_ignore_ascii_case(other);
        let (after_begin, after_end) = (self.after_begin, self.after_end);
        (self.after_begin, self.after_end) = (false, false);
        self.has_code = true;
        self.words += 1;
        if self.words == 1 {
            self.creates = is("create");
        }
        if self.creates && self.depth == 0 {
            self.routine |= ["function", "procedure", "trigger", "event"]
                .iter()
                .any(|kind| is(kind));
        }
        if !self.routine {
            return;
        }
        if is("begin") {
            self.after_begin = true;
            // En PostgreSQL solo abre un cuerpo seguido de `atomic`.
            if syntax.compound_bodies || self.depth > 0 {
                self.depth += 1;
            }
        } else if after_begin && is("atomic") && self.depth == 0 {
            self.depth = 1;
        } else if after_end
            && ["if", "loop", "while", "repeat"]
                .iter()
                .any(|kind| is(kind))
        {
            // `end` cerró algo que no se había contado.
            self.depth += 1;
        } else if after_end && is("case") {
            // `end case` ya se contó con `end`.
        } else if self.depth > 0 && is("case") {
            self.depth += 1;
        } else if self.depth > 0 && is("end") {
            self.depth -= 1;
            self.after_end = true;
        }
    }
}

struct Lexer<'a> {
    text: &'a str,
    bytes: &'a [u8],
    syntax: &'a Syntax,
    at: usize,
}

impl<'a> Lexer<'a> {
    fn next(&mut self) -> Option<Token<'a>> {
        let (start, syntax) = (self.at, self.syntax);
        let first = *self.bytes.get(start)?;
        let second = self.bytes.get(start + 1).copied();
        match first {
            b' ' | b'\t' | b'\r' | b'\n' => self.at += 1,
            b'-' if second == Some(b'-') && self.dashes_comment() => self.skip_line(),
            b'#' if syntax.hash_comments => self.skip_line(),
            b'/' if second == Some(b'*') => {
                // MySQL ejecuta lo que hay dentro de `/*! … */`.
                let runs = syntax.hash_comments && self.bytes.get(start + 2) == Some(&b'!');
                self.skip_block_comment();
                if runs {
                    return Some(Token::Symbol);
                }
            }
            b'\'' => {
                self.skip_quoted(b'\'', syntax.backslash_escapes);
                return Some(Token::Symbol);
            }
            b'"' => {
                self.skip_quoted(b'"', syntax.backslash_escapes);
                return Some(Token::Symbol);
            }
            b'`' if syntax.backticks => {
                self.skip_quoted(b'`', false);
                return Some(Token::Symbol);
            }
            b'[' if syntax.brackets => {
                self.skip_bracketed();
                return Some(Token::Symbol);
            }
            b'$' if syntax.dollar_quotes => {
                self.skip_dollar_quoted();
                return Some(Token::Symbol);
            }
            _ if is_word(first) || self.is_temporary(first, second) => {
                let inside = |byte: u8| {
                    is_word(byte)
                        || byte == b'$'
                        || (syntax.brackets && matches!(byte, b'#' | b'@'))
                };
                while self.bytes.get(self.at).copied().is_some_and(inside) {
                    self.at += 1;
                }
                let word = &self.text[start..self.at];
                let escapes = syntax.dollar_quotes && word.eq_ignore_ascii_case("e");
                if escapes && self.bytes.get(self.at) == Some(&b'\'') {
                    self.skip_quoted(b'\'', true);
                    return Some(Token::Symbol);
                }
                return Some(Token::Word(word));
            }
            _ => {
                self.at += 1;
                return Some(Token::Symbol);
            }
        }
        Some(Token::Space)
    }

    /// `#tabla` o `##tabla`.
    fn is_temporary(&self, first: u8, second: Option<u8>) -> bool {
        self.syntax.brackets
            && first == b'#'
            && second.is_some_and(|second| is_word(second) || second == b'#')
    }

    /// MySQL exige un espacio detrás: `1--1` es una resta.
    fn dashes_comment(&self) -> bool {
        let next = self.bytes.get(self.at + 2);
        !self.syntax.hash_comments || next.is_none_or(u8::is_ascii_whitespace)
    }

    fn skip_line(&mut self) {
        self.rest_of_line();
    }

    fn rest_of_line(&mut self) -> &'a str {
        let rest = &self.text[self.at..];
        let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
        self.at += line.len();
        line.trim()
    }

    fn skip_block_comment(&mut self) {
        self.at += 2;
        let mut depth = 1;
        while depth > 0 && self.at < self.bytes.len() {
            let rest = &self.bytes[self.at..];
            if rest.starts_with(b"*/") {
                depth -= 1;
                self.at += 2;
            } else if self.syntax.nested_comments && rest.starts_with(b"/*") {
                depth += 1;
                self.at += 2;
            } else {
                self.at += 1;
            }
        }
    }

    /// Unas comillas dobladas cierran y vuelven a abrir, así que no necesitan nada más.
    fn skip_quoted(&mut self, quote: u8, escapes: bool) {
        self.at += 1;
        while let Some(byte) = self.bytes.get(self.at) {
            self.at += 1;
            if *byte == quote {
                return;
            }
            if escapes && *byte == b'\\' {
                self.at += 1;
            }
        }
        self.at = self.bytes.len();
    }

    /// Solo se dobla el corchete del final.
    fn skip_bracketed(&mut self) {
        self.at += 1;
        while let Some(byte) = self.bytes.get(self.at) {
            self.at += 1;
            if *byte == b']' {
                if self.bytes.get(self.at) != Some(&b']') {
                    return;
                }
                self.at += 1;
            }
        }
    }

    /// `$$ … $$` o `$etiqueta$ … $etiqueta$`. Si no lo es, como en `$1`, avanza uno.
    fn skip_dollar_quoted(&mut self) {
        let rest = &self.text[self.at..];
        let tag = rest[1..].find('$').map(|end| &rest[..end + 2]);
        let tag = tag.filter(|tag| {
            let name = &tag.as_bytes()[1..tag.len() - 1];
            name.iter().all(|byte| is_word(*byte)) && !name.first().is_some_and(u8::is_ascii_digit)
        });
        self.at += match tag {
            Some(tag) => match rest[tag.len()..].find(tag) {
                Some(end) => end + 2 * tag.len(),
                None => rest.len(),
            },
            None => 1,
        };
    }
}

/// Los bytes de fuera de ASCII solo aparecen en nombres.
fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split<'a>(text: &'a str, syntax: &Syntax) -> Vec<&'a str> {
        let ranges = statements(text, syntax);
        ranges.into_iter().map(|range| &text[range]).collect()
    }

    fn postgres(text: &str) -> Vec<&str> {
        split(text, &Syntax::POSTGRES)
    }

    fn mysql(text: &str) -> Vec<&str> {
        split(text, &Syntax::MYSQL)
    }

    #[test]
    fn separators_and_spaces_are_left_out() {
        assert_eq!(
            postgres(" select 1 ;\n\n;; select 2\n"),
            ["select 1", "select 2"]
        );
        assert!(postgres(" ; \n").is_empty());
        assert!(postgres("").is_empty());
    }

    #[test]
    fn comments_go_with_the_next_statement_but_are_not_one() {
        let text = "-- uno; dos\nselect 1; /* a; /* b; */ c; */ select 2; -- fin;";
        assert_eq!(
            postgres(text),
            ["-- uno; dos\nselect 1", "/* a; /* b; */ c; */ select 2"]
        );
    }

    #[test]
    fn quoted_separators_do_not_count() {
        for text in [
            "select 'a;''b;'",
            r#"select "a;""b""#,
            r"select e'a\';b'",
            "select $$a;'b$$",
            "select $x$a;$$;$x$",
            "select 'ñ;'",
        ] {
            let script = format!("{text};select 2");
            assert_eq!(postgres(&script), [text, "select 2"]);
        }
        for text in [r"select 'a\';b'", r#"select "a\";b""#, "select `a;``b`"] {
            let script = format!("{text};select 2");
            assert_eq!(mysql(&script), [text, "select 2"]);
        }
    }

    #[test]
    fn each_engine_has_its_own_rules() {
        // En PostgreSQL la barra no escapa nada en un texto normal.
        assert_eq!(
            postgres(r"select 'a\'; select 2"),
            [r"select 'a\'", "select 2"]
        );
        assert_eq!(
            postgres("select $1; select a$1"),
            ["select $1", "select a$1"]
        );
        assert_eq!(mysql("select 1 # a; b\n; select 2").len(), 2);
        assert_eq!(mysql("select 1--1; select 2"), ["select 1--1", "select 2"]);
        assert_eq!(
            mysql("/*!40101 set names utf8 */;"),
            ["/*!40101 set names utf8 */"]
        );
    }

    #[test]
    fn what_is_not_closed_reaches_the_end() {
        for text in [
            "select 'a; b",
            "select $$a; b",
            "select \"a; b",
            r"select e'a; \",
        ] {
            assert_eq!(postgres(text), [text]);
        }
        assert!(postgres("/* a; b").is_empty());
    }

    #[test]
    fn function_bodies_are_kept_whole() {
        let atomic = "create function f() returns int begin atomic \
                      select case when true then 1 end; select 2; end";
        assert_eq!(
            postgres(&format!("{atomic}; select 3")),
            [atomic, "select 3"]
        );
        assert_eq!(postgres("begin; select 1; end; select 2").len(), 4);

        let procedure = "create procedure p(x int) begin \
                         if x then select 1; end if; \
                         while x do begin select 2; end; end while; \
                         case x when 1 then select 3; end case; \
                         end";
        assert_eq!(
            mysql(&format!("{procedure}; select 4")),
            [procedure, "select 4"]
        );
        let single = "create trigger t before insert on a for each row set new.b = 1";
        assert_eq!(mysql(&format!("{single}; select 1")), [single, "select 1"]);
        assert_eq!(mysql("begin; select 1; commit").len(), 3);
    }

    #[test]
    fn mysql_delimiters_are_understood() {
        let text = "select 0;\nDELIMITER //\ncreate procedure p() begin select 1; end//\n\
                    delimiter ;\nselect 2; select 3";
        assert_eq!(
            mysql(text),
            [
                "select 0",
                "create procedure p() begin select 1; end",
                "select 2",
                "select 3"
            ]
        );
    }

    #[test]
    fn the_cursor_chooses_its_statement_or_the_previous_one() {
        let text = "\nselect 1;\n\nselect 2;\n";
        let ranges = statements(text, &Syntax::POSTGRES);
        let at = |cursor| at(&ranges, cursor);
        assert_eq!(at(0), Some(0));
        assert_eq!(at(5), Some(0));
        assert_eq!(at(text.find(";\n\n").unwrap() + 2), Some(0));
        assert_eq!(at(text.find("select 2").unwrap()), Some(1));
        assert_eq!(at(text.len()), Some(1));
        assert_eq!(super::at(&[], 0), None);
    }

    #[test]
    fn any_text_is_split_in_order() {
        let pieces = [
            "'",
            "\"",
            "`",
            "$",
            "$a$",
            ";",
            "\\",
            "ñ",
            "--",
            "/*",
            "*/",
            "#",
            "\n",
            " ",
            "begin",
            "end",
            "create",
            "function",
            "delimiter",
            "e",
            "case",
            "if",
            "//",
            "[",
            "]",
            "go",
            "declare",
        ];
        let mut seed = 7_u32;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..12 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                text.push_str(pieces[(seed >> 16) as usize % pieces.len()]);
            }
            for syntax in [
                Syntax::POSTGRES,
                Syntax::MYSQL,
                Syntax::SQLSERVER,
                Syntax::default(),
            ] {
                let parts: String = tokens(&text, &syntax).map(|(_, at)| &text[at]).collect();
                assert_eq!(parts, text);
                let mut end = 0;
                for range in statements(&text, &syntax) {
                    assert!(end <= range.start && range.start < range.end, "{text:?}");
                    assert_eq!(text[range.clone()].trim(), &text[range.clone()]);
                    end = range.end;
                }
            }
        }
    }
}
