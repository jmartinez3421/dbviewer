//! Lo necesario para cambiar filas desde un resultado.

use std::fmt::Write as _;

use dbv_core::{
    connector::{DbResult, Session as _},
    edit::{ChangeSql, Table, TableColumn},
    error::{DbError, ErrorKind},
    value::{LogicalType, Value},
};

use crate::{
    session::{MySession, quote},
    values,
};

pub(crate) struct MyChanges;

impl ChangeSql for MyChanges {
    fn name(&self, name: &str) -> String {
        quote(name)
    }

    /// Solo vale si la barra inversa escapa, que es lo que comprueba [`table`].
    fn text(&self, text: &str) -> String {
        format!("'{}'", text.replace('\\', r"\\").replace('\'', "''"))
    }

    fn bytes(&self, bytes: &[u8]) -> String {
        let mut text = String::from("x'");
        for byte in bytes {
            let _ = write!(text, "{byte:02x}");
        }
        text + "'"
    }

    fn has_special_numbers(&self) -> bool {
        false
    }

    fn keeps(&self, column: &TableColumn, value: &Value, key: bool) -> Option<String> {
        let name = quote(&column.name);
        // Sin esto, «a» y «A» serían iguales. En la clave son el mismo valor.
        let exact = if key { "" } else { " collate utf8mb4_bin" };
        Some(match value {
            Value::Bool(value) => format!("{name} = {value}"),
            Value::Int(value) => format!("{name} = {value}"),
            Value::UInt(value) => format!("{name} = {value}"),
            // MySQL guarda más cifras de las que enseña.
            Value::Float(value) if column.native_type.starts_with("float") => {
                format!("abs({name} - {value:?}) <= abs({value:?}) * 1e-5")
            }
            Value::Float(value) => format!("{name} = {value:?}"),
            Value::Decimal(text) => format!("{name} = {text}"),
            Value::Temporal { text, .. } => format!("{name} = {}", self.text(text)),
            Value::Text(text) => format!("{name} = {}{exact}", self.text(text)),
            Value::Json(text) => {
                let text = self.text(text);
                format!("cast({name} as char) = {text} collate utf8mb4_bin")
            }
            Value::Bytes(bytes) if column.logical_type == LogicalType::Bytes => {
                format!("{name} = {}", self.bytes(bytes))
            }
            _ => return None,
        })
    }

    fn defaults(&self) -> &'static str {
        "() values ()"
    }
}

pub(crate) async fn table(session: &mut MySession, origin: &[String]) -> DbResult<Table> {
    let found = session.rows(RELATION, origin.to_vec()).await?;
    let problem = match found.first().map(|row| row.each_ref().map(String::as_str)) {
        None => "No se encuentra la tabla.",
        Some([kind, ..]) if kind != "BASE TABLE" => "Es una vista: cambia los datos en sus tablas.",
        Some([_, transactions, _]) if transactions != "YES" => {
            "El motor de esta tabla no admite transacciones, así que un error dejaría los \
             cambios a medias."
        }
        Some([.., mode]) if mode.contains("NO_BACKSLASH_ESCAPES") => {
            "No se admite el modo NO_BACKSLASH_ESCAPES de este servidor."
        }
        Some(_) => "",
    };
    if !problem.is_empty() {
        return Err(DbError::new(
            ErrorKind::Unsupported,
            problem,
            session.state(),
        ));
    }
    let rows = session.rows(COLUMNS, origin.to_vec()).await?;
    let columns: Vec<_> = rows
        .into_iter()
        .map(|[name, native_type, details]| {
            let mut details = details.split(' ');
            let logical_type = values::logical_type(details.next().unwrap_or_default());
            let spatial = ["geometry", "vector"]
                .iter()
                .any(|other| native_type.starts_with(other));
            TableColumn {
                id: name.clone(),
                name,
                nullable: details.next() == Some("YES"),
                writable: details.next() == Some("0")
                    && !spatial
                    && logical_type != LogicalType::Unknown,
                logical_type: match spatial {
                    true => LogicalType::Unknown,
                    false => logical_type,
                },
                native_type,
                numbered: false,
            }
        })
        .collect();
    let mut keys: Vec<(String, Option<Vec<usize>>)> = Vec::new();
    for [index, column, _] in session.rows(UNIQUE, origin.to_vec()).await? {
        // Una expresión no es ninguna columna y llega vacía.
        let place = columns.iter().position(|found| found.name == column);
        let place = place.filter(|place| !columns[*place].nullable);
        match keys.last_mut().filter(|(name, _)| *name == index) {
            Some((_, key)) => {
                *key = key.take().zip(place).map(|(mut key, place)| {
                    key.push(place);
                    key
                });
            }
            None => keys.push((index, place.map(|place| vec![place]))),
        }
    }
    Ok(Table {
        path: origin.to_vec(),
        columns,
        keys: keys.into_iter().filter_map(|(_, key)| key).collect(),
    })
}

const RELATION: &str = "\
select cast(t.table_type as char), coalesce(e.transactions, 'NO'), cast(@@sql_mode as char)
from information_schema.tables t
left join information_schema.engines e on e.engine = t.engine
where t.table_schema = ? and t.table_name = ?";

const COLUMNS: &str = "\
select column_name, cast(column_type as char),
  concat(data_type, ' ', is_nullable, ' ', coalesce(generation_expression, '') <> '')
from information_schema.columns
where table_schema = ? and table_name = ?
order by ordinal_position";

const UNIQUE: &str = "\
select cast(index_name as char), coalesce(column_name, ''), ''
from information_schema.statistics
where table_schema = ? and table_name = ? and non_unique = 0
order by index_name <> 'PRIMARY', index_name, seq_in_index";
