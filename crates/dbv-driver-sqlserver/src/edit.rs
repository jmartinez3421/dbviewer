//! Lo necesario para cambiar filas desde un resultado.

use std::fmt::Write as _;

use dbv_core::{
    connector::{DbResult, Session as _},
    edit::{ChangeSql, Table, TableColumn},
    error::{DbError, ErrorKind},
    value::{LogicalType, Value},
};

use crate::{
    session::{MsSession, TYPE},
    text::{quote, temporal, text, unicode},
    values,
};

pub(crate) struct MsChanges;

impl ChangeSql for MsChanges {
    fn name(&self, name: &str) -> String {
        quote(name)
    }

    fn text(&self, value: &str) -> String {
        text(value)
    }

    fn bytes(&self, bytes: &[u8]) -> String {
        let mut text = String::from("0x");
        for byte in bytes {
            let _ = write!(text, "{byte:02x}");
        }
        text
    }

    fn has_special_numbers(&self) -> bool {
        false
    }

    fn keeps(&self, column: &TableColumn, value: &Value, key: bool) -> Option<String> {
        /// Distingue mayúsculas y acentos, aunque la columna no lo haga.
        const EXACT: &str = "collate Latin1_General_100_BIN2";
        let name = quote(&column.name);
        // El tipo base de uno propio se sabe por su familia.
        let is = |native_type: &str| column.native_type == native_type;
        Some(match value {
            Value::Bool(value) => format!("{name} = {}", u8::from(*value)),
            Value::Int(value) => format!("{name} = {value}"),
            Value::UInt(value) => format!("{name} = {value}"),
            Value::Float(value) if is("real") => format!("{name} = cast({value:e} as real)"),
            // Con exponente es un `float` y no un decimal.
            Value::Float(value) => format!("{name} = {value:e}"),
            Value::Decimal(value) => format!("{name} = {value}"),
            Value::Temporal { text, .. } => format!("{name} = {}", temporal(text)),
            Value::Bytes(_) if column.logical_type != LogicalType::Bytes => return None,
            Value::Bytes(bytes) if is("image") => {
                format!("cast({name} as varbinary(max)) = {}", self.bytes(bytes))
            }
            Value::Bytes(bytes) => format!("{name} = {}", self.bytes(bytes)),
            Value::Text(_) if column.logical_type != LogicalType::Text || is("xml") => return None,
            Value::Text(value) if key || is("uniqueidentifier") => {
                format!("{name} = {}", text(value))
            }
            Value::Text(value) if is("text") || is("ntext") => {
                let value = unicode(value);
                format!("cast({name} as nvarchar(max)) = {value} {EXACT}")
            }
            Value::Text(value) => format!("{name} = {} {EXACT}", unicode(value)),
            Value::Json(value) => {
                let value = unicode(value);
                format!("cast({name} as nvarchar(max)) = {value} {EXACT}")
            }
            _ => return None,
        })
    }

    fn defaults(&self) -> &'static str {
        "default values"
    }

    fn around_numbered(&self, path: &str) -> Option<[String; 2]> {
        let set = |value| format!("set identity_insert {path} {value}");
        Some([set("on"), set("off")])
    }

    fn boolean(&self, value: bool) -> String {
        u8::from(value).to_string()
    }

    fn temporal(&self, text: &str) -> String {
        temporal(text)
    }
}

/// `origin` lleva la base de datos si sale de una columna. En el resultado va siempre: un
/// `use` no puede llevar los cambios a otra tabla con el mismo nombre.
pub(crate) async fn table(session: &mut MsSession, origin: &[String]) -> DbResult<Table> {
    let (database, schema, name) = match origin {
        [database, schema, name] => (database.clone(), schema, name),
        [schema, name] => (session.database().to_owned(), schema, name),
        _ => {
            return Err(DbError::new(
                ErrorKind::Internal,
                "Falta el nombre de la tabla.",
                session.state(),
            ));
        }
    };
    let names = [schema.as_str(), name.as_str()];
    let found: Vec<[String; 3]> = session.catalog_of(&database, RELATION, &names).await?;
    let problem = match found.first().map(|[kind, ..]| kind.trim_end()) {
        None => "No se encuentra la tabla.",
        Some("U") => "",
        Some("V") => "Es una vista: cambia los datos en sus tablas.",
        Some(_) => "No es una tabla.",
    };
    if !problem.is_empty() {
        return Err(DbError::new(
            ErrorKind::Unsupported,
            problem,
            session.state(),
        ));
    }
    let [_, schema, name] = &found[0];
    let path = vec![database.clone(), schema.clone(), name.clone()];
    // Las columnas de periodo son de SQL Server 2016.
    let generated = match session.version {
        13.. => "c.generated_always_type",
        _ => "0",
    };
    let text = COLUMNS
        .replace("{type}", TYPE)
        .replace("{generated}", generated);
    let rows = session.catalog_of(&database, &text, &names).await?;
    let columns: Vec<_> = rows
        .into_iter()
        .map(
            |[name, native_type, base, nullable, fixed, numbered]| TableColumn {
                id: name.clone(),
                name,
                logical_type: match base.as_str() {
                    // Sus bytes no se escriben a mano.
                    "geometry" | "geography" | "hierarchyid" => LogicalType::Unknown,
                    base => values::logical_type(base),
                },
                native_type,
                nullable: nullable == "1",
                writable: fixed == "0" && numbered == "0",
                numbered: numbered == "1",
            },
        )
        .collect();
    let mut keys: Vec<(String, Option<Vec<usize>>)> = Vec::new();
    let unique: Vec<[String; 2]> = session.catalog_of(&database, UNIQUE, &names).await?;
    for [index, column] in unique {
        let place = columns.iter().position(|found| found.name == column);
        let place = place.filter(|place| !columns[*place].nullable);
        match keys.last_mut().filter(|(id, _)| *id == index) {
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
        path,
        columns,
        keys: keys.into_iter().filter_map(|(_, key)| key).collect(),
    })
}

const RELATION: &str = "\
select o.type, s.name, o.name
from {db}.sys.objects o
join {db}.sys.schemas s on s.schema_id = o.schema_id
where s.name = {0} and o.name = {1}";

const COLUMNS: &str = "\
select c.name, {type}, coalesce(b.name, t.name), c.is_nullable,
  case when c.is_computed = 1 or {generated} <> 0 or t.name = 'timestamp' then 1 else 0 end,
  c.is_identity
from {db}.sys.columns c
join {db}.sys.objects o on o.object_id = c.object_id
join {db}.sys.schemas s on s.schema_id = o.schema_id
join {db}.sys.types t on t.user_type_id = c.user_type_id
left join {db}.sys.types b on b.user_type_id = c.system_type_id
where s.name = {0} and o.name = {1}
order by c.column_id";

/// Columnas de cada índice único que sirve para todas las filas.
const UNIQUE: &str = "\
select cast(i.index_id as varchar(9)), c.name
from {db}.sys.indexes i
join {db}.sys.objects o on o.object_id = i.object_id
join {db}.sys.schemas s on s.schema_id = o.schema_id
join {db}.sys.index_columns k on k.object_id = i.object_id and k.index_id = i.index_id
join {db}.sys.columns c on c.object_id = k.object_id and c.column_id = k.column_id
where s.name = {0} and o.name = {1} and i.is_unique = 1 and i.is_disabled = 0
  and i.has_filter = 0 and i.is_hypothetical = 0 and k.key_ordinal > 0
order by i.is_primary_key desc, i.index_id, k.key_ordinal";
