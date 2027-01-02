//! Qué es cada palabra de una sentencia: una tabla, una columna, un alias…
//!
//! No analiza la gramática: recorre las palabras recordando en qué cláusula y entre qué
//! paréntesis está. Así sirve también para lo que aún está a medio escribir.

use std::{collections::HashSet, ops::Range};

use dbv_core::capabilities::{Language, Syntax};

use crate::{
    mongo,
    parts::{Part, parts},
    redis,
    split::{statements, words},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Keyword,
    Function,
    Type,
    Schema,
    Table,
    Column,
    /// Nombre que da la propia sentencia a una tabla o a una columna.
    Alias,
    String,
    Number,
    /// `$1`, `:nombre`, `@variable` o un argumento con nombre.
    Parameter,
    Comment,
    Operator,
    Punctuation,
    /// Un nombre de otra clase, o algo que no se reconoce.
    Plain,
}

/// Un nombre como está escrito.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    /// Sin las comillas.
    pub text: String,
    pub quoted: bool,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableUse {
    /// Con su esquema, si se escribió.
    pub path: Vec<Name>,
    pub alias: Option<Name>,
}

/// Lo que dice una sentencia.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Statement {
    /// Qué es cada parte, en orden y sin los espacios.
    pub roles: Vec<(Range<usize>, Role)>,
    /// Lee o cambia filas, en vez de otra cosa.
    pub data: bool,
    pub tables: Vec<TableUse>,
    /// Con lo que tengan delante.
    pub columns: Vec<Vec<Name>>,
    /// Nombres que da la propia sentencia: alias y consultas de un `with`.
    pub defined: HashSet<String>,
    /// Alguna de sus fuentes no es una tabla, así que no se sabe qué columnas tiene.
    pub opaque: bool,
}

/// Trozos de un texto que se pueden analizar por separado, sin dejarse nada: cada
/// sentencia con lo que tiene delante.
pub fn segments(text: &str, syntax: &Syntax) -> Vec<Range<usize>> {
    let mut start = 0;
    let mut found: Vec<_> = statements(text, syntax)
        .into_iter()
        .map(|range| std::mem::replace(&mut start, range.end)..range.end)
        .collect();
    if start < text.len() {
        found.push(start..text.len());
    }
    found
}

/// Analiza una sentencia, que puede tener delante el separador de la anterior.
pub fn read(text: &str, range: Range<usize>, syntax: &Syntax) -> Statement {
    if syntax.language == Language::MongoDb {
        return mongo::read(text, range);
    }
    if syntax.language == Language::Redis {
        return redis::read(text, range);
    }
    let mut reader = Reader {
        text,
        syntax,
        parts: Vec::new(),
        found: Statement::default(),
        levels: vec![Level::default()],
        verb: String::new(),
        data: false,
        explaining: false,
        distinct: false,
        after_hint: false,
        sub: SqlServer::default(),
    };
    let mut comments = Vec::new();
    for part in parts(text, range, syntax) {
        if part.is_comment() {
            comments.push((part.range, Role::Comment));
        } else if !part.is_space() {
            reader.parts.push(part);
        }
    }
    reader.read();
    let mut found = reader.found;
    found.roles.extend(comments);
    found.roles.sort_by_key(|(range, _)| range.start);
    found
}

/// Siempre son palabras clave, salvo entre comillas.
#[rustfmt::skip]
const RESERVED: &[&str] = &[
    "all", "and", "any", "as", "asc", "between", "by", "case", "cross", "default", "delete",
    "desc", "distinct", "distinctrow", "div", "else", "end", "except", "exists", "explain",
    "false", "for", "from", "full", "group", "having", "ilike", "in", "inner", "insert",
    "intersect", "into", "is", "isnull", "join", "lateral", "left", "like", "limit",
    "natural", "not", "notnull", "null", "offset", "on", "only", "or", "order", "outer",
    "regexp", "returning", "right", "rlike", "select", "set", "similar", "some",
    "straight_join", "table", "tablesample", "then", "true", "union", "update", "using",
    "values", "when", "where", "window", "with", "xor",
];

/// Lo son solo en las sentencias que no leen ni cambian filas.
#[rustfmt::skip]
const STRUCTURE: &[&str] = &[
    "action", "add", "after", "alter", "always", "analyze", "authorization",
    "auto_increment", "before", "begin", "cascade", "change", "charset", "check",
    "checkpoint", "cluster", "collate", "column", "columns", "comment", "commit",
    "concurrently", "constraint", "copy", "create", "database", "databases", "deallocate",
    "declare", "deferrable", "deferred", "definer", "describe", "disable", "do", "drop",
    "each", "enable", "engine", "enum", "exclude", "execute", "extension", "foreign",
    "fulltext", "function", "generated", "grant", "grants", "identity", "if", "immediate",
    "immutable", "include", "index", "indexes", "inherits", "initially", "instead",
    "invoker", "isolation", "key", "kill", "language", "level", "lock", "loop",
    "materialized", "modify", "no", "of", "optimize", "option", "owner", "partition",
    "policy", "prepare", "primary", "privileges", "procedure", "public", "raise", "range",
    "read", "references", "refresh", "reindex", "release", "rename", "repeatable",
    "replace", "reset", "restrict", "return", "returns", "revoke", "role", "rollback",
    "row", "rows", "savepoint", "schema", "schemas", "security", "sequence", "session",
    "show", "stable", "start", "statement", "stored", "strict", "tables", "temp",
    "temporary", "to", "transaction", "trigger", "truncate", "type", "unique", "unlogged",
    "use", "user", "usage", "vacuum", "view", "virtual", "volatile", "while", "without",
    "work", "write", "elsif", "elseif", "plpgsql", "sql", "call", "attach", "detach",
    "listen", "notify", "validate",
];

#[rustfmt::skip]
const TYPES: &[&str] = &[
    "bigint", "bigserial", "binary", "bit", "blob", "bool", "boolean", "box", "bytea",
    "char", "character", "cidr", "citext", "date", "datetime", "decimal", "double", "float",
    "float4", "float8", "geography", "geometry", "hstore", "inet", "int", "int2", "int4",
    "int8", "integer", "interval", "json", "jsonb", "longblob", "longtext", "mediumint",
    "mediumtext", "money", "name", "nchar", "numeric", "nvarchar", "oid", "point", "real",
    "record", "regclass", "serial", "setof", "signed", "smallint", "smallserial", "text",
    "time", "timestamp", "timestamptz", "timetz", "tinyint", "tinytext", "tsquery",
    "tsvector", "unsigned", "uuid", "varbinary", "varchar", "vector", "void", "xml", "year",
];

/// Funciones que se escriben sin paréntesis.
#[rustfmt::skip]
const BARE: &[&str] = &[
    "current_catalog", "current_date", "current_role", "current_schema", "current_time",
    "current_timestamp", "current_user", "localtime", "localtimestamp", "session_user",
    "system_user", "user", "utc_date", "utc_time", "utc_timestamp",
];

#[rustfmt::skip]
pub(crate) const UNITS: &[&str] = &[
    "century", "day", "day_hour", "day_minute", "day_second", "decade", "dow", "doy",
    "epoch", "hour", "hour_minute", "hour_second", "isodow", "isoyear", "microsecond",
    "microseconds", "millennium", "milliseconds", "minute", "minute_second", "month",
    "quarter", "second", "timezone", "week", "year", "year_month",
];

