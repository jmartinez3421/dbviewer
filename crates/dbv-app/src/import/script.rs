//! Un script SQL leído de un archivo.

use std::{io::Read, ops::Range};

use dbv_core::capabilities::Syntax;
use dbv_sql::{
    effect::{danger, is_revertible},
    split::{statement_is, statements},
};

use super::Open;

/// Un script se guarda entero en memoria.
const MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Las sentencias de un archivo, todavía sin ejecutar.
#[derive(Debug)]
pub struct Script {
    text: String,
    statements: Vec<Range<usize>>,
    revertible: bool,
    destructive: usize,
}

impl Script {
    pub(crate) fn read(open: &Open, syntax: Syntax) -> Result<Self, String> {
        let problem = |error| format!("No se pudo leer el archivo: {error}");
        let mut bytes = Vec::new();
        let input = open().map_err(problem)?;
        let read = input.take(MAX_BYTES + 1).read_to_end(&mut bytes);
        if read.map_err(problem)? as u64 > MAX_BYTES {
            return Err("El archivo es demasiado grande: el máximo son 256 MB.".into());
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| "El archivo no está en UTF-8. Guárdalo con esa codificación.")?;
        Self::new(text, syntax)
    }

    fn new(mut text: String, syntax: Syntax) -> Result<Self, String> {
        if text.starts_with('\u{feff}') {
            text.remove(0);
        }
        if syntax.dollar_quotes {
            blank_restrict(&mut text);
        }
        let statements = statements(&text, &syntax);
        if statements.is_empty() {
            return Err("El archivo no tiene ninguna sentencia.".into());
        }
        let mut script = Self {
            text,
            statements,
            revertible: false,
            destructive: 0,
        };
        for index in 0..script.len() {
            let statement = script.statement(index);
            if syntax.dollar_quotes && needs_psql(statement, &syntax) {
                return Err(format!(
                    "Línea {}: el archivo usa órdenes de psql, como COPY … FROM stdin. Si es de \
                     pg_dump, vuelve a crearlo con la opción --inserts.",
                    script.line(index, 0)
                ));
            }
        }
        let texts = || (0..script.len()).map(|index| script.statement(index));
        let revertible = is_revertible(texts(), &syntax);
        let destructive = texts().filter(|text| danger(text, &syntax).is_some());
        script.destructive = destructive.count();
        script.revertible = revertible;
        Ok(script)
    }

    pub fn len(&self) -> usize {
        self.statements.len()
    }

    pub fn is_empty(&self) -> bool {
        self.statements.is_empty()
    }

    /// Se ejecuta entero o nada. Si no, abre o cierra sus propias transacciones, o el motor
    /// confirma por su cuenta algo de lo que hace.
    pub fn is_revertible(&self) -> bool {
        self.revertible
    }

    /// Sentencias que borran o cambian muchos datos de una vez.
    pub fn destructive(&self) -> usize {
        self.destructive
    }

    pub(crate) fn statement(&self, index: usize) -> &str {
        &self.text[self.statements[index].clone()]
    }

    /// Línea del archivo de una posición dentro de una sentencia.
    pub(crate) fn line(&self, index: usize, position: usize) -> usize {
        // Los comentarios de delante forman parte de ella.
        let end = self.statements[index].start + position;
        let before = self.text.as_bytes().get(..end).unwrap_or_default();
        before.iter().filter(|byte| **byte == b'\n').count() + 1
    }
}

/// pg_dump encierra lo que escribe entre `\restrict` y `\unrestrict`, con la misma clave,
/// para que psql no obedezca otras órdenes. Aquí no hay órdenes que obedecer.
fn blank_restrict(text: &mut String) {
    let key = |line: &str, order: &str| Some(line.trim_end().strip_prefix(order)?.to_owned());
    let opening = text.lines().find_map(|line| key(line, "\\restrict "));
    let Some(opening) = opening else { return };
    for order in ["\\restrict ", "\\unrestrict "] {
        let line = format!("{order}{opening}");
        *text = text.replacen(&line, &" ".repeat(line.len()), 1);
    }
}

/// Lo que solo entiende psql: sus órdenes y los datos que van detrás de una sentencia.
fn needs_psql(statement: &str, syntax: &Syntax) -> bool {
    if statement.starts_with('\\') {
        return true;
    }
    let head: String = statement.chars().take(10_000).collect();
    statement_is(&head, "copy", syntax) && head.to_ascii_lowercase().contains("stdin")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_is_understood() {
        let text = "--\n-- PostgreSQL database dump\n--\n\n\\restrict Ab1\n\nset a = 1;\n\
                    create table t (a int);\ninsert into t values (1);\n\\unrestrict Ab1\n";
        let script = Script::new(text.into(), Syntax::POSTGRES).unwrap();
        assert_eq!(script.len(), 3);
        assert!(script.is_revertible());
        assert_eq!(script.statement(2), "insert into t values (1)");
        assert_eq!(script.line(2, 0), 9);
    }

    #[test]
    fn what_needs_psql_is_rejected_before_running_anything() {
        let text = "create table t (a int);\n\n-- Datos\nCOPY public.t (a) FROM stdin;\n1\n\\.\n";
        let error = Script::new(text.into(), Syntax::POSTGRES).unwrap_err();
        assert!(error.contains("--inserts"), "{error}");
        assert!(Script::new("\\connect otra\nselect 1;".into(), Syntax::POSTGRES).is_err());
    }

    #[test]
    fn what_it_does_is_known() {
        let text = "drop table t; create table t (a int); delete from u where a = 1; begin; end";
        let script = Script::new(text.into(), Syntax::POSTGRES).unwrap();
        assert!(!script.is_revertible());
        assert_eq!(script.destructive(), 1);
        assert!(Script::new("-- nada\n".into(), Syntax::MYSQL).is_err());
    }
}
