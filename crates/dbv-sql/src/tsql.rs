//! Lo propio de SQL Server, donde el punto y coma es opcional: un trozo puede llevar
//! varias sentencias, y lo que hace cada una hay que buscarlo dentro.

use std::ops::Range;

use dbv_core::capabilities::Syntax;

use crate::{
    effect::Danger,
    split::{Token, tokens, words},
};

const SYNTAX: &Syntax = &Syntax::SQLSERVER;

/// Lo que se puede ejecutar por separado: las sentencias entre puntos y comas y los lotes
/// entre líneas con `go`.
///
/// Las variables duran lo que su lote, así que desde un `declare` no se separa nada.
pub(crate) fn statements(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut current = Chunk::default();
    let mut all = tokens(text, SYNTAX).peekable();
    while let Some((token, range)) = all.next() {
        let word = match token {
            Token::Space => continue,
            Token::Symbol if &text[range.clone()] == ";" => {
                let splits = current.depth == 0 && !current.whole;
                if splits && !continues(&text[range.end..]) {
                    // `merge` lo exige al final, aunque no haya nada detrás.
                    let end = if current.merges {
                        range.end
                    } else {
                        range.start
                    };
                    found.extend(current.range(text, end));
                    current = Chunk::starting(range.end);
                }
                continue;
            }
            Token::Symbol => {
                current.code(None);
                continue;
            }
            Token::Word(word) => word,
        };
        if word.eq_ignore_ascii_case("go")
            && let Some((line, repeats)) = separator(text, range.clone())
        {
            found.extend(current.range(text, line.start));
            if repeats {
                found.push(line.start..line.start + text[line.clone()].trim_end().len());
            }
            current = Chunk::starting(line.end);
            while all.next_if(|(_, next)| next.start < line.end).is_some() {}
            continue;
        }
        let word = word.to_ascii_lowercase();
        current.code(Some(&word));
    }
    found.extend(current.range(text, text.len()));
    found
}

#[derive(Default)]
struct Chunk {
    start: usize,
    /// Contiene algo más que comentarios.
    has_code: bool,
    words: usize,
    previous: String,
    /// Crea o cambia algo que no es una tabla.
    creates: bool,
    /// Ya no se separa hasta el final del lote.
    whole: bool,
    merges: bool,
    /// Bloques `begin` y `case` abiertos.
    depth: usize,
}

impl Chunk {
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

