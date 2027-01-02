//! El protocolo de Redis, en sus versiones 2 y 3.

use std::io;

/// Listas dentro de listas que se admiten. Ninguna respuesta normal se acerca.
const MAX_DEPTH: usize = 128;

/// Una cabecera más larga no es de Redis.
const MAX_LINE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    Nil,
    /// `OK` y similares.
    Status(String),
    Error(String),
    Int(i64),
    Double(f64),
    Bool(bool),
    /// Un entero que no cabe en 64 bits.
    Big(String),
    Bulk(Vec<u8>),
    List(Vec<Reply>),
    Map(Vec<(Reply, Reply)>),
    /// Un mensaje que el servidor envía sin que se le pida.
    Push(Vec<Reply>),
}

impl Reply {
    /// Lo que dice, como bytes. `None` si es nulo o una lista.
    pub(crate) fn bytes(&self) -> Option<Vec<u8>> {
        Some(match self {
            Self::Status(text) | Self::Big(text) => text.clone().into_bytes(),
            Self::Bulk(bytes) => bytes.clone(),
            Self::Int(number) => number.to_string().into_bytes(),
            Self::Double(number) => number.to_string().into_bytes(),
            Self::Bool(value) => i32::from(*value).to_string().into_bytes(),
            Self::Nil | Self::Error(_) | Self::List(_) | Self::Map(_) | Self::Push(_) => {
                return None;
            }
        })
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes().unwrap_or_default()).into_owned()
    }

    pub(crate) fn int(&self) -> Option<i64> {
        match self {
            Self::Int(number) => Some(*number),
            other => other.text().parse().ok(),
        }
    }

    /// Los elementos de una lista, o nada.
    pub(crate) fn items(self) -> Vec<Reply> {
        match self {
            Self::List(items) | Self::Push(items) => items,
            Self::Map(pairs) => pairs.into_iter().flat_map(|(a, b)| [a, b]).collect(),
            _ => Vec::new(),
        }
    }

    /// Parejas, también si llegan seguidas en una lista.
    pub(crate) fn pairs(self) -> Vec<(Reply, Reply)> {
        match self {
            Self::Map(pairs) => pairs,
            other => {
                let mut items = other.items().into_iter();
                let mut pairs = Vec::new();
                while let Some(first) = items.next() {
                    // La versión 3 agrupa cada pareja en su propia lista.
                    match first {
                        Self::List(pair) if pair.len() == 2 => {
                            let mut pair = pair.into_iter();
                            pairs.extend(pair.next().zip(pair.next()));
                        }
                        first => pairs.extend(items.next().map(|second| (first, second))),
                    }
                }
                pairs
            }
        }
    }
}

/// Cómo empieza una respuesta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Head {
    /// Una lista con tantos elementos.
    List(usize),
    /// Tantas parejas.
    Map(usize),
    Push,
    /// Algo sin elementos, o que no se puede leer por partes.
    Whole,
}

struct Line<'a> {
    kind: u8,
    text: &'a str,
    /// Dónde acaba, con su salto de línea.
    end: usize,
}

fn broken() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "El servidor ha enviado algo que no es de Redis.",
    )
}

fn line(buffer: &[u8], at: usize) -> io::Result<Option<Line<'_>>> {
    let rest = &buffer[at.min(buffer.len())..];
    let Some(end) = rest.windows(2).position(|pair| pair == b"\r\n") else {
        // Los errores y los estados son cortos: esto evita acumular sin fin.
        return match rest.len() > MAX_LINE {
            true => Err(broken()),
            false => Ok(None),
        };
    };
    let (kind, text) = rest[..end].split_first().ok_or_else(broken)?;
    let text = match std::str::from_utf8(text) {
        Ok(text) => text,
        // Un mensaje puede repetir bytes de quien lo provocó.
        Err(error) => std::str::from_utf8(&text[..error.valid_up_to()]).unwrap_or_default(),
    };
    Ok(Some(Line {
        kind: *kind,
        text,
        end: at + end + 2,
    }))
}

/// Lo que mide algo, o `None` si es nulo.
fn length(text: &str) -> io::Result<Option<usize>> {
    match text {
        "-1" => Ok(None),
        text => text.parse().map(Some).map_err(|_| broken()),
    }
}

