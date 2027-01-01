//! Lectura de una orden.

use std::{
    ops::Range,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    Problem, dates,
    lex::{Kind, Token, tokens},
    value::{Document, Key, Node, Value},
};

/// Una orden de la consola.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    /// Lleva delante `explain`: se pide su plan y no que se ejecute.
    pub explain: bool,
    pub order: Order,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Order {
    Use(Key),
    /// `show dbs`, `show collections`…
    Show(Key),
    /// Lo que sigue a `db`.
    Calls {
        /// La que indique `getSiblingDB`.
        database: Option<Key>,
        collection: Option<Key>,
        calls: Vec<Call>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: Key,
    pub arguments: Vec<Node>,
    /// Desde el nombre hasta el paréntesis que la cierra.
    pub range: Range<usize>,
}

type Result<T> = std::result::Result<T, Problem>;

/// Más niveles que los que admite MongoDB. Evita agotar la pila.
const MAX_DEPTH: usize = 120;

const NO_JAVASCRIPT: &str = "Aquí no se ejecuta JavaScript: solo órdenes sueltas con sus valores.";

/// Lee una sola orden.
pub fn parse(text: &str) -> Result<Statement> {
    let mut parser = Parser::new(text)?;
    let statement = parser.statement()?;
    parser.eat(";");
    parser.finish()?;
    Ok(statement)
}

/// Lee un valor suelto, como los que se pasan a una orden.
pub fn value(text: &str) -> Result<Value> {
    let mut parser = Parser::new(text)?;
    let node = parser.value()?;
    parser.finish()?;
    Ok(node.value)
}

struct Parser<'a> {
    tokens: Vec<Token<'a>>,
    at: usize,
    end: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Result<Self> {
        let all = tokens(text);
        if let Some(open) = all.iter().find(|token| token.open) {
            let what = match open.kind {
                Kind::Comment => "Falta cerrar este comentario.",
                _ => "Falta cerrar estas comillas.",
            };
            return Err(Problem::new(open.range.clone(), what));
        }
        Ok(Self {
            tokens: all.into_iter().filter(Token::is_code).collect(),
            at: 0,
            end: text.trim_end().len(),
            depth: 0,
        })
    }

    /// No queda nada por leer.
    fn finish(&self) -> Result<()> {
        match self.peek() {
            None => Ok(()),
            Some(token) => Err(Problem::new(token.range.clone(), "Aquí sobra algo.")),
        }
    }

    fn peek(&self) -> Option<&Token<'a>> {
        self.tokens.get(self.at)
    }

    fn next(&mut self, missing: &str) -> Result<Token<'a>> {
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        token.ok_or_else(|| Problem::new(self.end..self.end, missing))
    }

    fn eat(&mut self, symbol: &str) -> bool {
        let found = self.peek().is_some_and(|token| token.is(symbol));
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: &str) -> Result<Token<'a>> {
        let missing = format!("Falta «{symbol}».");
        let token = self.next(&missing)?;
        match token.is(symbol) {
            true => Ok(token),
            false => Err(Problem::new(token.range, missing)),
        }
    }

    fn name(&mut self, missing: &str) -> Result<Key> {
        let token = self.next(missing)?;
        match token.kind {
            Kind::Word => Ok(key(&token)),
            _ => Err(Problem::new(token.range, missing)),
        }
    }

    fn statement(&mut self) -> Result<Statement> {
        const START: &str = "Una orden empieza por «db», «use» o «show».";
        let mut first = self.next(START)?;
        let explain = first.is_word("explain");
        if explain {
            first = self.next(START)?;
        }
        let order = match (first.kind, first.text) {
            (Kind::Word, "db") => self.calls()?,
            (Kind::Word, "use") => Order::Use(self.bare("Falta el nombre de la base de datos.")?),
            (Kind::Word, "show") => {
                Order::Show(self.name("Falta qué mostrar: «dbs» o «collections».")?)
            }
            (Kind::Word, "const" | "let" | "var" | "function" | "for" | "if" | "print") => {
                return Err(Problem::new(first.range, NO_JAVASCRIPT));
            }
            _ => return Err(Problem::new(first.range, START)),
        };
        Ok(Statement { explain, order })
    }

    /// Un nombre sin comillas, aunque lleve guiones.
    fn bare(&mut self, missing: &str) -> Result<Key> {
        let first = self.next(missing)?;
        if first.kind == Kind::Text {
            return Ok(Key {
                text: unquote(&first)?,
                range: first.range,
            });
        }
        let mut found = key(&first);
        if !matches!(first.kind, Kind::Word | Kind::Number) {
            return Err(Problem::new(first.range, missing));
        }
        while let Some(token) = self.peek().filter(|t| t.range.start == found.range.end) {
            if token.is(";") {
                break;
            }
            found.text.push_str(token.text);
            found.range.end = token.range.end;
            self.at += 1;
        }
        Ok(found)
    }

    /// Lo que sigue a `db`.
    fn calls(&mut self) -> Result<Order> {
        let (mut database, mut collection): (Option<Key>, Option<Key>) = (None, None);
        let mut calls: Vec<Call> = Vec::new();
        loop {
            let name = if self.eat("[") {
                let token = self.next("Falta el nombre de la colección.")?;
                if token.kind != Kind::Text {
                    let message = "El nombre de la colección va entre comillas.";
                    return Err(Problem::new(token.range, message));
                }
                self.expect("]")?;
                Key {
                    text: unquote(&token)?,
                    range: token.range,
                }
            } else if self.eat(".") {
                let missing = match &collection {
                    None => "Falta el nombre de la colección o de una función.",
                    Some(_) => "Falta qué hacer, como «find()».",
                };
                let name = self.name(missing)?;
                if self.peek().is_some_and(|token| token.is("(")) {
                    let call = self.call(name)?;
                    let changes = match call.name.text.as_str() {
                        "getSiblingDB" if collection.is_none() => Some(&mut database),
                        "getCollection" if collection.is_none() => Some(&mut collection),
                        _ => None,
                    };
                    match changes.filter(|_| calls.is_empty()) {
                        Some(place) => *place = Some(only_name(call)?),
                        None => calls.push(call),
                    }
                    continue;
                }
                name
            } else {
                break;
            };
            if let Some(call) = calls.last() {
                let message = format!("Detrás de «{}()» falta un paréntesis.", call.name.text);
                return Err(Problem::new(name.range, message));
            }
            match &mut collection {
                // Una colección puede llevar puntos: `db.sistema.usuarios`.
                Some(collection) => {
                    collection.text = format!("{}.{}", collection.text, name.text);
                    collection.range.end = name.range.end;
                }
                None => collection = Some(name),
            }
        }
        if calls.is_empty() {
            let at = collection.as_ref().or(database.as_ref());
            let at = at.map_or(self.end..self.end, |key| key.range.clone());
            let message = "Falta qué hacer, como «find()».";
            return Err(Problem::new(at, message));
        }
        Ok(Order::Calls {
            database,
            collection,
            calls,
        })
    }

    fn call(&mut self, name: Key) -> Result<Call> {
        self.expect("(")?;
        let mut arguments = Vec::new();
        let end = loop {
            if let Some(close) = self.peek().filter(|token| token.is(")")) {
                let end = close.range.end;
                self.at += 1;
                break end;
            }
            arguments.push(self.value()?);
            if !self.eat(",") {
                break self.expect(")")?.range.end;
            }
        };
        Ok(Call {
            range: name.range.start..end,
            name,
            arguments,
        })
    }

    fn value(&mut self) -> Result<Node> {
        self.depth += 1;
        let value = self.nested();
        self.depth -= 1;
        let value = value?;
        // Lo que viene detrás sería una operación.
        if let Some(token) = self.peek() {
            let operates = ["+", "-", "*", "/", "%", "=", "?", "|", "&", "."];
            if token.kind == Kind::Symbol && operates.contains(&token.text) {
                return Err(Problem::new(token.range.clone(), NO_JAVASCRIPT));
            }
        }
        Ok(value)
    }

    fn nested(&mut self) -> Result<Node> {
        let token = self.next("Falta un valor.")?;
        if self.depth > MAX_DEPTH {
            return Err(Problem::new(token.range, "Hay demasiados niveles."));
        }
        let start = token.range.start;
        let value = match (token.kind, token.text) {
            (Kind::Symbol, "{") => Value::Document(self.document()?),
            (Kind::Symbol, "[") => Value::List(self.list()?),
            (Kind::Symbol, sign @ ("-" | "+")) => {
                let number = self.next("Falta un número.")?;
                let negative = sign == "-";
                match (number.kind, number.text) {
                    (Kind::Number, text) => self::number(text, negative)
                        .ok_or_else(|| Problem::new(number.range, "No es un número."))?,
                    (Kind::Word, "Infinity") => Value::Double(match negative {
                        true => f64::NEG_INFINITY,
                        false => f64::INFINITY,
                    }),
                    _ => return Err(Problem::new(number.range, "Falta un número.")),
                }
            }
            (Kind::Number, text) => number(text, false)
                .ok_or_else(|| Problem::new(token.range.clone(), "No es un número."))?,
            (Kind::Text, _) => Value::Text(unquote(&token)?),
            (Kind::Regex, text) => {
                let end = text.rfind('/').unwrap_or(0);
                // `\/` solo hace falta para escribirla.
                let pattern = text[1..end].replace("\\/", "/");
                regex(&pattern, &text[end + 1..], token.range.clone())?
            }
            (Kind::Word, "null" | "undefined") => Value::Null,
            (Kind::Word, "true") => Value::Bool(true),
            (Kind::Word, "false") => Value::Bool(false),
            (Kind::Word, "NaN") => Value::Double(f64::NAN),
            (Kind::Word, "Infinity") => Value::Double(f64::INFINITY),
            (Kind::Word, "function") => {
                let message = "El código de JavaScript va entre comillas.";
                return Err(Problem::new(token.range, message));
            }
            (Kind::Word, "new") => {
                let name = self.name("Falta qué crear, como «Date()».")?;
                self.build(name)?
            }
            (Kind::Word, _) => self.build(key(&token))?,
            (_, ")" | "]" | "}" | ",") => {
                return Err(Problem::new(token.range, "Falta un valor."));
            }
            _ => return Err(Problem::new(token.range, "Esto no es un valor.")),
        };
        let end = self.tokens[self.at - 1].range.end;
        Ok(Node {
            range: start..end,
            value,
        })
    }

    fn document(&mut self) -> Result<Document> {
        let mut fields: Document = Vec::new();
        loop {
            if self.eat("}") {
                return Ok(fields);
            }
            let name = self.next("Falta «}».")?;
            let name = match name.kind {
                Kind::Word | Kind::Number => key(&name),
                Kind::Text => Key {
                    text: unquote(&name)?,
                    range: name.range,
                },
                _ if name.is(".") => return Err(Problem::new(name.range, NO_JAVASCRIPT)),
                _ => return Err(Problem::new(name.range, "Falta el nombre de un campo.")),
            };
            if self.peek().is_some_and(|token| token.is(".")) {
                let message = "Un campo con puntos va entre comillas.";
                return Err(Problem::new(name.range, message));
            }
            self.expect(":")?;
            let value = self.value()?;
            // Como en JavaScript, vale el último.
            match fields.iter_mut().find(|(other, _)| other.text == name.text) {
                Some((_, old)) => *old = value,
                None => fields.push((name, value)),
            }
            if !self.eat(",") {
                self.expect("}")?;
                return Ok(fields);
            }
        }
    }

    fn list(&mut self) -> Result<Vec<Node>> {
        let mut items = Vec::new();
        loop {
            if self.eat("]") {
                return Ok(items);
            }
            items.push(self.value()?);
            if !self.eat(",") {
                self.expect("]")?;
                return Ok(items);
            }
        }
    }

    /// Un valor que se escribe como una función: `ObjectId("…")`.
    fn build(&mut self, name: Key) -> Result<Value> {
        if !self.peek().is_some_and(|token| token.is("(")) {
            if let "MinKey" | "MaxKey" = name.text.as_str() {
                return Ok(constant(&name.text));
            }
            let message = match self.peek().is_some_and(|token| token.is(".")) {
                true => NO_JAVASCRIPT.to_owned(),
                false => format!(
                    "«{}» no es un valor. Si es un texto, va entre comillas.",
                    name.text
                ),
            };
            return Err(Problem::new(name.range, message));
        }
        let call = self.call(name)?;
        construct(&call)
    }
}

