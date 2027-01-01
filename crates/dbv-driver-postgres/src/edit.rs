//! Lo necesario para cambiar filas desde un resultado.

use std::fmt::Write as _;

use dbv_core::{
    connector::{DbResult, Session as _},
    edit::{ChangeSql, Table, TableColumn},
    error::{DbError, ErrorKind},
    value::Value,
};

use crate::session::{PgSession, logical_type, quote};

pub(crate) struct PgChanges;

impl ChangeSql for PgChanges {
    fn name(&self, name: &str) -> String {
        quote(name)
    }

    fn text(&self, text: &str) -> String {
        let quoted = text.replace('\'', "''");
        // Así no importa si `standard_conforming_strings` está desactivado.
        match quoted.contains('\\') {
            true => format!("E'{}'", quoted.replace('\\', r"\\")),
            false => format!("'{quoted}'"),
        }
    }

    fn bytes(&self, bytes: &[u8]) -> String {
        let mut text = String::from(r"\x");
        for byte in bytes {
            let _ = write!(text, "{byte:02x}");
        }
        self.text(&text)
    }

    fn has_special_numbers(&self) -> bool {
        true
    }

    fn keeps(&self, column: &TableColumn, value: &Value, key: bool) -> Option<String> {
        let name = quote(&column.name);
        Some(match value {
            Value::Null
            | Value::Missing
            | Value::List(_)
            | Value::Document(_)
            | Value::Large { .. } => return None,
            Value::Bool(value) => format!("{name} = {value}"),
            Value::Int(value) => format!("{name} = {value}"),
            Value::UInt(value) => format!("{name} = {value}"),
            Value::Float(value) => format!("{name} = {}", self.text(&format!("{value:?}"))),
            Value::Decimal(text) | Value::Text(text) | Value::Temporal { text, .. } => {
                format!("{name} = {}", self.text(text))
            }
            Value::Bytes(bytes) => format!("{name} = {}", self.bytes(bytes)),
            // Algunos de estos tipos no tienen igualdad, pero todos tienen texto. Los que
            // están en una clave sí la tienen.
            Value::Json(text) | Value::Native { text, .. } => {
                let cast = if key { "" } else { "::text" };
                format!("{name}{cast} = {}", self.text(text))
            }
        })
    }

    fn defaults(&self) -> &'static str {
        "default values"
    }

    fn overriding(&self) -> &'static str {
        "overriding system value "
    }
}

pub(crate) async fn table(session: &mut PgSession, origin: &[String]) -> DbResult<Table> {
    let oid = match origin {
        [oid] => oid.parse::<u32>().unwrap_or(0),
        [schema, table] => {
            let found = session.query(NAMED, &[schema, table]).await?;
            found.first().map_or(0, |row| row.get(0))
        }
        _ => 0,
    };
    let found = session.query(RELATION, &[&oid]).await?;
    let problem = match found.first().map(|row| row.get::<_, &str>(2)) {
        None => "No se encuentra la tabla.",
        Some("r" | "p") => "",
        Some("v" | "m") => "Es una vista: cambia los datos en sus tablas.",
        Some(_) => "No es una tabla de esta base de datos.",
    };
    if !problem.is_empty() {
        return Err(DbError::new(
            ErrorKind::Unsupported,
            problem,
            session.state(),
        ));
    }
    let path = vec![found[0].get(0), found[0].get(1)];
    let rows = session.query(COLUMNS, &[&oid]).await?;
    let columns: Vec<_> = rows
        .iter()
        .map(|row| TableColumn {
            id: row.get(0),
            name: row.get(1),
            native_type: row.get(2),
            logical_type: logical_type(row.get(3), row.get(4)),
            nullable: row.get(5),
            writable: row.get(6),
            numbered: row.get(7),
        })
        .collect();
    let place = |id: &str| {
        let place = columns.iter().position(|column| column.id == id)?;
        (!columns[place].nullable).then_some(place)
    };
    let keys = session.query(UNIQUE, &[&oid]).await?;
    let keys = keys.iter().filter_map(|row| {
        let key: Vec<String> = row.get(0);
        key.iter().map(|id| place(id)).collect()
    });
    Ok(Table {
        path,
        keys: keys.collect(),
        columns,
    })
}

const NAMED: &str = "\
select c.oid
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where n.nspname = $1::text::name and c.relname = $2::text::name";

const RELATION: &str = "\
select n.nspname::text, c.relname::text, c.relkind::text
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where c.oid = $1";

const COLUMNS: &str = "\
select a.attnum::text, a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod), t.oid,
  case when t.typtype = 'e' then 'enum' else t.typname::text end,
  not a.attnotnull, a.attgenerated = '' and a.attidentity <> 'a', a.attidentity = 'a'
from pg_catalog.pg_attribute a
join pg_catalog.pg_type t
  on t.oid = (select coalesce(nullif(d.typbasetype, 0), d.oid)
              from pg_catalog.pg_type d where d.oid = a.atttypid)
where a.attrelid = $1 and a.attnum > 0 and not a.attisdropped
order by a.attnum";

/// Columnas de cada índice único que sirve para todas las filas.
const UNIQUE: &str = "\
select (select array_agg(k.id::text order by k.place)
  from unnest(i.indkey::int2[]) with ordinality k(id, place) where k.place <= i.indnkeyatts)
from pg_catalog.pg_index i
where i.indrelid = $1 and i.indisunique and i.indisvalid
  and i.indpred is null and i.indexprs is null
order by i.indisprimary desc, i.indnkeyatts, i.indexrelid";