/// Mira el principio de una respuesta sin consumirlo. Devuelve también lo que ocupa.
pub(crate) fn head(buffer: &[u8]) -> io::Result<Option<(Head, usize)>> {
    let Some(line) = line(buffer, 0)? else {
        return Ok(None);
    };
    let head = match (line.kind, length(line.text)) {
        (b'*' | b'~', Ok(Some(count))) => Head::List(count),
        (b'%', Ok(Some(count))) => Head::Map(count),
        (b'>', _) => Head::Push,
        _ => Head::Whole,
    };
    Ok(Some((head, line.end)))
}

/// Busca dónde acaba una respuesta. Recuerda lo que ya miró.
#[derive(Debug)]
pub(crate) struct Scanner {
    at: usize,
    /// Valores que faltan.
    missing: usize,
}

impl Default for Scanner {
    fn default() -> Self {
        Self { at: 0, missing: 1 }
    }
}

impl Scanner {
    /// Lo que ocupa la respuesta, si ya está entera.
    pub(crate) fn scan(&mut self, buffer: &[u8]) -> io::Result<Option<usize>> {
        while self.missing > 0 {
            let Some(line) = line(buffer, self.at)? else {
                return Ok(None);
            };
            let inside = |count: Option<usize>| {
                // Ni con listas vacías puede haber más de los que caben en un `usize`.
                count.unwrap_or(0).checked_mul(2).ok_or_else(broken)
            };
            let (end, more) = match line.kind {
                b'$' | b'=' | b'!' => match length(line.text)? {
                    None => (line.end, 0),
                    Some(size) => {
                        let end = line
                            .end
                            .checked_add(size)
                            .and_then(|end| end.checked_add(2));
                        let end = end.ok_or_else(broken)?;
                        if buffer.len() < end {
                            return Ok(None);
                        }
                        (end, 0)
                    }
                },
                b'*' | b'~' | b'>' => (line.end, inside(length(line.text)?)? / 2),
                b'%' => (line.end, inside(length(line.text)?)?),
                // Unos atributos van delante del valor, que aún falta.
                b'|' => (line.end, inside(length(line.text)?)? + 1),
                b'+' | b'-' | b':' | b'_' | b',' | b'#' | b'(' => (line.end, 0),
                _ => return Err(broken()),
            };
            self.at = end;
            let left = self.missing - 1;
            self.missing = left.checked_add(more).ok_or_else(broken)?;
        }
        Ok(Some(self.at))
    }
}

/// Lee una respuesta que está entera.
pub(crate) fn parse(buffer: &[u8]) -> io::Result<Reply> {
    Parser { buffer, at: 0 }.reply(0)
}

struct Parser<'a> {
    buffer: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn reply(&mut self, depth: usize) -> io::Result<Reply> {
        if depth > MAX_DEPTH {
            return Err(broken());
        }
        let line = line(self.buffer, self.at)?.ok_or_else(broken)?;
        self.at = line.end;
        let text = || line.text.to_owned();
        Ok(match line.kind {
            b'+' => Reply::Status(text()),
            b'-' => Reply::Error(text()),
            b':' => Reply::Int(line.text.parse().map_err(|_| broken())?),
            b'(' => Reply::Big(text()),
            b'_' => Reply::Nil,
            b'#' => Reply::Bool(line.text == "t"),
            b',' => Reply::Double(double(line.text)?),
            b'$' | b'=' | b'!' => {
                let Some(size) = length(line.text)? else {
                    return Ok(Reply::Nil);
                };
                let bytes = self.buffer.get(self.at..self.at + size);
                let bytes = bytes.ok_or_else(broken)?;
                self.at += size + 2;
                match line.kind {
                    b'!' => Reply::Error(String::from_utf8_lossy(bytes).into_owned()),
                    // Delante va el formato, como `txt:`.
                    b'=' => Reply::Bulk(bytes.get(4..).unwrap_or_default().to_vec()),
                    _ => Reply::Bulk(bytes.to_vec()),
                }
            }
            b'*' | b'~' | b'>' => {
                let Some(count) = length(line.text)? else {
                    return Ok(Reply::Nil);
                };
                let items = (0..count).map(|_| self.reply(depth + 1));
                let items = items.collect::<io::Result<_>>()?;
                match line.kind {
                    b'>' => Reply::Push(items),
                    _ => Reply::List(items),
                }
            }
            b'%' => {
                let count = length(line.text)?.unwrap_or(0);
                let pairs =
                    (0..count).map(|_| Ok((self.reply(depth + 1)?, self.reply(depth + 1)?)));
                Reply::Map(pairs.collect::<io::Result<_>>()?)
            }
            b'|' => {
                for _ in 0..length(line.text)?.unwrap_or(0) * 2 {
                    self.reply(depth + 1)?;
                }
                self.reply(depth + 1)?
            }
            _ => return Err(broken()),
        })
    }
}