/// En estas, `from` no va delante de una tabla.
#[rustfmt::skip]
const FROM_INSIDE: &[&str] = &[
    "extract", "overlay", "position", "substr", "substring", "trim",
];

#[rustfmt::skip]
const VERBS: &[&str] = &[
    "delete", "insert", "merge", "replace", "select", "table", "update", "values", "with",
];

/// De las anteriores, las que en SQL Server son nombres corrientes.
#[rustfmt::skip]
const FREE: &[&str] = &[
    "distinctrow", "div", "false", "ilike", "isnull", "lateral", "limit", "natural", "notnull",
    "only", "regexp", "returning", "rlike", "similar", "straight_join", "true", "window", "xor",
];

/// Las de SQL Server que no leen ni cambian filas.
#[rustfmt::skip]
const SQLSERVER: &[&str] = &[
    "backup", "break", "catch", "close", "clustered", "columnstore", "continue", "cursor", "dbcc",
    "delay", "deny", "disk", "dynamic", "exec", "fast_forward", "fetch", "fillfactor", "go",
    "goto", "identity_insert", "local", "log", "login", "next", "nocheck", "nocount",
    "nonclustered", "nowait", "off", "open", "output", "password", "period", "persisted",
    "print", "proc", "raiserror", "readonly", "recompile", "restore", "rowguidcol", "save",
    "schemabinding", "scroll", "sparse", "static", "statistics", "synonym", "system_time",
    "system_versioning", "throw", "top", "tran", "try", "waitfor", "xact_abort",
];

/// Con ellas empieza otra sentencia aunque no haya un punto y coma delante.
#[rustfmt::skip]
const STARTS: &[&str] = &[
    "alter", "backup", "begin", "break", "close", "commit", "continue", "create", "dbcc",
    "deallocate", "declare", "delete", "deny", "drop", "else", "end", "exec", "execute", "fetch",
    "go", "goto", "grant", "if", "insert", "kill", "merge", "open", "print", "raiserror",
    "restore", "return", "revoke", "rollback", "save", "select", "set", "throw", "truncate",
    "update", "use", "waitfor", "while",
];

/// Estas no acaban hasta el punto y coma: dentro llevan palabras de las de arriba.
const LONG: &[&str] = &[
    "alter", "backup", "create", "deny", "drop", "grant", "restore", "revoke",
];

/// Detrás de `for` en una consulta.
#[rustfmt::skip]
const FORMAT: &[&str] = &[
    "absent", "auto", "base64", "binary", "browse", "elements", "explicit",
    "include_null_values", "json", "path", "raw", "root", "type", "without_array_wrapper", "xml",
    "xmlschema", "xsinil",
];

/// Reciben una unidad de tiempo lo primero.
#[rustfmt::skip]
const DATES: &[&str] = &[
    "date_bucket", "dateadd", "datediff", "datediff_big", "datename", "datepart", "datetrunc",
];

/// Lo que hay entre unos paréntesis, o fuera de todos.
#[derive(Default)]
struct Level {
    /// Función o palabra de delante, en minúsculas.
    opener: String,
    inside: Inside,
    /// Está en la lista de un `from`: una coma da paso a otra tabla.
    from: bool,
    /// Lo siguiente es una tabla.
    expects: bool,
    /// Acaba de nombrarse una fuente: puede seguir su alias.
    after: bool,
    /// Lo siguiente es el nombre de una consulta del `with`.
    naming: bool,
    with: bool,
    /// Ocupa el sitio de una tabla.
    source: bool,
    /// Empieza la definición de una columna.
    defines: bool,
    /// Detrás de `for json` o `for xml` solo hay palabras clave.
    formats: bool,
    /// Está en la lista de un `select`.
    selects: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Inside {
    #[default]
    Anything,
    /// Nombres que no son de columnas.
    Names,
    Keywords,
    /// Nuevos nombres para las columnas de una fuente.
    Aliases,
    /// Las columnas de un `create table`.
    Definitions,
}

/// Lo que solo hace falta en SQL Server.
#[derive(Default)]
struct SqlServer {
    /// Crea algo con código, y aún no se ha llegado a él.
    header: bool,
    /// Alguna de sus sentencias no lee ni cambia filas.
    changes: bool,
    /// Alguna sí.
    reads: bool,
    /// Los `case` abiertos.
    cases: usize,
    /// Lo siguiente entre paréntesis son palabras clave.
    hints: bool,
    /// Lo siguiente entre paréntesis es de `pivot`.
    pivots: bool,
}

struct Reader<'a> {
    text: &'a str,
    syntax: &'a Syntax,
    /// Sin espacios ni comentarios.
    parts: Vec<Part<'a>>,
    found: Statement,
    levels: Vec<Level>,
    /// Con qué empieza, en minúsculas.
    verb: String,
    /// Va leyendo una consulta, sola o dentro de otra sentencia.
    data: bool,
    explaining: bool,
    /// Los últimos paréntesis eran los de `distinct on (…)`.
    distinct: bool,
    /// Lo siguiente entre paréntesis son índices o particiones.
    after_hint: bool,
    sub: SqlServer,
}

