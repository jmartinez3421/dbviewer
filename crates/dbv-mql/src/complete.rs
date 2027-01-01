//! Qué se puede escribir en un punto de un texto. Mira solo lo que hay delante.

use crate::{
    lex::{Kind, Token, tokens_in},
    methods::{Method, Owner, any, method},
    operators::{ACCUMULATORS, EXPRESSIONS, PUSH, QUERY, STAGES, TOP, UPDATE},
    roles::{bare, used},
    split::statements,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// Dónde empieza lo que se está escribiendo, con su comilla.
    pub start: usize,
    /// Dónde acaba lo que hay que sustituir: el cursor, o la comilla que tenga detrás.
    pub end: usize,
    /// Lo que ya se ha escrito, sin la comilla.
    pub prefix: String,
    /// La comilla que se ha abierto.
    pub quote: Option<char>,
    pub place: Place,
    /// Si no es la de la conexión.
    pub database: Option<String>,
    pub collection: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// El principio de una orden.
    Start,
    /// Detrás de `show`.
    Show,
    /// Detrás de un punto. Detrás de `db` también puede ir una colección.
    Method(Owner),
    /// El nombre de una base de datos.
    Database,
    /// El nombre de una colección, entre comillas.
    Collection,
    /// Lo que va delante de los dos puntos.
    Key {
        operators: &'static [&'static [&'static str]],
        /// Los campos de dentro de este. Vacío para los del documento.
        fields: Option<String>,
    },
    /// El nombre de un campo como texto.
    Field,
    /// `"$campo"`.
    Path,
    Value,
}

/// Lo que se espera dentro de unos signos.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Inside {
    Filter(String),
    /// Lo que se exige a un campo.
    Condition(String),
    Update,
    /// Campos que reciben cambios. Con `true`, listas a las que se añade.
    Changes(bool),
    Added,
    Document(String),
    /// Nombres de campos con un número.
    Fields,
    Stages,
    Project,
    Group,
    Accumulator,
    Expression,
    Lookup(&'static str),
    Facet,
    Field,
    Collection,
    Database,
    Other,
}

struct Frame<'a> {
    opens: &'a str,
    caller: &'a str,
    index: usize,
    key: Option<&'a str>,
}

/// `None` si en ese punto no hay nada que sugerir.
pub fn context(text: &str, cursor: usize) -> Option<Context> {
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let begin = statements(before).pop().map_or(0, |range| {
        let after = &before[range.end..];
        // Detrás de una orden completa empieza otra en la línea siguiente.
        let ended = after
            .trim_start_matches([' ', '\t'])
            .starts_with([';', '\n', '\r']);
        let skip = after.len() - after.trim_start_matches([';', ' ', '\t', '\n', '\r']).len();
        if ended { range.end + skip } else { range.start }
    });
    let all = tokens_in(before, begin..cursor);
    let last = all.last();
    if last.is_some_and(|token| {
        token.kind == Kind::Comment && (token.open || token.text.starts_with("//"))
    }) {
        return None;
    }
    let mut code: Vec<Token<'_>> = all.into_iter().filter(Token::is_code).collect();
    let (mut start, mut prefix, mut quote) = (cursor, String::new(), None);
    match code.last().filter(|token| token.range.end == cursor) {
        Some(token) if token.kind == Kind::Text && token.open => {
            start = token.range.start;
            prefix = bare(token).to_owned();
            quote = token.text.chars().next();
            code.pop();
        }
        Some(token) if token.kind == Kind::Word => {
            start = token.range.start;
            prefix = token.text.to_owned();
            code.pop();
        }
        Some(token) if matches!(token.kind, Kind::Number | Kind::Regex | Kind::Text) => {
            return None;
        }
        _ => {}
    }
    let (frames, first) = frames(&code);
    if quote.is_none()
        && frames
            .last()
            .is_some_and(|f| f.opens == "{" && f.key.is_none())
    {
        // `direccion.ciudad` necesita comillas, pero se entiende sin ellas.
        while let [.., name, dot] = code.as_slice() {
            if !(dot.is(".") && name.kind == Kind::Word && dot.range.end == start) {
                break;
            }
            start = name.range.start;
            prefix = text[start..cursor].to_owned();
            code.truncate(code.len() - 2);
        }
    }
    let head = head(&code[..first]);
    let place = match frames.is_empty() {
        true if quote.is_some() => return None,
        true => outside(&code, &head)?,
        false => inside(&frames, code.last()?, quote.is_some(), &prefix)?,
    };
    let closed = quote.is_some_and(|quote| text[cursor..].starts_with(quote));
    Some(Context {
        start,
        end: cursor + usize::from(closed),
        prefix,
        quote,
        place,
        database: head.database.or_else(|| used(&text[..begin])),
        collection: head.collection,
    })
}

