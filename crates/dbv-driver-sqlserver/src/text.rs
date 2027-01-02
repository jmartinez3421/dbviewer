//! Cómo se escriben los nombres y los textos.

pub(crate) fn quote(identifier: &str) -> String {
    format!("[{}]", identifier.replace(']', "]]"))
}

pub(crate) fn path(names: &[String]) -> String {
    let names: Vec<_> = names.iter().map(|name| quote(name)).collect();
    names.join(".")
}

/// Un texto con cualquier carácter. Sin la `N`, los que no están en el juego de caracteres
/// de la base de datos se cambiarían por otros.
pub(crate) fn unicode(text: &str) -> String {
    let quoted = text.replace('\'', "''");
    // Una barra inversa al final de una línea no es texto: une esa línea con la siguiente.
    let broken = quoted
        .replace("\\\r\n", "\\'+N'\r\n")
        .replace("\\\n", "\\'+N'\n");
    match broken.len() == quoted.len() {
        true => format!("N'{quoted}'"),
        // Sin un trozo largo delante, la suma se cortaría en 4000 caracteres.
        false => format!("(cast(N'' as nvarchar(max))+N'{broken}')"),
    }
}

/// Como [`unicode`], pero sin la `N` si no hace falta: así una columna `varchar` usa su
/// índice.
pub(crate) fn text(text: &str) -> String {
    let quoted = unicode(text);
    match text.is_ascii() && quoted.starts_with('N') {
        true => quoted[1..].to_owned(),
        false => quoted,
    }
}

/// Las fechas con guiones dependen del idioma del usuario: en español, `datetime` lee
/// `2026-01-02` como el 1 de febrero. Sin guiones, no.
pub(crate) fn temporal(value: &str) -> String {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    let pattern = b"0000-00-00";
    let dated = bytes.len() >= pattern.len()
        && bytes
            .iter()
            .zip(pattern)
            .all(|(byte, pattern)| match pattern {
                b'0' => byte.is_ascii_digit(),
                other => byte == other,
            });
    if !dated {
        return text(value);
    }
    let (date, rest) = trimmed.split_at(pattern.len());
    let rest = rest.strip_prefix('T').map(|time| format!(" {time}"));
    let rest = rest.unwrap_or_else(|| trimmed[pattern.len()..].to_owned());
    text(&(date.replace('-', "") + &rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_texts_are_quoted() {
        assert_eq!(path(&["a]b".into(), "c d".into()]), "[a]]b].[c d]");
        assert_eq!(text("it's"), "'it''s'");
        assert_eq!(text("ñ"), "N'ñ'");
        assert_eq!(text(r"c:\a"), r"'c:\a'");
        assert_eq!(text("a\\\nb"), "(cast(N'' as nvarchar(max))+N'a\\'+N'\nb')");
    }

    #[test]
    fn dates_do_not_depend_on_the_language() {
        assert_eq!(temporal("2026-01-02"), "'20260102'");
        assert_eq!(temporal("2026-01-02T03:04:05"), "'20260102 03:04:05'");
        assert_eq!(
            temporal("2026-01-02 03:04 +01:00"),
            "'20260102 03:04 +01:00'"
        );
        assert_eq!(temporal("03:04:05"), "'03:04:05'");
        assert_eq!(temporal("2 de enero"), "'2 de enero'");
    }
}