fn double(text: &str) -> io::Result<f64> {
    match text {
        "inf" => Ok(f64::INFINITY),
        "-inf" => Ok(f64::NEG_INFINITY),
        text if text.contains("nan") => Ok(f64::NAN),
        text => text.parse().map_err(|_| broken()),
    }
}

/// Escribe una orden como la espera el servidor.
pub(crate) fn encode(words: &[impl AsRef<[u8]>], out: &mut Vec<u8>) {
    out.extend(format!("*{}\r\n", words.len()).bytes());
    for word in words {
        let word = word.as_ref();
        out.extend(format!("${}\r\n", word.len()).bytes());
        out.extend(word);
        out.extend(b"\r\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk(text: &str) -> Reply {
        Reply::Bulk(text.into())
    }

    #[test]
    fn replies_are_read_however_they_arrive() {
        let wire = b"%2\r\n$1\r\na\r\n*2\r\n:-3\r\n_\r\n+b\r\n|1\r\n+x\r\n+y\r\n,1.5\r\n";
        let expected = Reply::Map(vec![
            (bulk("a"), Reply::List(vec![Reply::Int(-3), Reply::Nil])),
            (Reply::Status("b".into()), Reply::Double(1.5)),
        ]);
        let mut scanner = Scanner::default();
        for end in 0..wire.len() {
            assert_eq!(scanner.scan(&wire[..end]).unwrap(), None);
        }
        assert_eq!(scanner.scan(wire).unwrap(), Some(wire.len()));
        assert_eq!(parse(wire).unwrap(), expected);
    }

    #[test]
    fn every_kind_is_understood() {
        let read = |wire: &str| parse(wire.as_bytes()).unwrap();
        assert_eq!(read("$-1\r\n"), Reply::Nil);
        assert_eq!(read("*-1\r\n"), Reply::Nil);
        assert_eq!(read("=6\r\ntxt:ab\r\n"), bulk("ab"));
        assert_eq!(read("!5\r\nERR x\r\n"), Reply::Error("ERR x".into()));
        assert_eq!(read(",-inf\r\n"), Reply::Double(f64::NEG_INFINITY));
        assert_eq!(read("#t\r\n"), Reply::Bool(true));
        assert_eq!(read("~1\r\n:1\r\n"), Reply::List(vec![Reply::Int(1)]));
        assert_eq!(head(b"*3\r\n").unwrap(), Some((Head::List(3), 4)));
        assert_eq!(head(b"*-1\r\n").unwrap(), Some((Head::Whole, 5)));
        assert_eq!(head(b"*3").unwrap(), None);
    }

    #[test]
    fn nonsense_is_an_error() {
        for wire in [
            "HTTP/1.1 400\r\n",
            "*x\r\n",
            "$99999999999999999999\r\n",
            "\r\n",
        ] {
            assert!(Scanner::default().scan(wire.as_bytes()).is_err(), "{wire}");
        }
        let deep = "*1\r\n".repeat(MAX_DEPTH + 5) + ":1\r\n";
        assert!(parse(deep.as_bytes()).is_err());
        let endless = vec![b'+'; MAX_LINE + 1];
        assert!(Scanner::default().scan(&endless).is_err());
    }

    #[test]
    fn pairs_have_the_same_shape_in_both_versions() {
        let flat = Reply::List(vec![bulk("a"), bulk("1")]);
        let nested = Reply::List(vec![Reply::List(vec![bulk("a"), bulk("1")])]);
        assert_eq!(flat.pairs(), nested.pairs());
    }
}