fn key(token: &Token<'_>) -> Key {
    Key {
        range: token.range.clone(),
        text: token.text.to_owned(),
    }
}

fn constant(name: &str) -> Value {
    match name {
        "MinKey" => Value::MinKey,
        _ => Value::MaxKey,
    }
}

/// El nombre que recibe `getCollection` o `getSiblingDB`.
fn only_name(call: Call) -> Result<Key> {
    match <[Node; 1]>::try_from(call.arguments) {
        Ok(
            [
                Node {
                    range,
                    value: Value::Text(text),
                },
            ],
        ) if !text.is_empty() => Ok(Key { range, text }),
        _ => {
            let message = format!("«{}» necesita un nombre entre comillas.", call.name.text);
            Err(Problem::new(call.range, message))
        }
    }
}

/// Valores que se escriben como una función, con lo que reciben.
pub const CONSTRUCTORS: &[(&str, &str)] = &[
    ("BinData", "subtipo, \"base64\""),
    ("Date", "\"fecha\""),
    ("ISODate", "\"fecha\""),
    ("Int32", "número"),
    ("Long", "número"),
    ("MaxKey", ""),
    ("MinKey", ""),
    ("NumberDecimal", "\"número\""),
    ("NumberInt", "número"),
    ("NumberLong", "\"número\""),
    ("ObjectId", "\"hexadecimal\""),
    ("RegExp", "\"patrón\", \"opciones\""),
    ("Timestamp", "segundos, orden"),
    ("UUID", "\"uuid\""),
];