    fn code(&mut self, word: Option<&str>) {
        self.has_code = true;
        // `begin tran` no abre un bloque, y solo se sabe con la palabra siguiente.
        let opens = std::mem::take(&mut self.previous) == "begin";
        let Some(word) = word else {
            self.depth += usize::from(opens);
            return;
        };
        self.words += 1;
        self.depth += usize::from(opens && !TRANSACTION.contains(&word));
        match word {
            "create" | "alter" if self.words == 1 => self.creates = true,
            _ if self.creates && self.words <= 4 && PROGRAMS.contains(&word) => self.whole = true,
            "declare" => self.whole = true,
            "merge" => self.merges = true,
            "case" => self.depth += 1,
            "end" => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        self.previous = word.to_owned();
    }
}

/// Detrás de `begin`, no abren un bloque.
const TRANSACTION: &[&str] = &[
    "tran",
    "transaction",
    "distributed",
    "dialog",
    "conversation",
];

/// Lo que tiene código dentro.
const PROGRAMS: &[&str] = &["proc", "procedure", "function", "trigger"];

/// `if a select 1; else select 2` es una sola sentencia.
fn continues(rest: &str) -> bool {
    let mut next = tokens(rest, SYNTAX).skip_while(|(token, _)| matches!(token, Token::Space));
    matches!(next.next(), Some((Token::Word(word), _)) if word.eq_ignore_ascii_case("else"))
}

/// La línea de un `go`, si no hay nada más en ella, y si pide repetir el lote.
fn separator(text: &str, word: Range<usize>) -> Option<(Range<usize>, bool)> {
    let start = text[..word.start].rfind('\n').map_or(0, |at| at + 1);
    let end = text[word.end..]
        .find('\n')
        .map_or(text.len(), |at| word.end + at);
    let rest = text[word.end..end].trim();
    let alone = text[start..word.start].trim().is_empty()
        && (rest.is_empty() || rest.bytes().all(|byte| byte.is_ascii_digit()));
    alone.then_some((start..end, !rest.is_empty()))
}

/// Dónde acaba el último separador de un trozo que no tiene ninguna sentencia.
pub(crate) fn after_separators(text: &str) -> usize {
    let mut end = 0;
    for (token, range) in tokens(text, SYNTAX) {
        match token {
            Token::Symbol if &text[range.clone()] == ";" => end = range.end,
            Token::Word(word) if word.eq_ignore_ascii_case("go") => end = range.end,
            _ => {}
        }
    }
    end
}

/// Con estas palabras empieza otra sentencia, aunque no haya un punto y coma delante.
#[rustfmt::skip]
const STARTS: &[&str] = &[
    "alter", "begin", "commit", "create", "declare", "delete", "drop", "else", "end", "exec",
    "execute", "go", "if", "insert", "merge", "print", "return", "rollback", "select", "truncate",
    "update", "while",
];

/// Detrás de ellas, `update` o `delete` no cambian nada: son un permiso, un suceso…
#[rustfmt::skip]
const MENTIONS: &[&str] = &[
    "after", "deny", "for", "grant", "instead", "of", "on", "revoke", "then",
];

/// Una palabra o un símbolo, sin los espacios.
struct Piece<'a> {
    text: &'a str,
    word: bool,
}

fn pieces(text: &str) -> Vec<Piece<'_>> {
    let code = tokens(text, SYNTAX).filter(|(token, _)| !matches!(token, Token::Space));
    code.map(|(token, range)| Piece {
        text: &text[range],
        word: matches!(token, Token::Word(_)),
    })
    .collect()
}

/// `text` está en minúsculas.
pub(crate) fn danger(text: &str) -> Option<Danger> {
    let all = pieces(text);
    let is = |at: usize, words: &[&str]| {
        all.get(at)
            .is_some_and(|piece| piece.word && words.contains(&piece.text))
    };
    let symbol = |at: usize, symbol| all.get(at).is_some_and(|piece| piece.text == symbol);
    // Crear un procedimiento no ejecuta lo que hay dentro, y el plan tampoco.
    let defines = is(0, &["create", "alter"]) && (1..4).any(|at| is(at, PROGRAMS));
    if defines || is(0, &["explain", "grant", "deny", "revoke"]) {
        return None;
    }
    let mut open: Vec<(usize, Danger)> = Vec::new();
    let (mut depth, mut cases) = (0, 0);
    for (at, piece) in all.iter().enumerate() {
        let ends = match piece.text {
            "(" => {
                depth += 1;
                false
            }
            ")" => {
                depth -= usize::from(depth > 0);
                open.iter().any(|(level, _)| *level > depth)
            }
            ";" => true,
            _ => false,
        };
        let mentioned = at > 0 && (is(at - 1, MENTIONS) || symbol(at - 1, ","));
        // `else` y `end` también son de un `case`.
        let inside = cases > 0 && matches!(piece.text, "else" | "end");
        match piece.text {
            "case" if piece.word => cases += 1,
            "end" if piece.word && cases > 0 => cases -= 1,
            _ => {}
        }
        let starts = !inside && piece.word && STARTS.contains(&piece.text) && !mentioned;
        if (ends || starts)
            && let Some((_, danger)) = open.iter().find(|(level, _)| *level >= depth)
        {
            return Some(*danger);
        }
        if !piece.word {
            continue;
        }
        match piece.text {
            "where" => open.retain(|(level, _)| *level != depth),
            "update" if !starts || is(at + 1, &["statistics"]) || symbol(at + 1, "(") => {}
            "update" if !is_temporary(&all[at + 1..]) => open.push((depth, Danger::UpdatesAll)),
            "delete" if starts && !is_temporary(&all[at + 1..]) => {
                open.push((depth, Danger::DeletesAll));
            }
            "drop" if !is_temporary(&all[at + 1..]) => return Some(Danger::Drops),
            "truncate" if !is_temporary(&all[at + 1..]) => return Some(Danger::Truncates),
            _ => {}
        }
    }
    open.first().map(|(_, danger)| *danger)
}