impl Reader<'_> {
    fn read(&mut self) {
        let mut at = 0;
        while at < self.parts.len() {
            if self.syntax.brackets {
                self.start(at);
            }
            let next = self.step(at);
            debug_assert!(next > at);
            at = next;
        }
        if self.syntax.brackets {
            self.finish();
        }
        // Una columna puede llamarse igual que una tabla, pero es más raro.
        let names: HashSet<String> = self.sources().map(str::to_lowercase).collect();
        let found = &mut self.found;
        found.columns.retain(|path| {
            let [name] = path.as_slice() else {
                return true;
            };
            let source = names.contains(&name.text.to_lowercase());
            if source {
                let same = |(range, _): &(Range<usize>, Role)| range.start < name.range.start;
                let place = found.roles.partition_point(same);
                found.roles[place].1 = Role::Alias;
            }
            !source
        });
    }

    /// En SQL Server, lo que hay en `at` puede empezar otra sentencia.
    fn start(&mut self, at: usize) {
        if self.is(at, "case") {
            self.sub.cases += 1;
        }
        let in_case = self.sub.cases > 0;
        if self.is(at, "end") {
            self.sub.cases = self.sub.cases.saturating_sub(1);
        }
        if at == 0 || in_case || self.levels.len() > 1 || self.symbol(at - 1, ".") {
            return;
        }
        if self.sub.header {
            let code = self.is(at, "as") && !self.is_any(at - 1, &["execute", "exec"]);
            if !code && !self.is_any(at, &["begin", "return"]) {
                return;
            }
            self.sub.header = false;
            if code {
                // Lo que siga ya es código.
                self.verb = "begin".into();
                return;
            }
        } else if LONG.contains(&self.verb.as_str()) {
            return;
        }
        if self.begins(at) {
            self.verb.clear();
            self.data = false;
            self.distinct = false;
            self.levels = vec![Level::default()];
        }
    }

    /// Una palabra con la que empieza otra sentencia, y que aquí no es parte de la misma.
    fn begins(&self, at: usize) -> bool {
        let part = &self.parts[at];
        if !part.is_any(STARTS) {
            return false;
        }
        let before = |words: &[&str]| self.is_any(at - 1, words);
        let next = |words: &[&str]| self.is_any(at + 1, words);
        let word = part.text.to_ascii_lowercase();
        let called = self.symbol(at + 1, "(");
        !match word.as_str() {
            "set" => {
                let option = next(&[
                    "nocount",
                    "identity_insert",
                    "xact_abort",
                    "transaction",
                    "language",
                    "dateformat",
                    "datefirst",
                    "rowcount",
                    "statistics",
                    "showplan_all",
                ]);
                matches!(self.verb.as_str(), "update" | "merge" | "with") && !option
            }
            // Dentro de un `merge`, `update(columna)`, `for update`…
            "insert" | "update" | "delete" => {
                before(&["then", "for", "after", "on", "of"]) || (called && word == "update")
            }
            "select" => before(&["union", "all", "except", "intersect"]),
            "fetch" => before(&["rows", "row"]),
            "open" | "close" | "save" | "go" | "throw" => called || self.symbol(at + 1, ","),
            _ => false,
        }
    }

    /// Las tablas temporales, las variables y las filas de un cambio no están en la base
    /// de datos, y en `delete c from clientes c` el primer nombre es un alias.
    fn finish(&mut self) {
        let found = &mut self.found;
        found.data = self.sub.reads && !self.sub.changes;
        let aliases: HashSet<String> = found
            .tables
            .iter()
            .filter(|table| table.path.len() > 1 || table.alias.is_some())
            .filter_map(|table| Some(table.alias.as_ref()?.text.to_lowercase()))
            .collect();
        found.tables.retain(|table| {
            let [name] = table.path.as_slice() else {
                return true;
            };
            let lower = name.text.to_lowercase();
            let alias = table.alias.is_none() && aliases.contains(&lower);
            let passing =
                lower.starts_with(['#', '@']) || ["inserted", "deleted"].contains(&lower.as_str());
            if passing {
                found.opaque = true;
                found.defined.insert(lower);
                let alias = table.alias.as_ref().map(|name| name.text.to_lowercase());
                found.defined.extend(alias);
            }
            !alias && !passing
        });
        let rows = ["inserted", "deleted", "$action"].map(str::to_owned);
        found.defined.extend(rows);
    }

    /// La palabra es clave en cualquier sitio.
    fn is_reserved(&self, word: &str) -> bool {
        RESERVED.contains(&word) && !(self.syntax.brackets && FREE.contains(&word))
    }

    /// Una función que se escribe sin paréntesis.
    fn is_bare(&self, word: &str) -> bool {
        const OWN: &[&str] = &[
            "current_timestamp",
            "current_user",
            "session_user",
            "system_user",
            "user",
        ];
        match self.syntax.brackets {
            true => OWN.contains(&word),
            false => BARE.contains(&word),
        }
    }

    /// `top 5`, `top @n`: lo que sigue no es un alias.
    fn is_top(&self, at: usize) -> bool {
        self.syntax.brackets
            && (at > 0 && self.is(at - 1, "top")
                || at > 1 && self.symbol(at - 1, "@") && self.is(at - 2, "top"))
    }

    /// Cómo se llaman las tablas en el resto de la sentencia.
    fn sources(&self) -> impl Iterator<Item = &str> {
        self.found.tables.iter().filter_map(|table| {
            let last = table.path.last().map(|name| name.text.as_str());
            table.alias.as_ref().map(|name| &*name.text).or(last)
        })
    }

    fn level(&mut self) -> &mut Level {
        self.levels.last_mut().expect("siempre queda el de fuera")
    }

    fn opener(&self) -> &str {
        self.levels.last().map_or("", |level| &level.opener)
    }

    /// Nada entre medias.
    fn touches(&self, at: usize) -> bool {
        let next = self.parts.get(at + 1);
        next.is_some_and(|next| next.range.start == self.parts[at].range.end)
    }

    fn is(&self, at: usize, word: &str) -> bool {
        self.parts.get(at).is_some_and(|part| part.is(word))
    }

    fn is_any(&self, at: usize, words: &[&str]) -> bool {
        self.parts.get(at).is_some_and(|part| part.is_any(words))
    }

    fn symbol(&self, at: usize, symbol: &str) -> bool {
        self.parts.get(at).is_some_and(|part| part.text == symbol)
    }

    fn is_name(&self, at: usize) -> bool {
        let digit = |part: &Part<'_>| part.text.starts_with(|c: char| c.is_ascii_digit());
        let part = self.parts.get(at);
        part.is_some_and(|part| (part.word && !digit(part)) || part.is_quoted(self.syntax))
    }

    fn is_text(&self, at: usize) -> bool {
        self.parts.get(at).is_some_and(|part| {
            let text = part.text;
            !part.word
                && (text.starts_with('\'')
                    || (self.syntax.backticks && text.starts_with('"'))
                    || (text.len() > 1 && text.starts_with(['$', 'e', 'E'])))
        })
    }

    fn mark(&mut self, at: usize, role: Role) -> usize {
        self.found.roles.push((self.parts[at].range.clone(), role));
        at + 1
    }

    fn before(&self) -> Option<Role> {
        self.found.roles.last().map(|(_, role)| *role)
    }

    fn name(&self, at: usize) -> Name {
        let part = &self.parts[at];
        Name {
            text: part.name(self.syntax).unwrap_or_default(),
            quoted: !part.word,
            range: part.range.clone(),
        }
    }

    fn define(&mut self, at: usize) {
        let name = self.name(at).text;
        self.found.defined.insert(name.to_lowercase());
    }

    /// Marca lo que hay en `at` y devuelve lo que sigue.
    fn step(&mut self, at: usize) -> usize {
        if self.is_name(at) {
            return self.step_name(at);
        }
        if self.parts[at].word {
            return self.mark(at, Role::Number);
        }
        if self.is_text(at) {
            let dollars = self.syntax.dollar_quotes && self.parts[at].text.starts_with('$');
            self.level().after = false;
            if dollars && !self.data {
                return self.body(at);
            }
            return self.mark(at, Role::String);
        }
        if self.syntax.brackets && self.symbol(at, "@") && self.touches(at) && self.level().expects
        {
            // Una variable con filas.
            let next = at + 1;
            let into = self.is(at - 1, "into");
            let range = self.parts[at].range.start..self.parts[next].range.end;
            let text = format!("@{}", self.parts[next].text);
            let name = Name {
                text,
                quoted: false,
                range,
            };
            let level = self.level();
            (level.expects, level.after) = (false, !into);
            if self.data {
                let path = vec![name];
                self.found.tables.push(TableUse { path, alias: None });
            }
            self.mark(at, Role::Parameter);
            return self.mark(next, Role::Parameter);
        }
        // `$1`, `:nombre`, `@variable`, `@@opción`.
        let part = &self.parts[at];
        let cast = part.text == ":" && at > 0 && self.symbol(at - 1, ":");
        if matches!(part.text, "$" | ":" | "@") && !cast && self.touches(at) {
            let next = at + 1;
            if self.symbol(at, "@") && self.symbol(next, "@") {
                return self.mark(at, Role::Parameter);
            }
            let named = self.parts[next].word
                && (!self.symbol(at, "@") || self.syntax.backticks || self.syntax.brackets);
            if named {
                self.mark(at, Role::Parameter);
                let mut end = self.mark(next, Role::Parameter);
                while self.symbol(at, "@") && self.symbol(end, ".") && self.is_name(end + 1) {
                    self.mark(end, Role::Parameter);
                    end = self.mark(end + 1, Role::Parameter);
                }
                self.level().after = false;
                return end;
            }
        }
        match part.text {
            "?" if self.syntax.backticks => self.mark(at, Role::Parameter),
            "." if self.touches(at) && self.parts[at + 1].word && !self.is_name(at + 1) => {
                self.mark(at, Role::Number)
            }
            "(" => self.open(at),
            ")" => self.close(at),
            "," => {
                let level = self.level();
                level.expects = level.from;
                level.naming = level.with;
                level.defines = true;
                level.after = false;
                self.mark(at, Role::Punctuation)
            }
            "." | ";" | "[" | "]" => self.mark(at, Role::Punctuation),
            _ => {
                self.level().after = false;
                self.mark(at, Role::Operator)
            }
        }
    }

    /// El cuerpo de una función escrito entre dólares también es código.
    fn body(&mut self, at: usize) -> usize {
        let range = self.parts[at].range.clone();
        let text = &self.text[range.clone()];
        let tag = text[1..].find('$').map_or(1, |end| end + 2);
        let inside = range.start + tag..range.end.saturating_sub(tag);
        let closed = text.len() >= 2 * tag && text.ends_with(&text[..tag]);
        if !closed || !matches!(self.verb.as_str(), "create" | "do") {
            return self.mark(at, Role::String);
        }
        self.found
            .roles
            .push((range.start..inside.start, Role::String));
        let code = &self.text[..inside.end];
        for segment in segments(&code[inside.start..], self.syntax) {
            let segment = inside.start + segment.start..inside.start + segment.end;
            self.found
                .roles
                .extend(read(code, segment, self.syntax).roles);
        }
        self.found.roles.push((inside.end..range.end, Role::String));
        at + 1
    }

    fn open(&mut self, at: usize) -> usize {
        let opener = match at.checked_sub(1).map(|before| &self.parts[before]) {
            Some(part) if part.word => part.text.to_ascii_lowercase(),
            _ => String::new(),
        };
        let query = self.is_any(at + 1, &["select", "with", "values", "table"]);
        let before = self.before();
        let function = before == Some(Role::Function);
        let renames = before == Some(Role::Alias) && self.verb != "insert";
        let hint = std::mem::take(&mut self.after_hint);
        let explaining = self.explaining;
        let creates = self.verb == "create";
        let hints = std::mem::take(&mut self.sub.hints);
        let pivots = std::mem::take(&mut self.sub.pivots);
        let top = self.syntax.brackets && opener == "top";
        // `update top (5) tabla`
        let expects = top && self.level().expects;
        // `declare @t table (…)`
        let table = self.syntax.brackets && opener == "table" && !self.data;
        let level = self.level();
        let source = (level.expects && !top && !table) || pivots;
        let inside = match opener.as_str() {
            _ if matches!(level.inside, Inside::Names | Inside::Keywords) => level.inside,
            _ if hint || pivots => Inside::Names,
            _ if hints => Inside::Keywords,
            _ if explaining => Inside::Keywords,
            "xmlelement" | "xmlforest" | "xmlattributes" | "json_table" | "xmltable"
            | "operator" => Inside::Names,
            _ if level.after || renames || (level.with && before == Some(Role::Table)) => {
                Inside::Aliases
            }
            _ if table => Inside::Definitions,
            _ if creates && before == Some(Role::Table) && level.defines => Inside::Definitions,
            _ => Inside::Anything,
        };
        level.expects = expects;
        level.after = false;
        self.levels.push(Level {
            opener,
            inside,
            source,
            from: source && !query && !function,
            expects: source && !query && !function,
            defines: true,
            ..Level::default()
        });
        self.mark(at, Role::Punctuation)
    }

    fn close(&mut self, at: usize) -> usize {
        if self.levels.len() > 1 {
            let closed = self.levels.pop().expect("hay más de uno");
            self.distinct =
                closed.opener == "on" || (self.syntax.brackets && closed.opener == "top");
            // Unos paréntesis alrededor de varias tablas no son una fuente nueva.
            if closed.source && !closed.from {
                self.found.opaque = true;
            }
            self.level().after = closed.source;
        }
        self.mark(at, Role::Punctuation)
    }

    fn step_name(&mut self, at: usize) -> usize {
        // La letra de delante de un texto: `b'101'`, `_utf8'a'`.
        if self.touches(at) && self.is_text(at + 1) && self.parts[at].word {
            let word = self.parts[at].text;
            if word.len() == 1 || word.starts_with('_') {
                return self.mark(at, Role::String);
            }
        }
        // `U&'\0061'`
        if self.is(at, "u") && self.symbol(at + 1, "&") && self.touches(at) && self.touches(at + 1)
        {
            self.mark(at, Role::String);
            self.mark(at + 1, Role::String);
            return self.mark(at + 2, Role::String);
        }
        // Un nombre detrás de `)` y un punto es un campo de lo anterior.
        if at > 0 && self.symbol(at - 1, ".") {
            return self.mark(at, Role::Column);
        }
        if self.syntax.brackets
            && let Some(next) = self.step_sqlserver(at)
        {
            return next;
        }
        // Nombres de otras cosas.
        let other = ["over", "window", "collate", "constraint"];
        let charset = matches!(self.opener(), "convert" | "char");
        let kept = self.symbol(at + 1, "(") || self.is_any(at, &["on", "if"]);
        if at > 0
            && ((self.is_any(at - 1, &other) && !kept) || (self.is(at - 1, "using") && charset))
        {
            return self.mark(at, Role::Plain);
        }
        let inside = self.levels.last().map_or(Inside::Anything, |l| l.inside);
        match inside {
            Inside::Names => return self.mark(at, Role::Plain),
            Inside::Keywords => return self.mark(at, Role::Keyword),
            Inside::Aliases => {
                // `as t(a int, b text)`
                let named = self.before() == Some(Role::Alias);
                if named {
                    return self.mark(at, Role::Type);
                }
                self.define(at);
                return self.mark(at, Role::Alias);
            }
            Inside::Definitions | Inside::Anything => {}
        }
        let end = self.path(at);
        if end == at
            && self.parts[at].word
            && let Some(role) = self.keyword(at)
        {
            let names = self.is(at, "as");
            self.level().after &= names;
            return self.mark(at, role);
        }
        self.identifier(at, end)
    }

    /// Lo que solo tiene sentido en SQL Server.
    fn step_sqlserver(&mut self, at: usize) -> Option<usize> {
        let word = self.parts[at].text.to_ascii_lowercase();
        let before = |words: &[&str]| at > 0 && self.is_any(at - 1, words);
        let begins = at > 0 && self.symbol(at - 1, "(");
        // `geography::Point(…)`
        if self.symbol(at + 1, ":") && self.symbol(at + 2, ":") {
            return Some(self.mark(at, Role::Type));
        }
        if self.casts(at) && self.symbol(at + 1, "(") {
            return Some(self.mark(at, Role::Function));
        }
        // `next value for secuencia`
        if self.is(at, "next") && self.is(at + 1, "value") {
            let next = self.mark(at, Role::Keyword);
            return Some(self.mark(next, Role::Keyword));
        }
        if before(&["for"]) && at > 2 && self.is(at - 2, "value") && self.is(at - 3, "next") {
            let end = self.path(at);
            return Some(self.mark_path(at, end, Role::Schema, Role::Plain));
        }
        if begins && DATES.contains(&self.opener()) {
            return Some(self.mark(at, Role::Keyword));
        }
        let converts = begins && ["convert", "try_convert"].contains(&self.opener());
        if converts
            || (before(&["as"]) && ["parse", "try_parse"].contains(&self.opener()))
            || (self.verb == "declare" && at > 1 && self.symbol(at - 2, "@") && word != "table")
                && word != "cursor"
        {
            let end = self.path(at);
            return Some(self.mark_path(at, end, Role::Schema, Role::Type));
        }
        if !self.data && before(&["exec", "execute"]) && word != "as" {
            let end = self.path(at);
            return Some(self.mark_path(at, end, Role::Schema, Role::Function));
        }
        let level = self.levels.last().expect("siempre queda el de fuera");
        if level.formats && FORMAT.contains(&word.as_str()) {
            return Some(self.mark(at, Role::Keyword));
        }
        // `select total = sum(precio)`
        let listed = before(&["select", "distinct"]) || at > 0 && self.symbol(at - 1, ",");
        if level.selects && listed && self.symbol(at + 1, "=") {
            self.define(at);
            return Some(self.mark(at, Role::Alias));
        }
        None
    }

    /// Posición del último nombre de una serie separada por puntos.
    fn path(&self, at: usize) -> usize {
        let mut end = at;
        while self.symbol(end + 1, ".") && self.is_name(end + 2) {
            end += 2;
        }
        end
    }

    fn identifier(&mut self, at: usize, end: usize) -> usize {
        let called = self.symbol(end + 1, "(");
        let star = self.symbol(end + 1, ".") && self.symbol(end + 2, "*");
        let dotted = self.symbol(end + 1, ".");
        let single = at == end;
        let level = self.level();
        if std::mem::take(&mut level.naming) {
            self.define(at);
            self.found.opaque = true;
            return self.mark(at, Role::Table);
        }
        if level.expects {
            (level.expects, level.defines) = (false, true);
            let into = at > 0 && self.is(at - 1, "into");
            let creates = self.syntax.brackets && into && self.verb == "select";
            let bare = self.syntax.brackets && self.verb == "insert";
            let inserts = into || bare || !self.data;
            self.level().after = self.data && !bare && (!into || self.verb == "merge");
            let (last, rest) = match called && !inserts {
                true => (Role::Function, Role::Schema),
                false => (Role::Table, Role::Schema),
            };
            if last == Role::Function {
                // Su nombre sirve también de alias.
                self.define(end);
                self.found.opaque = true;
                self.level().after = false;
                self.level().expects = true;
            } else if creates {
                // `select … into nueva`
                self.define(end);
            } else if !dotted {
                let path = (at..=end).step_by(2).map(|at| self.name(at)).collect();
                self.found.tables.push(TableUse { path, alias: None });
            }
            return self.mark_path(at, end, rest, last);
        }
        let named = at > 0 && self.is(at - 1, "as");
        if single && std::mem::take(&mut self.level().after) {
            self.define(at);
            let alias = self.name(at);
            self.level().after = called;
            // El alias de una consulta no es el de la tabla anterior.
            let skip = if named { 2 } else { 1 };
            let table = at > 0 && !self.symbol(at.saturating_sub(skip), ")");
            if let Some(last) = self.found.tables.last_mut().filter(|_| table) {
                last.alias = Some(alias);
            }
            return self.mark(at, Role::Alias);
        }
        if named && ["cast", "try_cast"].contains(&self.opener()) || self.casts(at) {
            return self.mark_path(at, end, Role::Schema, Role::Type);
        }
        let defining = self.levels.last().map(|l| (l.inside, l.defines));
        if let Some((Inside::Definitions, defines)) = defining {
            if std::mem::take(&mut self.level().defines) {
                return self.mark(at, Role::Column);
            }
            let typed = self.before() == Some(Role::Column) && !defines;
            if typed {
                return self.mark_path(at, end, Role::Schema, Role::Type);
            }
        }
        if named && single && self.data {
            self.define(at);
            return self.mark(at, Role::Alias);
        }
        if called {
            return self.mark_path(at, end, Role::Schema, Role::Function);
        }
        if !self.data {
            let role = match self.levels.len() {
                1 if at == 0 || !self.is(at - 1, "column") => Role::Plain,
                _ => Role::Column,
            };
            return self.mark_path(at, end, Role::Schema, role);
        }
        if single && !star && self.operand(at) {
            self.define(at);
            return self.mark(at, Role::Alias);
        }
        if star || dotted {
            let mut path: Vec<_> = (at..=end).step_by(2).map(|at| self.name(at)).collect();
            if !star {
                // Aún no se ha escrito lo que va detrás del punto.
                return self.mark_path(at, end, Role::Schema, Role::Alias);
            }
            path.push(Name {
                text: "*".into(),
                quoted: false,
                range: self.parts[end + 2].range.clone(),
            });
            self.found.columns.push(path);
            return self.mark_path(at, end, Role::Schema, Role::Alias);
        }
        let path = (at..=end).step_by(2).map(|at| self.name(at)).collect();
        self.found.columns.push(path);
        for place in (at..end).step_by(2) {
            let role = if place + 2 == end {
                Role::Alias
            } else {
                Role::Schema
            };
            self.mark(place, role);
            self.mark(place + 1, Role::Punctuation);
        }
        self.mark(end, Role::Column)
    }

    fn mark_path(&mut self, at: usize, end: usize, rest: Role, last: Role) -> usize {
        for place in (at..end).step_by(2) {
            self.mark(place, rest);
            self.mark(place + 1, Role::Punctuation);
        }
        self.mark(end, last)
    }

    /// Detrás de `::`.
    fn casts(&self, at: usize) -> bool {
        at > 1 && self.symbol(at - 1, ":") && self.symbol(at - 2, ":")
    }

    /// Lo anterior ya es un valor: esto solo puede ser su alias.
    fn operand(&self, at: usize) -> bool {
        let Some(before) = at.checked_sub(1) else {
            return false;
        };
        if self.is_top(before) {
            return false;
        }
        (self.symbol(before, ")") && !self.distinct)
            || self.symbol(before, "]")
            || self.is(before, "end")
            || self.is(before, "null")
            || (!self.syntax.brackets && self.is_any(before, &["true", "false"]))
            || matches!(
                self.before(),
                Some(
                    Role::Column
                        | Role::Number
                        | Role::String
                        | Role::Type
                        | Role::Parameter
                        | Role::Function
                )
            )
    }

    /// Lo que es una palabra sola y sin comillas, si no es un nombre. También anota lo que
    /// da a entender de las siguientes.
    fn keyword(&mut self, at: usize) -> Option<Role> {
        let word = self.parts[at].text.to_ascii_lowercase();
        let word = word.as_str();
        let first = self.verb.is_empty();
        if self.explaining {
            if !VERBS.contains(&word) {
                return Some(Role::Keyword);
            }
            self.explaining = false;
            self.verb.clear();
            return self.keyword(at);
        }
        if first && self.syntax.brackets && word == "update" && self.is(at + 1, "statistics") {
            return Some(Role::Keyword);
        }
        if first {
            self.verb = word.to_owned();
            self.explaining = word == "explain"
                || (matches!(word, "describe" | "desc") && self.is_any(at + 1, VERBS));
            self.data = VERBS.contains(&word);
            self.level().expects = matches!(
                word,
                "table" | "truncate" | "update" | "describe" | "desc" | "statistics"
            );
            self.level().from = word == "update";
            (self.level().with, self.level().naming) = (word == "with", word == "with");
            self.found.data = self.data;
            self.sub.reads |= self.data;
            self.sub.changes |= LONG.contains(&word)
                || matches!(word, "exec" | "execute" | "truncate" | "use" | "go");
            self.sub.header = self.syntax.brackets && matches!(word, "create" | "alter") && {
                let rest = &self.text[self.parts[at].range.end..];
                let mut next = words(rest, self.syntax).take(3);
                next.any(|word| {
                    let has = |other: &&str| word.eq_ignore_ascii_case(other);
                    ["proc", "procedure", "function", "trigger"].iter().any(has)
                })
            };
            if self.data && self.syntax.brackets {
                self.follow_sqlserver(at, word);
            }
            if self.explaining || self.data {
                return Some(Role::Keyword);
            }
        }
        let next = |words: &[&str]| self.is_any(at + 1, words);
        let before = |words: &[&str]| at > 0 && self.is_any(at - 1, words);
        let called = self.symbol(at + 1, "(");
        let opener = self.opener().to_owned();
        let opener = opener.as_str();

        // Tipos de varias palabras y unidades de tiempo.
        if self.before() == Some(Role::Type)
            && (matches!(word, "precision" | "varying" | "time" | "zone")
                || (matches!(word, "with" | "without") && next(&["time"])))
        {
            return Some(Role::Type);
        }
        if UNITS.contains(&word) && self.is_unit(at, opener) {
            return Some(Role::Keyword);
        }
        if self.casts(at) || (before(&["as"]) && matches!(opener, "cast" | "try_cast")) {
            return None;
        }
        if opener == "convert"
            && !self.syntax.brackets
            && TYPES.contains(&word)
            && self.symbol(at - 1, ",")
        {
            return Some(Role::Type);
        }
        // `f(nombre => valor)`
        let arrow = |first, second| self.symbol(at + 1, first) && self.symbol(at + 2, second);
        if (arrow("=", ">") || arrow(":", "=")) && !opener.is_empty() {
            return Some(Role::Parameter);
        }

        if self.data && !self.takes_keyword(at, word, opener, called) {
            return None;
        }
        if !self.data {
            return self.structure(at, word, called);
        }
        if self.is_bare(word) && !called {
            return Some(Role::Function);
        }
        if TYPES.contains(&word) && !before(&["at"]) {
            return Some(Role::Type);
        }
        self.follow(at, word, opener);
        Some(Role::Keyword)
    }

    fn is_unit(&self, at: usize, opener: &str) -> bool {
        let first = at > 0 && self.symbol(at - 1, "(");
        if first && matches!(opener, "extract" | "timestampdiff" | "timestampadd") {
            return true;
        }
        // `interval 1 day`, `interval '1' day`
        (2..8)
            .map_while(|back| at.checked_sub(back))
            .any(|at| self.is(at, "interval"))
    }

    /// Una palabra es clave en una consulta: siempre, o por lo que tiene alrededor.
    fn takes_keyword(&self, at: usize, word: &str, opener: &str, called: bool) -> bool {
        let next = |words: &[&str]| self.is_any(at + 1, words);
        let before = |words: &[&str]| at > 0 && self.is_any(at - 1, words);
        let after = self.levels.last().is_some_and(|level| level.after);
        if self.syntax.brackets {
            let verb = self.verb.as_str();
            let changes = matches!(verb, "insert" | "update" | "delete" | "merge" | "with");
            match word {
                "top" => {
                    return before(&[
                        "select", "distinct", "all", "insert", "update", "delete", "merge",
                    ]);
                }
                "percent" => {
                    return at > 0
                        && (self.is_top(at - 1) || (self.distinct && self.symbol(at - 1, ")")));
                }
                "ties" => return before(&["with"]),
                "apply" => return before(&["cross", "outer"]),
                "option" | "pivot" | "unpivot" => return called,
                "output" => return changes && !self.symbol(at + 1, "."),
                "target" | "source" => return before(&["by"]),
                "system_time" => return before(&["for"]),
                "of" => return before(&["as", "update"]),
                "only" => return before(&["row", "rows"]),
                "user" => return !after && !called,
                "interval" => return false,
                _ if FORMAT.contains(&word) && before(&["for"]) => return true,
                _ => {}
            }
        }
        match word {
            // También son funciones.
            "left" | "right" if called && !after => false,
            "insert" if called && self.verb != "merge" => false,
            "values" if called && matches!(opener, "values") => false,
            _ if self.is_reserved(word) => true,
            "time" if before(&["at"]) => true,
            "user" => !after && !called && self.syntax.dollar_quotes,
            _ if self.is_bare(word) && !called => !after,
            "boolean" if opener == "against" => true,
            _ if TYPES.contains(&word) => self.is_text(at + 1) || (word == "interval" && !called),
            "array" => called || self.symbol(at + 1, "["),
            "row" => called || before(&["current"]),
            "merge" | "replace" => self.verb == word && at < 2,
            "matched" => before(&["when", "not"]),
            "by" => true,
            "nulls" => next(&["first", "last"]),
            "first" | "last" => before(&["nulls", "fetch"]),
            "fetch" => next(&["first", "next"]),
            "next" => before(&["fetch"]),
            "over" | "filter" | "within" => at > 0 && self.symbol(at - 1, ")"),
            "partition" => next(&["by"]) || (after && called),
            "rows" | "range" | "groups" => {
                let numbered = self
                    .parts
                    .get(at + 1)
                    .is_some_and(|p| p.word && !self.is_name(at + 1));
                numbered
                    || next(&[
                        "between",
                        "unbounded",
                        "current",
                        "only",
                        "from",
                        "interval",
                    ])
            }
            "unbounded" | "preceding" | "following" | "exclude" | "ties" | "others" => {
                next(&["preceding", "following", "current", "ties", "no", "group"])
                    || before(&["unbounded", "row", "exclude", "no"])
                    || (matches!(word, "preceding" | "following") && self.operand(at))
            }
            "current" => next(&["row"]),
            "no" => before(&["exclude", "for", "with"]),
            "symmetric" => before(&["between"]),
            "conflict" => before(&["on"]),
            "duplicate" => before(&["on"]),
            "key" => before(&["duplicate", "for", "no", "use", "force", "ignore"]),
            "do" => next(&["nothing", "update"]),
            "nothing" => before(&["do"]),
            "constraint" => before(&["on"]),
            "recursive" => before(&["with"]),
            "materialized" => before(&["as", "not"]),
            "ordinality" | "rollup" => before(&["with", "for"]) || called,
            "cube" => called && before(&["by"]),
            "grouping" | "sets" => next(&["sets"]) || before(&["grouping"]),
            "skip" => next(&["locked"]),
            "locked" => before(&["skip"]),
            "nowait" | "of" | "share" => {
                before(&["update", "share", "for", "in", "key"]) || next(&["mode"])
            }
            "lock" => next(&["in"]),
            "mode" => before(&["share", "boolean", "language"]),
            "language" | "query" | "expansion" => opener == "against",
            "escape" | "collate" | "sounds" => self.operand(at),
            "to" => before(&["similar"]),
            "at" => next(&["time"]),
            "zone" => before(&["time"]),
            "placing" => opener == "overlay",
            "both" | "leading" | "trailing" => opener == "trim",
            "separator" => opener == "group_concat",
            "mod" => self.operand(at) && !called,
            "use" | "force" | "ignore" => next(&["index", "key"]) || before(&["insert", "update"]),
            "index" => before(&["use", "force", "ignore"]),
            "outfile" | "dumpfile" => before(&["into"]),
            "low_priority" | "high_priority" | "delayed" | "quick" => before(&[
                "select",
                "insert",
                "update",
                "delete",
                "replace",
                "sql_calc_found_rows",
            ]),
            "percent" => self.operand(at),
            _ if word.starts_with("sql_") => {
                before(&["select", "distinct", "all", "high_priority"])
            }
            _ => false,
        }
    }

    /// Las demás sentencias: `create`, `alter`, `grant`…
    fn structure(&mut self, at: usize, word: &str, called: bool) -> Option<Role> {
        let level = self.levels.len();
        let inside = self.levels.last().map(|l| (l.inside, l.defines));
        if let Some((Inside::Definitions, true)) = inside {
            let constraint = [
                "constraint",
                "primary",
                "foreign",
                "unique",
                "check",
                "exclude",
                "like",
                "key",
                "index",
                "fulltext",
                "spatial",
                "partition",
            ];
            if !constraint.contains(&word) {
                return None;
            }
            self.level().defines = false;
        }
        if self.level().expects
            && !matches!(
                word,
                "if" | "not"
                    | "exists"
                    | "only"
                    | "concurrently"
                    | "table"
                    | "select"
                    | "truncate"
                    | "statistics"
            )
        {
            return None;
        }
        if TYPES.contains(&word) && !(word == "name" && level == 1) {
            return Some(Role::Type);
        }
        if self.is_bare(word) && word != "user" {
            return Some(Role::Function);
        }
        let known = self.is_reserved(word)
            || STRUCTURE.contains(&word)
            || (self.syntax.brackets && SQLSERVER.contains(&word));
        if !known || (called && matches!(word, "replace" | "left" | "right" | "insert")) {
            return None;
        }
        match word {
            // A partir de aquí es una consulta: `create view v as select …`.
            "select" | "with" | "insert" | "update" | "delete"
                if self.runs(at, word) && !self.is(at + 1, "check") =>
            {
                self.data = true;
                (self.level().with, self.level().naming) = (word == "with", word == "with");
                self.follow(at, word, "");
            }
            // `fetch next from cursor`
            "from" | "into" if self.syntax.brackets && self.verb == "fetch" => {}
            "table" | "view" | "truncate" | "references" | "into" | "from" | "update" => {
                let verbs = ["create", "grant", "deny", "revoke"];
                let events = verbs.contains(&self.verb.as_str()) && word == "update";
                self.level().expects = !events;
                self.level().defines = true;
            }
            // `create index i on t`, pero no `on delete cascade`.
            "on" if !self.is_any(at + 1, &["delete", "update", "schema", "database", "all"]) => {
                self.level().expects = true;
            }
            _ => {}
        }
        Some(Role::Keyword)
    }

    /// Empieza una consulta dentro de otra cosa: una vista o el cuerpo de una función.
    fn runs(&self, at: usize, word: &str) -> bool {
        let query = matches!(word, "select" | "with");
        match self.verb.as_str() {
            "create" => query || (at > 0 && self.is_any(at - 1, &["begin", "then", "else", "do"])),
            "copy" | "prepare" | "declare" | "for" | "if" | "begin" | "return" | "loop" => true,
            "else" | "elsif" | "elseif" | "perform" | "case" | "while" => true,
            _ => false,
        }
    }

    /// Lo que una palabra clave dice de lo que viene después.
    fn follow(&mut self, at: usize, word: &str, opener: &str) {
        let before = |words: &[&str]| at > 0 && self.is_any(at - 1, words);
        let called = self.symbol(at + 1, "(");
        match word {
            "from" => {
                if FROM_INSIDE.contains(&opener) || before(&["distinct"]) {
                    return;
                }
                let level = self.level();
                (level.from, level.expects) = (true, true);
            }
            "join" => self.level().expects = true,
            "straight_join" => self.level().expects = !before(&["select"]),
            "into" => {
                let writes = !self.is_any(at + 1, &["outfile", "dumpfile"]);
                let level = self.level();
                (level.from, level.expects) = (false, writes);
            }
            "update" => {
                let starts = !before(&["for", "do", "key", "then", "on"]);
                let level = self.level();
                (level.from, level.expects, level.with) = (starts, starts, false);
            }
            "using" => {
                let lists = matches!(self.verb.as_str(), "delete" | "merge" | "with")
                    && opener.is_empty()
                    && (!called || self.verb == "merge");
                if lists {
                    let level = self.level();
                    (level.from, level.expects) = (true, true);
                }
            }
            "table" => self.level().expects = true,
            "use" | "force" | "ignore" | "partition" => {
                let next = &["index", "key"];
                self.after_hint = match word {
                    "partition" => called,
                    _ => self.is_any(at + 1, next),
                };
            }
            "select" | "insert" | "delete" | "merge" | "values" => {
                let level = self.level();
                (level.from, level.expects) = (false, false);
                (level.with, level.naming) = (false, false);
            }
            "where" | "group" | "order" | "having" | "limit" | "set" | "window" | "union"
            | "returning" | "offset" | "for" | "except" | "intersect" | "when" => {
                let level = self.level();
                (level.from, level.expects) = (false, false);
            }
            "on" => self.level().expects = false,
            _ => {}
        }
        if self.syntax.brackets {
            self.follow_sqlserver(at, word);
        }
    }

    fn follow_sqlserver(&mut self, at: usize, word: &str) {
        let called = self.symbol(at + 1, "(");
        // `delete tabla` e `insert tabla (…)`, sin `from` ni `into`.
        let names = matches!(word, "delete" | "insert" | "merge")
            && !self.is(at.wrapping_sub(1), "then")
            && !self.is_any(at + 1, &["from", "into", "output"]);
        let formats = self.is_any(at + 1, &["json", "xml", "browse"]);
        let result = at > 0 && self.symbol(at - 1, ")");
        let level = self.levels.last_mut().expect("siempre queda el de fuera");
        match word {
            "select" => level.selects = true,
            "from" | "into" | "where" | "order" | "group" | "union" => level.selects = false,
            "apply" => level.expects = true,
            _ if names => level.expects = true,
            "pivot" | "unpivot" => {
                self.sub.pivots = true;
                self.found.opaque = true;
            }
            "option" => self.sub.hints = true,
            "with" if called && result => self.after_hint = true,
            "with" if called => self.sub.hints = true,
            "for" => level.formats = formats,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statements_of(text: &str, syntax: &Syntax) -> Vec<Statement> {
        let segments = segments(text, syntax).into_iter();
        segments.map(|range| read(text, range, syntax)).collect()
    }

    /// Las palabras de cada clase.
    fn with_role(text: &str, syntax: &Syntax, role: Role) -> Vec<String> {
        let statements = statements_of(text, syntax);
        let roles = statements.into_iter().flat_map(|statement| statement.roles);
        let chosen = roles.filter(|(_, other)| *other == role);
        chosen.map(|(range, _)| text[range].to_owned()).collect()
    }

    #[test]
    fn each_word_has_its_role() {
        let text = "select c.id, upper(nombre) as n, total::numeric(10, 2) t2, 1.5, $1 -- fin\n\
                    from ventas.pedidos p join \"Clientes\" c on c.id = p.cliente_id \
                    where creado > now() - interval '1 day' order by n";
        let words = |role| with_role(text, &Syntax::POSTGRES, role).join(" ");
        assert_eq!(words(Role::Table), "pedidos \"Clientes\"");
        assert_eq!(words(Role::Schema), "ventas");
        assert_eq!(
            words(Role::Column),
            "id nombre total id cliente_id creado n"
        );
        assert_eq!(words(Role::Alias), "c n t2 p c c p");
        assert_eq!(words(Role::Function), "upper now");
        assert_eq!(words(Role::Type), "numeric interval");
        assert_eq!(words(Role::Number), "10 2 1 . 5");
        assert_eq!(words(Role::String), "'1 day'");
        assert_eq!(words(Role::Parameter), "$ 1");
        assert_eq!(words(Role::Comment), "-- fin");
        assert_eq!(
            words(Role::Keyword),
            "select as from join on where order by"
        );
    }

    #[test]
    fn a_definition_has_columns_and_types() {
        let text = "create table if not exists ventas.t (id serial primary key, \
                    tipo estado not null default 'a', nombre varchar(20) references x (y), \
                    constraint c unique (id, nombre))";
        let words = |role| with_role(text, &Syntax::POSTGRES, role).join(" ");
        assert_eq!(words(Role::Table), "t x");
        assert_eq!(words(Role::Column), "id tipo nombre y id nombre");
        assert_eq!(words(Role::Type), "serial estado varchar");
        let text = "create function f() returns int as $$ begin select total from pedidos; end $$ \
                    language plpgsql";
        let words = |role| with_role(text, &Syntax::POSTGRES, role).join(" ");
        assert_eq!(words(Role::Table), "pedidos");
        assert_eq!(words(Role::Column), "total");
        assert_eq!(words(Role::String), "$$ $$");
    }

    #[test]
    fn sql_server_has_its_own_words() {
        let words = |text, role| with_role(text, &Syntax::SQLSERVER, role).join(" ");
        let text = "select top (5) c.[Id], n = len(@a), convert(date, creado, 120) from dbo.t c \
                    with (nolock) cross apply dbo.f(c.id) x where datediff(day, a, b) > 1 \
                    for json path, root('x')";
        assert_eq!(words(text, Role::Table), "t");
        assert_eq!(words(text, Role::Column), "[Id] creado id a b");
        assert_eq!(words(text, Role::Alias), "c n c c x");
        assert_eq!(words(text, Role::Function), "len convert f datediff");
        assert_eq!(words(text, Role::Type), "date");
        assert_eq!(words(text, Role::Parameter), "@ a");
        assert_eq!(
            words(text, Role::Keyword),
            "select top from with nolock cross apply where day for json path root"
        );
        // Sin puntos y comas.
        let text = "declare @a int = 1 set nocount on select a from t insert u (b) values (@a) \
                    exec dbo.p @a delete x from v x where 1 = 1 select c into #z from w";
        assert_eq!(words(text, Role::Table), "t u x v #z w");
        assert_eq!(words(text, Role::Column), "a b c");
        assert_eq!(words(text, Role::Function), "p");
        let found = statements_of(text, &Syntax::SQLSERVER);
        let tables = |statement: &Statement| -> Vec<String> {
            let last = |table: &TableUse| table.path.last().unwrap().text.clone();
            statement.tables.iter().map(last).collect()
        };
        assert_eq!(tables(&found[0]), ["t", "u", "v", "w"]);
        let text = "create procedure dbo.p @a int as begin select a from t where b = @a end";
        assert_eq!(words(text, Role::Table), "t");
        assert_eq!(words(text, Role::Column), "a b");
    }

    /// Las tablas y las columnas de los ejemplos existen, así que confundir cualquier otra
    /// palabra con una de ellas se nota aquí.
    #[test]
    fn only_names_are_taken_for_names() {
        let tables = [
            "clientes",
            "pedidos",
            "Facturas",
            "palabras",
            "palabras raras",
            "lineas",
            "historia",
            "numeros",
            "pg_class",
            "pg_namespace",
            "tables",
            "dual",
        ];
        let columns = [
            "id",
            "nombre",
            "datos",
            "cliente_id",
            "total",
            "creado",
            "Id",
            "Número",
            "Importe",
            "value",
            "key",
            "type",
            "name",
            "status",
            "date",
            "order",
            "pedido_id",
            "relname",
            "oid",
            "nspname",
            "relnamespace",
            "table_name",
            "table_schema",
            "ctid",
            "tableoid",
            "xmin",
            "xmax",
            "mi columna",
            "u",
            "n",
            "doble",
            "g",
            "Lat",
        ];
        for (text, syntax) in [
            (
                include_str!("../tests/valid/postgres.sql"),
                Syntax::POSTGRES,
            ),
            (include_str!("../tests/valid/mysql.sql"), Syntax::MYSQL),
            (
                include_str!("../tests/valid/sqlserver.sql"),
                Syntax::SQLSERVER,
            ),
        ] {
            for statement in statements_of(text, &syntax) {
                let known = |name: &str| statement.defined.contains(&name.to_lowercase());
                let source = text[statement.roles[0].0.start..]
                    .trim_start_matches([';', '\n'])
                    .lines()
                    .next();
                for table in &statement.tables {
                    let name = &table.path.last().unwrap().text;
                    assert!(
                        tables.contains(&name.as_str()) || known(name),
                        "tabla {name}: {source:?}"
                    );
                }
                let sources: Vec<_> = statement.tables.iter().collect();
                for path in &statement.columns {
                    let name = &path.last().unwrap().text;
                    let fine = name == "*" || columns.contains(&name.as_str()) || known(name);
                    assert!(
                        fine || statement.opaque && (path.len() == 1 || known(&path[0].text)),
                        "columna {name}: {source:?}"
                    );
                    if let [.., owner, _] = path.as_slice() {
                        let of = |t: &&TableUse| t.path.last().unwrap().text == owner.text;
                        // `columna.Propiedad`
                        let field = syntax.brackets && columns.contains(&owner.text.as_str());
                        let fine = field
                            || known(&owner.text)
                            || owner.text == "excluded"
                            || sources.iter().any(of);
                        assert!(fine, "de {}: {source:?}", owner.text);
                    }
                }
            }
        }
    }

    #[test]
    fn anything_is_accepted() {
        let all = concat!(
            include_str!("../tests/valid/postgres.sql"),
            include_str!("../tests/valid/esquema-mysql.sql"),
            include_str!("../tests/valid/sqlserver.sql"),
            "select ((a.b. from ,, as as . ( ) ) ) join on ñ.é $$ x $ @ : ::"
        );
        for syntax in [
            Syntax::POSTGRES,
            Syntax::MYSQL,
            Syntax::SQLSERVER,
            Syntax::default(),
        ] {
            // Como si se escribiera letra a letra.
            for statement in all.split_inclusive(';') {
                for end in (0..=statement.len()).filter(|end| statement.is_char_boundary(*end)) {
                    let text = &statement[..end];
                    for range in segments(text, &syntax) {
                        let roles = read(text, range.clone(), &syntax).roles;
                        assert!(roles.is_sorted_by(|a, b| a.0.end <= b.0.start), "{text}");
                        let _ = crate::check::problem(text, range, &syntax);
                    }
                }
            }
        }
    }
}