/// Crea un valor como si se llamara a esa función.
pub(crate) fn build(name: &str, arguments: Vec<Value>) -> Option<Value> {
    let call = Call {
        name: Key {
            range: 0..0,
            text: name.to_owned(),
        },
        arguments: arguments.into_iter().map(Node::from).collect(),
        range: 0..0,
    };
    construct(&call).ok()
}

fn construct(call: &Call) -> Result<Value> {
    let fail = |message: &str| Err(Problem::new(call.range.clone(), message));
    let arguments: Vec<&Value> = call.arguments.iter().map(|node| &node.value).collect();
    let now = || {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        now.map_or(0, |now| now.as_millis() as i64)
    };
    Ok(match (call.name.text.as_str(), arguments.as_slice()) {
        ("ObjectId", [Value::Text(text)]) => match bytes_from_hex(text) {
            Some(bytes) => Value::ObjectId(bytes),
            None => return fail("Un ObjectId tiene 24 cifras hexadecimales."),
        },
        ("ObjectId", _) => return fail("Escribe el ObjectId entre comillas."),
        ("ISODate" | "Date", []) => Value::Date(now()),
        ("ISODate" | "Date", [Value::Text(text)]) => match dates::parse(text) {
            Some(millis) => Value::Date(millis),
            None => return fail("La fecha se escribe como «2024-01-31T10:30:00Z»."),
        },
        ("Date", [value]) if whole(value).is_some() => {
            Value::Date(whole(value).unwrap_or_default())
        }
        ("ISODate" | "Date", _) => {
            return fail("La fecha se escribe entre comillas, como «2024-01-31».");
        }
        ("NumberLong" | "Long", [value]) => match whole(value) {
            Some(number) => Value::Long(number),
            None => return fail("No es un entero de 64 bits."),
        },
        ("NumberInt" | "Int32", [value]) => match whole(value).map(i32::try_from) {
            Some(Ok(number)) => Value::Int(number),
            _ => return fail("No es un entero de 32 bits."),
        },
        ("NumberDecimal" | "Decimal128", [value]) => match value {
            Value::Text(text) if is_decimal(text) => Value::Decimal(text.clone()),
            Value::Int(number) => Value::Decimal(number.to_string()),
            Value::Long(number) => Value::Decimal(number.to_string()),
            // Ya se habría redondeado.
            _ => return fail("Escribe el número entre comillas, para no perder cifras."),
        },
        ("UUID", [Value::Text(text)]) => match bytes_from_hex::<16>(&text.replace('-', "")) {
            Some(bytes) => Value::Binary {
                subtype: 4,
                bytes: bytes.to_vec(),
            },
            None => return fail("Un UUID tiene 32 cifras hexadecimales."),
        },
        ("BinData", [Value::Int(subtype @ 0..=255), Value::Text(text)]) => match base64(text) {
            Some(bytes) => Value::Binary {
                subtype: *subtype as u8,
                bytes,
            },
            None => return fail("El contenido no está en base64."),
        },
        ("RegExp", [Value::Text(pattern)]) => regex(pattern, "", call.range.clone())?,
        ("RegExp", [Value::Text(pattern), Value::Text(options)]) => {
            regex(pattern, options, call.range.clone())?
        }
        ("Timestamp", [time, increment]) => {
            let part = |value| whole(value).and_then(|number| u32::try_from(number).ok());
            match (part(time), part(increment)) {
                (Some(time), Some(increment)) => Value::Timestamp { time, increment },
                _ => return fail("Un Timestamp son dos enteros positivos."),
            }
        }
        ("MinKey" | "MaxKey", []) => constant(&call.name.text),
        ("Code", [Value::Text(code)]) => Value::Code(code.clone()),
        (name, _) if CONSTRUCTORS.iter().any(|(known, _)| *known == name) => {
            return fail("Estos datos no valen para crear el valor.");
        }
        (name, _) => {
            let message = format!("No se conoce «{name}()». {NO_JAVASCRIPT}");
            return Err(Problem::new(call.name.range.clone(), message));
        }
    })
}