/// Lo que se nombra es una tabla temporal o una variable, que desaparecen solas.
fn is_temporary(rest: &[Piece<'_>]) -> bool {
    let name = rest.iter().find(|piece| {
        let filler = ["table", "if", "exists", "from", "top"].contains(&piece.text);
        let number = piece.text.starts_with(|c: char| c.is_ascii_digit());
        !filler && !number && !matches!(piece.text, "(" | ")")
    });
    name.is_some_and(|piece| piece.text.starts_with(['#', '@']) || piece.text.starts_with("[#"))
}

/// Se puede ejecutar dentro de una transacción ajena y revertirlo con ella.
pub(crate) fn is_revertible(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let all: Vec<_> = words(&text, SYNTAX).collect();
    let defines = matches!(all.first(), Some(&("create" | "alter")))
        && all.iter().take(4).any(|word| PROGRAMS.contains(word));
    let apart = |pair: &[&str]| {
        matches!(
            pair,
            ["begin", "tran" | "transaction" | "distributed"]
                | ["save", "tran" | "transaction"]
                | ["create" | "alter" | "drop", "database"]
                | ["backup" | "restore", "database" | "log"]
        )
    };
    defines
        || !(all.windows(2).any(apart)
            || all
                .iter()
                .any(|word| matches!(*word, "commit" | "rollback" | "reconfigure")))
}

pub(crate) fn restructures(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let mut previous = "";
    let mut selects = false;
    words(&text, SYNTAX).any(|word| {
        let changes = match word {
            "create" | "alter" | "drop" | "sp_rename" => true,
            // `select … into nueva from …`
            "into" => selects && !matches!(previous, "insert" | "merge"),
            _ => false,
        };
        match word {
            "select" => selects = true,
            "insert" | "merge" | "update" | "delete" => selects = false,
            _ => {}
        }
        previous = word;
        changes
    })
}

/// `password = '…'`, `secret = '…'` y los procedimientos antiguos que las reciben.
pub(crate) fn defines_secret(text: &str) -> bool {
    #[rustfmt::skip]
    const RECEIVE: &[&str] = &[
        "sp_addlinkedsrvlogin", "sp_addlogin", "sp_addremotelogin", "sp_password",
        "sp_setapprole", "encryptbypassphrase", "decryptbypassphrase", "opendatasource",
        "openrowset",
    ];
    #[rustfmt::skip]
    const SET: &[&str] = &[
        "add", "alter", "backup", "create", "exec", "execute", "open", "restore",
    ];
    let text = text.to_ascii_lowercase();
    let mut sets = false;
    for word in words(&text, SYNTAX) {
        if RECEIVE.contains(&word) {
            return true;
        }
        sets |= SET.contains(&word);
    }
    sets && ["password", "secret", "pwd"].iter().any(|name| {
        text.match_indices(name).any(|(at, name)| {
            let rest = text[at + name.len()..].trim_start();
            rest.starts_with('=')
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<&str> {
        statements(text)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn batches_and_statements_are_separated() {
        assert_eq!(
            split("select [a;]]b]; select 'x;'\nGO\nselect 2\n go \n;\n"),
            ["select [a;]]b]", "select 'x;'", "select 2"]
        );
        // Una columna puede llamarse así.
        assert_eq!(split("select go from t"), ["select go from t"]);
        assert_eq!(
            split("select 1\ngo 5\nselect 2"),
            ["select 1", "go 5", "select 2"]
        );
        assert_eq!(
            split("merge t using u on 1 = 1 when matched then delete; select 1"),
            [
                "merge t using u on 1 = 1 when matched then delete;",
                "select 1"
            ]
        );
    }

    #[test]
    fn what_goes_together_is_not_separated() {
        for text in [
            "declare @a int = 1; select @a; print 'b'",
            "create or alter procedure p as select 1; select 2",
            "create trigger t on u after insert as select 1; delete u",
            "if 1 = 1 begin select 1; select case when 1 = 1 then 2 end; end",
            "begin try select 1; end try begin catch throw; end catch",
            "if 1 = 1 select 1; else select 2",
        ] {
            assert_eq!(split(&format!("{text}\ngo\nselect 9")), [text, "select 9"]);
        }
        assert_eq!(
            split("begin tran; update t set a = 1; commit"),
            ["begin tran", "update t set a = 1", "commit"]
        );
        assert_eq!(
            split("create table function_log (a int); select 1").len(),
            2
        );
    }

    #[test]
    fn dangers_are_found_in_any_statement() {
        for (text, expected) in [
            ("select 1 delete from t", Danger::DeletesAll),
            ("delete t select 1 from u where a = 1", Danger::DeletesAll),
            ("update t set a = 1 if 1 = 1 print 'a'", Danger::UpdatesAll),
            (
                "update t set a = (select 1 where 1 = 1)",
                Danger::UpdatesAll,
            ),
            ("declare @a int; drop table if exists t", Danger::Drops),
            ("alter table t drop column a", Danger::Drops),
            ("truncate table t", Danger::Truncates),
        ] {
            assert_eq!(danger(text), Some(expected), "{text}");
        }
        for text in [
            "update t set a = 1 where b = 2 select 1",
            "update t set a = case when b = 1 then 2 else 3 end where b = 2",
            "delete t from t join u on t.a = u.a where u.b = 1",
            "update statistics t",
            "drop table #t; truncate table [#t]; delete from #t; delete @t; update #t set a = 1",
            "merge t using u on t.a = u.a when matched then update set b = 1 \
             when not matched by source then delete;",
            "create trigger x on t after insert, update, delete as if update(a) delete from u",
            "create table u (a int references t on delete cascade on update cascade)",
            "grant update, delete on t to ana",
            "explain delete from t",
            "select [delete] from t",
        ] {
            assert_eq!(danger(text), None, "{text}");
        }
    }

    #[test]
    fn what_changes_the_transaction_or_the_tables_is_recognized() {
        for text in [
            "select 1 begin tran",
            "commit",
            "save transaction a",
            "create database d",
            "backup log d to disk = 'x'",
        ] {
            assert!(!is_revertible(text), "{text}");
        }
        for text in [
            "begin select 1 end",
            "create table t (a int)",
            "create procedure p as begin tran; commit",
        ] {
            assert!(is_revertible(text), "{text}");
        }
        for text in [
            "select 1 drop table t",
            "select a into b from c",
            "exec sp_rename 'a', 'b'",
        ] {
            assert!(restructures(text), "{text}");
        }
        for text in ["insert into a select b from c", "select a from b"] {
            assert!(!restructures(text), "{text}");
        }
    }

    #[test]
    fn passwords_are_recognized() {
        for text in [
            "create login ana with password = 'x'",
            "ALTER LOGIN ana WITH PASSWORD='x' OLD_PASSWORD = 'y'",
            "create database scoped credential c with identity = 'a', secret = 'b'",
            "open symmetric key k decryption by password = 'x'",
            "exec sp_addlogin 'ana', 'x'",
        ] {
            assert!(defines_secret(text), "{text}");
        }
        for text in [
            "create table t (password varchar(20))",
            "select password from t where password = 'x'",
            "create user ana for login ana",
        ] {
            assert!(!defines_secret(text), "{text}");
        }
    }
}