/// Lo que está abierto en el cursor, y dónde se abrió lo de más fuera.
fn frames<'a>(code: &[Token<'a>]) -> (Vec<Frame<'a>>, usize) {
    let mut frames: Vec<Frame<'a>> = Vec::new();
    let mut first = code.len();
    for (index, token) in code.iter().enumerate() {
        if token.kind != Kind::Symbol {
            continue;
        }
        let previous = index.checked_sub(1).map(|at| &code[at]);
        match token.text {
            "(" | "[" | "{" => {
                if frames.is_empty() {
                    first = index;
                }
                let caller = previous.filter(|t| token.text == "(" && t.kind == Kind::Word);
                frames.push(Frame {
                    opens: token.text,
                    caller: caller.map_or("", |token| token.text),
                    index: 0,
                    key: None,
                });
            }
            ")" | "]" | "}" => {
                frames.pop();
                if frames.is_empty() {
                    first = code.len();
                }
            }
            "," => {
                if let Some(frame) = frames.last_mut() {
                    frame.index += 1;
                    frame.key = None;
                }
            }
            ":" => {
                if let Some(frame) = frames.last_mut() {
                    frame.key = previous.map(bare);
                }
            }
            _ => {}
        }
    }
    (frames, first)
}

/// La función entre cuyos paréntesis está el cursor, y qué argumento se está escribiendo.
pub fn call(text: &str, cursor: usize) -> Option<(&'static Method, usize)> {
    let before = text.get(..cursor)?;
    let range = statements(before).pop()?;
    let code: Vec<_> = tokens_in(before, range.start..cursor)
        .into_iter()
        .filter(Token::is_code)
        .collect();
    let (frames, _) = frames(&code);
    let frame = frames.first()?;
    Some((any(frame.caller)?, frame.index))
}

/// Lo que ya está dicho delante de lo que se escribe.
#[derive(Default)]
struct Head {
    database: Option<String>,
    collection: Option<String>,
    /// La última función llamada.
    call: Option<String>,
}