fn whole(value: &Value) -> Option<i64> {
    match value {
        Value::Int(number) => Some((*number).into()),
        Value::Long(number) => Some(*number),
        Value::Text(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn is_decimal(text: &str) -> bool {
    let unsigned = text.trim_start_matches(['-', '+']);
    if ["nan", "inf", "infinity"].contains(&unsigned.to_ascii_lowercase().as_str()) {
        return true;
    }
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let (number, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((number, exponent)) => (number, Some(exponent.trim_start_matches(['-', '+']))),
        None => (unsigned, None),
    };
    let (integer, fraction) = number.split_once('.').unwrap_or((number, ""));
    let some = !integer.is_empty() || !fraction.is_empty();
    let exponent = exponent.is_none_or(|text| !text.is_empty() && digits(text));
    some && digits(integer) && digits(fraction) && exponent
}

fn regex(pattern: &str, options: &str, range: Range<usize>) -> Result<Value> {
    if let Some(other) = options.chars().find(|c| !"imsxu".contains(*c)) {
        let message = match other {
            'g' => "MongoDB no usa la opción «g»: siempre busca en todo el texto.".to_owned(),
            other => format!("«{other}» no es una opción. Se admiten i, m, s, x y u."),
        };
        return Err(Problem::new(range, message));
    }
    // El formato exige que vayan en orden.
    let mut options: Vec<char> = options.chars().collect();
    options.sort_unstable();
    options.dedup();
    Ok(Value::Regex {
        pattern: pattern.to_owned(),
        options: options.into_iter().collect(),
    })
}

/// Un entero ocupa 32 bits si cabe y si no 64. Con punto o exponente es de coma flotante.
fn number(text: &str, negative: bool) -> Option<Value> {
    let clean = text.replace('_', "");
    let sign = if negative { "-" } else { "" };
    if let Some(digits) = clean.strip_prefix("0x") {
        let number = i64::from_str_radix(&format!("{sign}{digits}"), 16).ok()?;
        return Some(integer(number));
    }
    if let Ok(number) = format!("{sign}{clean}").parse::<i64>() {
        return Some(integer(number));
    }
    // `1n`, `12abc` o `inf` no lo son.
    let valid = clean
        .chars()
        .all(|c| c.is_ascii_digit() || "eE.+-".contains(c));
    let number: f64 = clean.parse().ok().filter(|_| valid)?;
    Some(Value::Double(if negative { -number } else { number }))
}

fn integer(number: i64) -> Value {
    match i32::try_from(number) {
        Ok(number) => Value::Int(number),
        Err(_) => Value::Long(number),
    }
}

fn bytes_from_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; N];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(bytes)
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim_end_matches('=');
    if !text.len().is_multiple_of(4) || digits.len() % 4 == 1 {
        return None;
    }
    let (mut bytes, mut bits, mut count) = (Vec::new(), 0u32, 0);
    for byte in digits.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Some(bytes)
}

/// Lo que dice un texto entre comillas.
fn unquote(token: &Token<'_>) -> Result<String> {
    let inside = &token.text[1..token.text.len() - 1];
    if token.text.starts_with('`') && inside.contains("${") {
        return Err(Problem::new(token.range.clone(), NO_JAVASCRIPT));
    }
    let mut out = String::with_capacity(inside.len());
    let mut chars = inside.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let escaped = chars.next();
        let mut code = |digits: usize| {
            let text = chars.as_str().get(..digits)?;
            let code = u32::from_str_radix(text, 16).ok()?;
            chars = chars.as_str()[digits..].chars();
            Some(code)
        };
        let found = match escaped {
            Some('n') => Some('\n'),
            Some('t') => Some('\t'),
            Some('r') => Some('\r'),
            Some('b') => Some('\u{8}'),
            Some('f') => Some('\u{c}'),
            Some('v') => Some('\u{b}'),
            Some('0') => Some('\0'),
            // Un salto de línea escapado no cuenta.
            Some('\n') => continue,
            Some('x') => code(2).and_then(char::from_u32),
            Some('u') => match code(4) {
                // Dos mitades forman un solo carácter.
                Some(high @ 0xd800..0xdc00) => {
                    let rest = chars.as_str().strip_prefix("\\u");
                    let low = rest.and_then(|rest| rest.get(..4));
                    let low = low.and_then(|low| u32::from_str_radix(low, 16).ok());
                    match low {
                        Some(low @ 0xdc00..0xe000) => {
                            chars = chars.as_str()[6..].chars();
                            char::from_u32(0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00))
                        }
                        _ => None,
                    }
                }
                code => code.and_then(char::from_u32),
            },
            other => other,
        };
        match found {
            Some(found) => out.push(found),
            None => {
                let message = "Hay un carácter mal escrito detrás de una barra inversa.";
                return Err(Problem::new(token.range.clone(), message));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(text: &str) -> std::result::Result<Value, String> {
        let source = format!("db.a.find({text})");
        let statement = parse(&source).map_err(|problem| problem.message)?;
        let Order::Calls { mut calls, .. } = statement.order else {
            panic!("no es una llamada");
        };
        Ok(calls.remove(0).arguments.remove(0).value)
    }

    fn fails_at(text: &str) -> &str {
        &text[parse(text).unwrap_err().range]
    }

    #[test]
    fn numbers_choose_their_type() {
        for (text, expected) in [
            ("1", Value::Int(1)),
            ("-2147483648", Value::Int(i32::MIN)),
            ("2147483648", Value::Long(2_147_483_648)),
            ("-9223372036854775808", Value::Long(i64::MIN)),
            ("1.0", Value::Double(1.)),
            ("-.5", Value::Double(-0.5)),
            ("1e3", Value::Double(1000.)),
            ("0x10", Value::Int(16)),
            ("1_000", Value::Int(1000)),
            ("-Infinity", Value::Double(f64::NEG_INFINITY)),
            ("NumberLong('5')", Value::Long(5)),
            ("NumberInt(5)", Value::Int(5)),
            ("NumberDecimal('0.10')", Value::Decimal("0.10".into())),
        ] {
            assert_eq!(value(text), Ok(expected), "{text}");
        }
        for text in ["12abc", "1n", "NumberDecimal(0.1)", "NumberInt(3000000000)"] {
            assert!(value(text).is_err(), "{text}");
        }
    }

    #[test]
    fn special_values_are_read() {
        let id = value("ObjectId('65a1b2c3d4e5f60718293a4b')").unwrap();
        assert!(matches!(id, Value::ObjectId([0x65, .., 0x4b])));
        assert_eq!(value("ISODate('1970-01-02')"), Ok(Value::Date(86_400_000)));
        assert_eq!(value("new Date(5)"), Ok(Value::Date(5)));
        assert!(matches!(value("new Date()"), Ok(Value::Date(1..))));
        let regex = |pattern: &str, options: &str| Value::Regex {
            pattern: pattern.into(),
            options: options.into(),
        };
        assert_eq!(value(r"/a\/b\d/mi"), Ok(regex(r"a/b\d", "im")));
        assert_eq!(value("RegExp('^a', 'i')"), Ok(regex("^a", "i")));
        let bytes = Value::Binary {
            subtype: 0,
            bytes: b"hola".to_vec(),
        };
        assert_eq!(value("BinData(0, 'aG9sYQ==')"), Ok(bytes));
        assert_eq!(value("MinKey"), Ok(Value::MinKey));
        assert_eq!(value("MaxKey()"), Ok(Value::MaxKey));
        for text in [
            "ObjectId('65')",
            "ISODate('ayer')",
            "/a/g",
            "BinData(0, 'a')",
        ] {
            assert!(value(text).is_err(), "{text}");
        }
    }

    #[test]
    fn texts_undo_their_escapes() {
        let text = |text: &str| Ok(Value::Text(text.into()));
        assert_eq!(value(r#""a\"b\n\u00f1\x41""#), text("a\"b\nñA"));
        assert_eq!(value(r"'\ud83d\ude00'"), text("😀"));
        assert_eq!(value("`dos\nlíneas`"), text("dos\nlíneas"));
        assert!(value(r"'\ud83d'").is_err());
        assert!(value("`${a}`").is_err());
    }

    #[test]
    fn documents_keep_their_order() {
        let found = value("{ z: 1, 'a.b': [1, 2,], $c: {}, /* d */ }").unwrap();
        let fields = found.as_document().unwrap();
        let names: Vec<_> = fields.iter().map(|(key, _)| key.text.as_str()).collect();
        assert_eq!(names, ["z", "a.b", "$c"]);
    }

    #[test]
    fn a_collection_can_be_named_in_several_ways() {
        for text in [
            "db.ventas.find()",
            "db['ventas'].find()",
            "db.getCollection('ventas').find()",
        ] {
            let Order::Calls { collection, .. } = parse(text).unwrap().order else {
                panic!("{text}");
            };
            assert_eq!(collection.unwrap().text, "ventas", "{text}");
        }
        let text = "db.getSiblingDB(\"otra\").a.b.find().sort({ x: 1 });";
        let Order::Calls {
            database,
            collection,
            calls,
        } = parse(text).unwrap().order
        else {
            panic!();
        };
        assert_eq!(database.unwrap().text, "otra");
        assert_eq!(collection.unwrap().text, "a.b");
        assert_eq!(calls.len(), 2);
        let Order::Use(name) = parse("use mi-base").unwrap().order else {
            panic!();
        };
        assert_eq!(name.text, "mi-base");
    }

    #[test]
    fn errors_say_where_they_are() {
        for (text, expected) in [
            ("db.a.find({ x: })", "}"),
            ("db.a.find({ x: activo })", "activo"),
            ("db.a.find({ x: 1 y: 2 })", "y"),
            ("db.a.find({ a.b: 1 })", "a"),
            ("db.a.find({ x: 'a })", "'a })"),
            ("db.a.find({ x: 1 + 1 })", "+"),
            ("db.a.find({ x: Dat() })", "Dat"),
            ("const a = 1", "const"),
            ("select 1", "select"),
            ("db.a.find() db.b.find()", "db"),
            ("db.ventas", "ventas"),
            ("db.a.find({", ""),
            ("", ""),
        ] {
            assert_eq!(fails_at(text), expected, "{text}");
        }
    }

    #[test]
    fn many_levels_do_not_exhaust_the_stack() {
        let text = format!("db.a.find({})", "[".repeat(100_000));
        assert!(parse(&text).is_err());
    }
}
