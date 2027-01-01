//! Texto corto de una celda.

use std::fmt::{self, Write};

use dbv_core::{page::ValueRef, value::Value};

/// Una celda solo muestra el principio: maquetar textos largos es lo más caro
/// de dibujar la tabla.
const MAX_CHARS: usize = 64;

/// `None` es un nulo.
pub fn preview(value: ValueRef<'_>) -> Option<String> {
    let mut out = Short {
        text: String::new(),
        left: MAX_CHARS,
    };
    // El único error posible es haber llegado al máximo.
    let _ = match value {
        ValueRef::Null => return None,
        // En blanco, para distinguirlo de un nulo.
        ValueRef::Missing => Ok(()),
        ValueRef::Bool(v) => write!(out, "{v}"),
        ValueRef::Int(v) => write!(out, "{v}"),
        ValueRef::UInt(v) => write!(out, "{v}"),
        ValueRef::Float(v) => write!(out, "{v}"),
        ValueRef::Decimal(v) | ValueRef::Text(v) => out.write_str(v),
        ValueRef::Other(v) => nested(v, &mut out),
    };
    Some(out.text)
}

/// Deja de escribir al llegar al máximo, sin recorrer el resto del valor.
struct Short {
    text: String,
    left: usize,
}

impl Write for Short {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            if self.left == 0 {
                self.text.push('…');
                return Err(fmt::Error);
            }
            self.left -= 1;
            self.text.push(if c.is_control() { ' ' } else { c });
        }
        Ok(())
    }
}

fn nested(value: &Value, out: &mut Short) -> fmt::Result {
    match value {
        Value::Null => out.write_str("NULL"),
        Value::Missing => Ok(()),
        Value::Bool(v) => write!(out, "{v}"),
        Value::Int(v) => write!(out, "{v}"),
        Value::UInt(v) => write!(out, "{v}"),
        Value::Float(v) => write!(out, "{v}"),
        Value::Decimal(v) | Value::Text(v) | Value::Json(v) => out.write_str(v),
        Value::Temporal { text, .. } | Value::Native { text, .. } => out.write_str(text),
        Value::Large { preview, .. } => write!(out, "{preview}…"),
        Value::Bytes(bytes) => {
            out.write_str("0x")?;
            bytes.iter().try_for_each(|byte| write!(out, "{byte:02x}"))
        }
        Value::List(items) => {
            out.write_str("[")?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.write_str(", ")?;
                }
                nested(item, out)?;
            }
            out.write_str("]")
        }
        Value::Document(fields) => {
            out.write_str("{")?;
            for (index, (name, value)) in fields.iter().enumerate() {
                if index > 0 {
                    out.write_str(", ")?;
                }
                write!(out, "{name}: ")?;
                nested(value, out)?;
            }
            out.write_str("}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other(value: Value) -> String {
        preview(ValueRef::Other(&value)).unwrap()
    }

    #[test]
    fn nulls_differ_from_the_text() {
        assert_eq!(preview(ValueRef::Null), None);
        assert_eq!(preview(ValueRef::Text("NULL")), Some("NULL".into()));
    }

    #[test]
    fn long_texts_are_cut_by_characters() {
        let long = "ñ".repeat(10_000);
        let text = preview(ValueRef::Text(&long)).unwrap();
        assert_eq!(text, format!("{}…", "ñ".repeat(MAX_CHARS)));
        let exact = "ñ".repeat(MAX_CHARS);
        assert_eq!(preview(ValueRef::Text(&exact)), Some(exact));
    }

    #[test]
    fn a_cell_has_a_single_line() {
        assert_eq!(preview(ValueRef::Text("a\nb\tc")), Some("a b c".into()));
    }

    #[test]
    fn documents_keep_their_order() {
        let tags = Value::List(vec![Value::Int(1), Value::Null]);
        let document = Value::Document(vec![("z".into(), tags), ("a".into(), Value::Bool(true))]);
        assert_eq!(other(document), "{z: [1, NULL], a: true}");
        assert_eq!(other(Value::Bytes(vec![0, 255])), "0x00ff");
    }
}
