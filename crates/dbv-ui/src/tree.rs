//! Documentos y listas como un árbol que se abre y se cierra.

use std::{collections::HashSet, ops::Range, rc::Rc};

use dbv_core::{page::ValueRef, value::Value};

use crate::preview::preview;

/// Un valor más pequeño se abre entero.
const SMALL: usize = 60;

/// Posiciones desde la raíz. La raíz no se dibuja.
pub type Path = Rc<[usize]>;

pub struct Tree {
    root: Value,
    open: HashSet<Path>,
    /// Lo que está a la vista, en orden.
    shown: Vec<Path>,
}

pub struct Row {
    pub path: Path,
    /// Nombre del campo o posición en la lista.
    pub name: String,
    pub text: String,
    /// El tipo, si el texto no lo deja claro.
    pub kind: Option<String>,
    /// Si está abierto. `None` si no tiene nada dentro.
    pub open: Option<bool>,
}

impl Tree {
    /// `None` si el valor no tiene partes.
    pub fn new(value: ValueRef<'_>) -> Option<Self> {
        let ValueRef::Other(root) = value else {
            return None;
        };
        (size(root) > 0).then(|| {
            let mut tree = Self {
                root: root.clone(),
                open: HashSet::new(),
                shown: Vec::new(),
            };
            if fits(root, &mut { SMALL }) {
                open_all(root, &mut Vec::new(), &mut tree.open);
            }
            tree.arrange();
            tree
        })
    }

    pub fn len(&self) -> usize {
        self.shown.len()
    }

    pub fn toggle(&mut self, path: &Path) {
        if !self.open.remove(path) {
            self.open.insert(path.clone());
        }
        self.arrange();
    }

    pub fn rows(&self, range: Range<usize>) -> Vec<Row> {
        let paths = self.shown.get(range).unwrap_or_default();
        paths.iter().filter_map(|path| self.row(path)).collect()
    }

    fn row(&self, path: &Path) -> Option<Row> {
        let (last, above) = path.split_last()?;
        let parent = above
            .iter()
            .try_fold(&self.root, |value, index| child(value, *index))?;
        let name = match parent {
            Value::Document(fields) => fields.get(*last)?.0.clone(),
            _ => last.to_string(),
        };
        let value = child(parent, *last)?;
        let text = preview(ValueRef::Other(value)).unwrap_or_default();
        Some(Row {
            path: path.clone(),
            name,
            text: match value {
                // Para no confundir el texto «1» con el número.
                Value::Text(_) => format!("\"{text}\""),
                _ => text,
            },
            kind: match value {
                Value::Native { type_name, .. } => Some(type_name.clone()),
                Value::List(items) if !items.is_empty() => Some(items.len().to_string()),
                _ => None,
            },
            open: (size(value) > 0).then(|| self.open.contains(path)),
        })
    }

    fn arrange(&mut self) {
        let mut shown = Vec::new();
        self.visit(&self.root, &mut Vec::new(), &mut shown);
        self.shown = shown;
    }

    fn visit(&self, value: &Value, path: &mut Vec<usize>, shown: &mut Vec<Path>) {
        for index in 0..size(value) {
            path.push(index);
            let place = Path::from(path.as_slice());
            let open = self.open.contains(&place);
            shown.push(place);
            if open && let Some(inside) = child(value, index) {
                self.visit(inside, path, shown);
            }
            path.pop();
        }
    }
}

fn size(value: &Value) -> usize {
    match value {
        Value::Document(fields) => fields.len(),
        Value::List(items) => items.len(),
        _ => 0,
    }
}

fn child(value: &Value, index: usize) -> Option<&Value> {
    match value {
        Value::Document(fields) => fields.get(index).map(|(_, value)| value),
        Value::List(items) => items.get(index),
        _ => None,
    }
}

/// Si todas sus partes caben en `left`. Deja de contar en cuanto no caben.
fn fits(value: &Value, left: &mut usize) -> bool {
    let inside = (0..size(value)).filter_map(|index| child(value, index));
    for value in inside {
        if *left == 0 {
            return false;
        }
        *left -= 1;
        if !fits(value, left) {
            return false;
        }
    }
    true
}

fn open_all(value: &Value, path: &mut Vec<usize>, open: &mut HashSet<Path>) {
    for index in 0..size(value) {
        if let Some(inside) = child(value, index).filter(|inside| size(inside) > 0) {
            path.push(index);
            open.insert(Path::from(path.as_slice()));
            open_all(inside, path, open);
            path.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(fields: &[(&str, Value)]) -> Value {
        let fields = fields.iter().cloned();
        Value::Document(fields.map(|(name, value)| (name.into(), value)).collect())
    }

    fn names(tree: &Tree) -> Vec<String> {
        let rows = tree.rows(0..tree.len());
        rows.into_iter().map(|row| row.name).collect()
    }

    #[test]
    fn a_small_value_is_open_and_can_be_closed() {
        let address = document(&[("city", Value::Text("León".into()))]);
        let value = document(&[
            ("address", address),
            ("tags", Value::List(vec![Value::Int(1), Value::Null])),
            ("empty", Value::List(vec![])),
        ]);
        let mut tree = Tree::new(ValueRef::Other(&value)).unwrap();
        assert_eq!(names(&tree), ["address", "city", "tags", "0", "1", "empty"]);
        let rows = tree.rows(0..6);
        assert_eq!(rows[1].text, "\"León\"");
        assert_eq!((rows[2].open, rows[5].open), (Some(true), None));
        tree.toggle(&rows[0].path);
        assert_eq!(names(&tree), ["address", "tags", "0", "1", "empty"]);
        assert_eq!(tree.rows(0..1)[0].open, Some(false));
    }

    #[test]
    fn a_large_value_starts_closed() {
        let many = Value::List((0..100).map(Value::Int).collect());
        let value = document(&[("many", many)]);
        let mut tree = Tree::new(ValueRef::Other(&value)).unwrap();
        assert_eq!(tree.len(), 1);
        let path = tree.rows(0..1)[0].path.clone();
        tree.toggle(&path);
        assert_eq!(tree.len(), 101);
    }

    #[test]
    fn what_has_no_parts_is_not_a_tree() {
        assert!(Tree::new(ValueRef::Text("{}")).is_none());
        assert!(Tree::new(ValueRef::Other(&Value::List(vec![]))).is_none());
    }
}
