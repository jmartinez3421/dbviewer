//! Las órdenes que se conocen.

pub(crate) use crate::table::COMMANDS;

/// Con qué clase de valor trabaja una orden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    String,
    Hash,
    List,
    Set,
    SortedSet,
    Stream,
    Json,
    /// Con cualquiera, o con ninguno.
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct Command {
    /// En mayúsculas. Puede tener dos palabras, como `CONFIG GET`.
    pub name: &'static str,
    pub arguments: &'static str,
    pub family: Family,
    pub writes: bool,
    /// Posición de la primera clave, contando la orden como cero. Cero si no tiene, o si
    /// depende de lo demás.
    pub(crate) key: usize,
    /// Palabras que necesita, contando la orden. En negativo, las mínimas.
    pub(crate) arity: i32,
}

impl Command {
    pub(crate) const fn new(
        name: &'static str,
        arguments: &'static str,
        family: Family,
        writes: bool,
        key: usize,
        arity: i32,
    ) -> Self {
        Self {
            name,
            arguments,
            family,
            writes,
            key,
            arity,
        }
    }

    /// Cuántas palabras tiene su nombre.
    pub fn words(&self) -> usize {
        self.name.split(' ').count()
    }

    /// El principio de sus argumentos, que en alguna orden ocupan varias pantallas.
    pub fn usage(&self) -> &'static str {
        const LONGEST: usize = 200;
        let Some(start) = self.arguments.get(..LONGEST) else {
            return self.arguments;
        };
        &self.arguments[..start.rfind(' ').unwrap_or(LONGEST)]
    }

    /// Lo que va en cada sitio, mientras siempre sea lo mismo.
    pub(crate) fn places(&self) -> impl Iterator<Item = &'static str> {
        let fixed = self.arguments.split(" [").next().unwrap_or_default();
        let fixed = fixed.split(' ');
        fixed.filter(|word| !word.is_empty() && !self.arguments.starts_with('['))
    }

    /// Palabras fijas que admite, como `NX`.
    pub fn options(&self) -> Vec<&'static str> {
        let between = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        let fixed = |word: &&str| {
            word.len() > 1 && !word.contains(|c: char| c.is_ascii_lowercase()) && !is_number(word)
        };
        let mut found: Vec<_> = self.arguments.split(between).filter(fixed).collect();
        found.sort_unstable();
        found.dedup();
        found
    }
}

/// Todas, por orden alfabético. Las que tienen subórdenes salen una vez por cada una.
pub fn all() -> &'static [Command] {
    COMMANDS
}

/// La orden que forman las primeras palabras.
pub fn find(words: &[impl AsRef<[u8]>]) -> Option<&'static Command> {
    let text = |at: usize| {
        let word = std::str::from_utf8(words.get(at)?.as_ref()).ok()?;
        Some(word.to_ascii_uppercase())
    };
    let first = text(0)?;
    let named = |name: &str| COMMANDS.iter().find(|command| command.name == name);
    let second = text(1).and_then(|second| named(&format!("{first} {second}")));
    second.or_else(|| named(&first))
}

/// Las subórdenes de una orden.
pub fn parts(word: &str) -> impl Iterator<Item = &'static str> {
    let prefix = format!("{} ", word.to_ascii_uppercase());
    COMMANDS
        .iter()
        .filter_map(move |command| command.name.strip_prefix(&prefix))
}

fn is_number(word: &str) -> bool {
    word.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_are_found_by_their_words() {
        assert_eq!(find(&["hset", "a"]).unwrap().family, Family::Hash);
        assert_eq!(find(&["config", "get", "x"]).unwrap().name, "CONFIG GET");
        assert!(find(&["config", "nada"]).is_none());
        assert!(find(&["hola"]).is_none());
        assert!(parts("client").any(|part| part == "LIST"));
        assert_eq!(parts("get").next(), None);
        let places = |name| find(&[name]).unwrap().places().collect::<Vec<_>>();
        assert_eq!(places("hset"), ["key", "field", "value"]);
        assert_eq!(places("ping"), Vec::<&str>::new());
        let options = find(&["zadd"]).unwrap().options();
        assert_eq!(options, ["CH", "GT", "INCR", "LT", "NX", "XX"]);
    }
}