fn head(code: &[Token<'_>]) -> Head {
    let mut head = Head::default();
    let mut depth = 0usize;
    for (index, token) in code.iter().enumerate() {
        let back = |n: usize| index.checked_sub(n).map(|at| &code[at]);
        let after = |symbol: &str| back(1).is_some_and(|token| token.is(symbol));
        match token.text {
            _ if depth == 1 && token.kind == Kind::Text && after("(") => {
                let caller = back(2).map_or("", |token| token.text);
                match caller {
                    "getSiblingDB" => head.database = Some(bare(token).to_owned()),
                    "getCollection" => head.collection = Some(bare(token).to_owned()),
                    _ => {}
                }
            }
            _ if depth == 1 && token.kind == Kind::Text && after("[") && head.call.is_none() => {
                head.collection = Some(bare(token).to_owned());
            }
            "(" | "[" | "{" if token.kind == Kind::Symbol => depth += 1,
            ")" | "]" | "}" if token.kind == Kind::Symbol => depth = depth.saturating_sub(1),
            name if depth == 0 && token.kind == Kind::Word && after(".") => {
                if code.get(index + 1).is_some_and(|token| token.is("(")) || index + 1 == code.len()
                {
                    if !matches!(name, "getSiblingDB" | "getCollection") {
                        head.call = Some(name.to_owned());
                    }
                } else if head.call.is_none() {
                    head.collection = Some(match head.collection.take() {
                        Some(start) => format!("{start}.{name}"),
                        None => name.to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
    head
}

/// Lo que va fuera de los paréntesis.
fn outside(code: &[Token<'_>], head: &Head) -> Option<Place> {
    let code = match code {
        [first, rest @ ..] if first.is_word("explain") => rest,
        _ => code,
    };
    match code {
        [] => Some(Place::Start),
        [first] if first.is_word("use") => Some(Place::Database),
        [first] if first.is_word("show") => Some(Place::Show),
        [first, .., last] if first.is_word("db") && last.is(".") => {
            let owner = match &head.call {
                None if head.collection.is_none() => Owner::Database,
                None => Owner::Collection,
                Some(name) => {
                    let goes_on = matches!(name.as_str(), "find" | "aggregate")
                        || method(Owner::Cursor, name).is_some();
                    goes_on.then_some(Owner::Cursor)?
                }
            };
            Some(Place::Method(owner))
        }
        _ => None,
    }
}

fn inside(frames: &[Frame<'_>], last: &Token<'_>, quoted: bool, prefix: &str) -> Option<Place> {
    let (outer, rest) = frames.split_first()?;
    let mut inside = argument(outer);
    for frame in rest {
        if frame.opens == "(" {
            // Los argumentos de `ObjectId(…)`.
            return None;
        }
        if frame.opens == "{"
            && let Some(key) = frame.key
        {
            inside = value(inside, key);
        }
    }
    let frame = frames.last()?;
    let starts = last.is("{") || last.is(",") || last.is("[") || last.is("(") || last.is(":");
    if !starts {
        return None;
    }
    if frame.opens == "{" && frame.key.is_none() {
        return key(inside);
    }
    match (inside, quoted) {
        (Inside::Field, _) => Some(Place::Field),
        (Inside::Collection, _) => Some(Place::Collection),
        (Inside::Database, _) => Some(Place::Database),
        (Inside::Expression | Inside::Project | Inside::Accumulator, true) => {
            (prefix.is_empty() || prefix.starts_with('$')).then_some(Place::Path)
        }
        (_, true) => None,
        (_, false) => Some(Place::Value),
    }
}

fn argument(frame: &Frame<'_>) -> Inside {
    let whole = String::new;
    match (frame.caller, frame.index) {
        ("", _) if frame.opens == "[" => Inside::Collection,
        ("getCollection", 0) => Inside::Collection,
        ("getSiblingDB", 0) => Inside::Database,
        ("renameCollection" | "createCollection" | "createView", 0) => Inside::Other,
        ("createView", 1) => Inside::Collection,
        ("aggregate", 0) | ("createView", 2) => Inside::Stages,
        ("distinct", 0) => Inside::Field,
        ("distinct", 1) => Inside::Filter(whole()),
        (
            "find" | "findOne" | "count" | "countDocuments" | "deleteOne" | "deleteMany"
            | "updateOne" | "updateMany" | "replaceOne" | "findOneAndDelete" | "findOneAndReplace"
            | "findOneAndUpdate",
            0,
        ) => Inside::Filter(whole()),
        ("find" | "findOne", 1) | ("projection", 0) => Inside::Project,
        ("sort" | "hint" | "min" | "max" | "createIndex" | "createIndexes", 0) => Inside::Fields,
        ("updateOne" | "updateMany" | "findOneAndUpdate", 1) => Inside::Update,
        ("replaceOne" | "findOneAndReplace", 1) | ("insertOne" | "insertMany", 0) => {
            Inside::Document(whole())
        }
        _ => Inside::Other,
    }
}

/// Lo que va detrás de los dos puntos.
fn value(outer: Inside, key: &str) -> Inside {
    let nested = |path: &str| match path {
        "" => key.to_owned(),
        path => format!("{path}.{key}"),
    };
    match outer {
        Inside::Filter(path) => match key {
            "$and" | "$or" | "$nor" => Inside::Filter(path),
            "$expr" => Inside::Expression,
            _ if key.starts_with('$') => value(Inside::Condition(path), key),
            _ => Inside::Condition(nested(&path)),
        },
        Inside::Condition(path) => match key {
            "$elemMatch" => Inside::Filter(path),
            "$not" => Inside::Condition(path),
            _ => Inside::Other,
        },
        Inside::Update => match key {
            "$push" | "$addToSet" => Inside::Changes(true),
            "$pull" => Inside::Filter(String::new()),
            _ => Inside::Changes(false),
        },
        Inside::Changes(true) => Inside::Added,
        Inside::Changes(false) => Inside::Document(key.to_owned()),
        Inside::Document(path) => Inside::Document(nested(&path)),
        Inside::Stages => match key {
            "$match" => Inside::Filter(String::new()),
            "$project" | "$addFields" | "$set" => Inside::Project,
            "$group" => Inside::Group,
            "$sort" => Inside::Fields,
            "$unset" => Inside::Field,
            "$lookup" | "$graphLookup" => Inside::Lookup("from"),
            "$unionWith" => Inside::Lookup("coll"),
            "$facet" => Inside::Facet,
            "$limit" | "$skip" | "$sample" | "$count" | "$out" | "$merge" => Inside::Other,
            _ => Inside::Expression,
        },
        Inside::Lookup(from) => match key {
            key if key == from => Inside::Collection,
            "localField" => Inside::Field,
            "startWith" => Inside::Expression,
            "pipeline" => Inside::Stages,
            _ => Inside::Other,
        },
        Inside::Facet => Inside::Stages,
        Inside::Group if key == "_id" => Inside::Expression,
        Inside::Group => Inside::Accumulator,
        Inside::Project | Inside::Accumulator | Inside::Expression => Inside::Expression,
        Inside::Fields
        | Inside::Added
        | Inside::Field
        | Inside::Collection
        | Inside::Database
        | Inside::Other => Inside::Other,
    }
}

fn key(inside: Inside) -> Option<Place> {
    let all = Some(String::new());
    let (operators, fields): (&'static [&'static [&'static str]], _) = match inside {
        Inside::Filter(path) => match path.is_empty() {
            true => (&[TOP], Some(path)),
            // Dentro de `$elemMatch` puede ir un campo o una condición.
            false => (&[QUERY, TOP], Some(path)),
        },
        Inside::Condition(path) => (&[QUERY], Some(path)),
        Inside::Update => (&[UPDATE], None),
        Inside::Changes(_) | Inside::Fields | Inside::Project => (&[], all),
        Inside::Added => (&[PUSH], None),
        Inside::Document(path) => (&[], Some(path)),
        Inside::Stages => (&[STAGES], None),
        Inside::Accumulator => (&[ACCUMULATORS], None),
        Inside::Expression => (&[EXPRESSIONS], None),
        Inside::Lookup("from") => (
            &[&[
                "as",
                "foreignField",
                "from",
                "let",
                "localField",
                "pipeline",
            ]],
            None,
        ),
        Inside::Lookup(_) => (&[&["coll", "pipeline"]], None),
        Inside::Group => (&[&["_id"]], None),
        Inside::Facet | Inside::Field | Inside::Collection | Inside::Database | Inside::Other => {
            return None;
        }
    };
    Some(Place::Key { operators, fields })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El cursor se marca con `|`.
    fn at(text: &str) -> Option<Context> {
        let cursor = text.find('|').unwrap();
        context(&text.replacen('|', "", 1), cursor)
    }

    fn place(text: &str) -> Option<Place> {
        at(text).map(|context| context.place)
    }

    fn keys(operators: &'static [&'static [&'static str]], fields: Option<&str>) -> Option<Place> {
        let fields = fields.map(str::to_owned);
        Some(Place::Key { operators, fields })
    }

    #[test]
    fn outside_the_parentheses() {
        for (text, expected) in [
            ("|", Some(Place::Start)),
            ("d|", Some(Place::Start)),
            ("explain |", Some(Place::Start)),
            ("db.a.find({})\n|", Some(Place::Start)),
            ("db.a.find({}); d|", Some(Place::Start)),
            ("use t|", Some(Place::Database)),
            ("show |", Some(Place::Show)),
            ("db.|", Some(Place::Method(Owner::Database))),
            (
                "db.cli|\ndb.b.find({})",
                Some(Place::Method(Owner::Database)),
            ),
            ("db.a.|", Some(Place::Method(Owner::Collection))),
            ("db['a b'].f|", Some(Place::Method(Owner::Collection))),
            (
                "db.getSiblingDB('x').|",
                Some(Place::Method(Owner::Database)),
            ),
            (
                "db.a.find({ x: 1 })\n  .so|",
                Some(Place::Method(Owner::Cursor)),
            ),
            ("db.a.insertOne({}).|", None),
            ("db.a.find({}) |", None),
            ("db.a.find({}) // so|", None),
        ] {
            assert_eq!(place(text), expected, "{text}");
        }
    }

    #[test]
    fn keys_depend_on_where_they_are() {
        for (text, expected) in [
            ("db.a.find({ |", keys(&[TOP], Some(""))),
            ("db.a.find({ x: 1, n| })", keys(&[TOP], Some(""))),
            ("db.a.find({ x: { $g| } })", keys(&[QUERY], Some("x"))),
            (
                "db.a.find({ $or: [{ x: 1 }, { | }] })",
                keys(&[TOP], Some("")),
            ),
            (
                "db.a.find({ x: { $elemMatch: { | } } })",
                keys(&[QUERY, TOP], Some("x")),
            ),
            ("db.a.find({}, { | })", keys(&[], Some(""))),
            ("db.a.find({}).sort({ | })", keys(&[], Some(""))),
            ("db.a.updateOne({}, { | })", keys(&[UPDATE], None)),
            ("db.a.updateOne({}, { $set: { | } })", keys(&[], Some(""))),
            (
                "db.a.updateOne({}, { $push: { x: { | } } })",
                keys(&[PUSH], None),
            ),
            (
                "db.a.insertOne({ x: { y: { | } } })",
                keys(&[], Some("x.y")),
            ),
            ("db.a.aggregate([{ | }])", keys(&[STAGES], None)),
            (
                "db.a.aggregate([{ $match: { | } }])",
                keys(&[TOP], Some("")),
            ),
            (
                "db.a.aggregate([{ $group: { _id: 1, t: { | } } }])",
                keys(&[ACCUMULATORS], None),
            ),
            (
                "db.a.aggregate([{ $project: { t: { | } } }])",
                keys(&[EXPRESSIONS], None),
            ),
            (
                "db.a.aggregate([{ $facet: { t: [{ | }] } }])",
                keys(&[STAGES], None),
            ),
            ("db.a.find({ x: 1 |", None),
            ("db.a.find({ x: 1|", None),
        ] {
            assert_eq!(place(text), expected, "{text}");
        }
    }

    #[test]
    fn values_and_texts() {
        for (text, expected) in [
            ("db.a.find({ x: |", Some(Place::Value)),
            ("db.a.find({ x: '|", None),
            ("db.a.find({ x: ObjectId('|", None),
            (
                "db.a.aggregate([{ $group: { _id: '$|' } }])",
                Some(Place::Path),
            ),
            (
                "db.a.aggregate([{ $project: { t: { $sum: ['$a', \"|\"] } } }])",
                Some(Place::Path),
            ),
            (
                "db.a.aggregate([{ $lookup: { from: '|' } }])",
                Some(Place::Collection),
            ),
            ("db.a.distinct('|')", Some(Place::Field)),
            ("db.getCollection('|", Some(Place::Collection)),
            ("db['|", Some(Place::Collection)),
            ("db.getSiblingDB('|", Some(Place::Database)),
        ] {
            assert_eq!(place(text), expected, "{text}");
        }
    }

    #[test]
    fn what_is_replaced() {
        let found = at("use otra\ndb.a.find({ 'x.y|': 1 })").unwrap();
        assert_eq!((found.start, found.end), (21, 26));
        assert_eq!((found.prefix.as_str(), found.quote), ("x.y", Some('\'')));
        assert_eq!(found.database.as_deref(), Some("otra"));
        assert_eq!(found.collection.as_deref(), Some("a"));
        let found = at("db.getSiblingDB('t').a.b.find({ x.y|").unwrap();
        assert_eq!((found.start, found.prefix.as_str()), (32, "x.y"));
        assert_eq!(found.database.as_deref(), Some("t"));
        assert_eq!(found.collection.as_deref(), Some("a.b"));
    }

    #[test]
    fn the_call_around_the_cursor() {
        let found = |text: &str| call(text, text.len()).map(|(method, at)| (method.name, at));
        assert_eq!(
            found("db.a.updateOne({ x: [1, 2] }, { $set"),
            Some(("updateOne", 1))
        );
        assert_eq!(found("db.a.find({}).sort("), Some(("sort", 0)));
        assert_eq!(found("db.a.find({})"), None);
    }

    #[test]
    fn it_works_anywhere() {
        let text = "// ñ\ndb.getCollection('ñ').aggregate([{ $a: [1, { \"b\": /x/ }] }]).sort(;]}";
        for cursor in 0..=text.len() {
            context(text, cursor);
        }
    }
}
