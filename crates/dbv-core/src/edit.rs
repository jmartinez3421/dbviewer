//! Cambios hechos sobre las filas de un resultado y el SQL que los aplica.
//!
//! Cada sentencia busca su fila por la clave y por los valores que se leyeron, así que
//! debe afectar exactamente a una. Si no, alguien cambió la fila entretanto.

use crate::{
    page::ValueRef,
    value::{LogicalType, Value},
};

/// Una tabla con lo necesario para cambiar sus filas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    /// Nombres, de fuera hacia dentro.
    pub path: Vec<String>,
    pub columns: Vec<TableColumn>,
    /// Claves únicas que no admiten nulos, como posiciones en `columns`. La primera es la
    /// preferida.
    pub keys: Vec<Vec<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableColumn {
    /// Lo que aparece en [`ColumnOrigin::column`].
    ///
    /// [`ColumnOrigin::column`]: crate::value::ColumnOrigin::column
    pub id: String,
    pub name: String,
    pub native_type: String,
    pub logical_type: LogicalType,
    pub nullable: bool,
    /// `false` si su valor lo calcula siempre el servidor.
    pub writable: bool,
    /// La numera siempre el servidor, pero una fila nueva puede traer su número con
    /// [`ChangeSql::overriding`].
    pub numbered: bool,
}

impl TableColumn {
    /// Una fila que viene de otro sitio puede traer su valor.
    pub fn loadable(&self) -> bool {
        self.writable || self.numbered
    }
}

/// Valor escrito por el usuario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewValue {
    Null,
    /// El que ponga el servidor. Un documento se queda sin ese campo.
    Default,
    /// Texto que el servidor convierte al tipo de la columna.
    Text(String),
}

/// Un cambio en una fila. Las columnas son posiciones en [`Table::columns`].
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Insert {
        values: Vec<(usize, NewValue)>,
    },
    Update {
        key: Vec<(usize, Value)>,
        /// Valores leídos de las columnas que cambian.
        before: Vec<(usize, Value)>,
        after: Vec<(usize, NewValue)>,
    },
    Delete {
        key: Vec<(usize, Value)>,
        before: Vec<(usize, Value)>,
    },
}

/// Cómo escribe un motor lo que cambia sus filas o sus documentos.
pub trait Changer: Send + Sync {
    /// Escribe lo que tecleó el usuario. `before` es el valor leído, si la fila ya existe.
    fn literal(
        &self,
        column: &TableColumn,
        before: Option<&Value>,
        value: &NewValue,
    ) -> Result<String, String>;

    /// Sentencia que aplica un cambio, sin separador al final.
    fn statement(&self, table: &Table, change: &Change) -> Result<String, String>;

    /// Lugar de un cambio entre los demás, que por defecto van en el orden en que se
    /// pidieron. Importa si unas filas se buscan por su posición.
    fn rank(&self, _table: &Table, _change: &Change) -> i64 {
        0
    }

    /// `None` si guarda filas con columnas fijas.
    fn documents(&self) -> Option<&dyn Documents> {
        None
    }
}

/// Lo propio de un motor que guarda documentos. Cada uno puede tener sus campos, así que
/// admiten también los que [`Table`] no describe.
pub trait Documents: Send + Sync {
    /// Nombre de la columna con los campos que no tienen la suya. Su valor es un documento.
    fn others(&self) -> &'static str;

    /// Una lista o un documento, como se escriben en una orden. `None` si es un valor
    /// suelto o si tiene algo que no se sabe escribir.
    fn text(&self, value: &Value) -> Option<String>;

    /// Un documento ya guardado no puede cambiar este campo.
    fn is_fixed(&self, column: &TableColumn) -> bool;

    /// Un valor leído, como JSON que conserva su tipo.
    fn write_json(&self, value: &Value) -> Option<String>;

    /// Un valor suelto de un archivo, como se escribe en una orden.
    fn read(&self, kind: FieldKind, text: &str) -> Result<String, String>;

    /// Junta unos campos ya escritos. `nested` indica que los puntos de un nombre separan
    /// un documento de lo que lleva dentro.
    fn document(&self, fields: &[(&str, String)], nested: bool) -> Result<NewDocument, String>;

    /// Orden que añade documentos hasta que uno falla, y dónde empieza cada uno en ella. El
    /// error lleva la posición del que falló.
    fn insert(&self, path: &[String], documents: &[NewDocument]) -> (String, Vec<usize>);

    /// Orden que borra los documentos con esos identificadores.
    fn remove(&self, path: &[String], ids: &[String]) -> String;
}

/// Cómo se entiende una columna de un archivo que va a unos documentos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Number,
    Bool,
    Date,
    /// El identificador que genera el motor.
    Id,
    /// Cualquier valor, con su tipo.
    Json,
}

/// Un documento escrito como va en una orden, con su identificador.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDocument {
    pub id: String,
    pub text: String,
}

impl<T: ChangeSql> Changer for T {
    fn literal(
        &self,
        column: &TableColumn,
        _: Option<&Value>,
        value: &NewValue,
    ) -> Result<String, String> {
        literal(self, column, value)
    }

    fn statement(&self, table: &Table, change: &Change) -> Result<String, String> {
        statement(self, table, change)
    }
}

/// Cómo escribe un motor de SQL las sentencias que cambian filas.
pub trait ChangeSql: Changer {
    fn name(&self, name: &str) -> String;

    fn text(&self, text: &str) -> String;

    fn bytes(&self, bytes: &[u8]) -> String;

    /// Los números con decimales pueden ser infinitos o no ser un número.
    fn has_special_numbers(&self) -> bool;

    /// Condición que cumple la columna si conserva `value`, que nunca es nulo. `None` si
    /// el motor no sabe compararlo. Las columnas de la clave deben poder usar su índice.
    fn keeps(&self, column: &TableColumn, value: &Value, key: bool) -> Option<String>;

    /// Final de un `insert` en el que todo lo pone el servidor.
    fn defaults(&self) -> &'static str;

    /// Lo que va delante de `values` para imponer el número de las columnas que numera
    /// siempre el servidor.
    fn overriding(&self) -> &'static str {
        ""
    }

    /// Sentencias que van antes y después de un `insert` para lo mismo que
    /// [`ChangeSql::overriding`], si el motor lo pide así. `path` ya está escrita.
    fn around_numbered(&self, _path: &str) -> Option<[String; 2]> {
        None
    }

    fn boolean(&self, value: bool) -> String {
        value.to_string()
    }

    /// Una fecha o una hora escrita como la enseña el motor. Lo demás va como está.
    fn temporal(&self, text: &str) -> String {
        self.text(text)
    }
}

/// Filas que se añaden a una tabla, varias en cada sentencia.
#[derive(Clone)]
pub struct Insert {
    head: String,
    tail: String,
}

impl Insert {
    /// `overriding` indica que alguna columna la numera siempre el servidor.
    pub fn new<'a>(
        sql: &dyn ChangeSql,
        path: &[String],
        columns: impl IntoIterator<Item = &'a str>,
        overriding: bool,
    ) -> Self {
        let path: Vec<_> = path.iter().map(|name| sql.name(name)).collect();
        let columns: Vec<_> = columns.into_iter().map(|name| sql.name(name)).collect();
        let (path, columns) = (path.join("."), columns.join(", "));
        let around = overriding.then(|| sql.around_numbered(&path)).flatten();
        let (before, tail) = match around {
            Some([before, after]) => (format!("{before};\n"), format!(";\n{after}")),
            None => Default::default(),
        };
        let overriding = if overriding { sql.overriding() } else { "" };
        Self {
            head: format!("{before}insert into {path} ({columns}) {overriding}values\n"),
            tail,
        }
    }

    /// Principio de la sentencia. Detrás van las filas, entre paréntesis y separadas por
    /// comas.
    pub fn head(&self) -> &str {
        &self.head
    }

    /// Lo que va detrás de la última fila, sin separador al final.
    pub fn tail(&self) -> &str {
        &self.tail
    }

    pub fn statement(&self, rows: &[String]) -> String {
        format!("{}{}{}", self.head, rows.join(",\n"), self.tail)
    }
}

/// Escribe un valor leído de la base de datos. `nested` da el texto de una lista o un
/// documento. Un valor recortado se escribe recortado.
pub fn written(
    sql: &dyn ChangeSql,
    value: ValueRef<'_>,
    nested: impl FnOnce(&Value) -> String,
) -> String {
    let float = |value: f64| match value.is_finite() {
        true => format!("{value:?}"),
        false => sql.text(&value.to_string()),
    };
    // `NaN` e infinito solo se entienden como texto.
    let decimal = |text: &str| match text.ends_with(|last: char| last.is_ascii_digit()) {
        true => text.to_owned(),
        false => sql.text(text),
    };
    match value {
        ValueRef::Null | ValueRef::Missing | ValueRef::Other(Value::Null) => "null".into(),
        ValueRef::Bool(v) | ValueRef::Other(&Value::Bool(v)) => sql.boolean(v),
        ValueRef::Int(v) | ValueRef::Other(&Value::Int(v)) => v.to_string(),
        ValueRef::UInt(v) | ValueRef::Other(&Value::UInt(v)) => v.to_string(),
        ValueRef::Float(v) | ValueRef::Other(&Value::Float(v)) => float(v),
        ValueRef::Decimal(v) => decimal(v),
        ValueRef::Text(v) => sql.text(v),
        ValueRef::Other(other) => match other {
            Value::Decimal(v) => decimal(v),
            Value::Text(v) | Value::Json(v) => sql.text(v),
            Value::Temporal { text, .. } => sql.temporal(text),
            Value::Native { text, .. } => sql.text(text),
            Value::Bytes(bytes) => sql.bytes(bytes),
            other => sql.text(&nested(other)),
        },
    }
}

/// Escribe lo que tecleó el usuario como un valor de la columna.
pub fn literal(
    sql: &dyn ChangeSql,
    column: &TableColumn,
    value: &NewValue,
) -> Result<String, String> {
    let text = match value {
        NewValue::Null if !column.nullable => {
            return Err(format!("«{}» no admite nulos.", column.name));
        }
        NewValue::Null => return Ok("null".into()),
        NewValue::Default => return Ok("default".into()),
        NewValue::Text(text) => text,
    };
    let trimmed = text.trim();
    match column.logical_type {
        LogicalType::Integer => match trimmed.parse::<i128>() {
            Ok(number) => Ok(number.to_string()),
            Err(_) => Err(format!("«{}» necesita un número entero.", column.name)),
        },
        LogicalType::Decimal | LogicalType::Float => {
            let special = trimmed.trim_start_matches(['+', '-']).to_ascii_lowercase();
            let special = ["nan", "inf", "infinity"].contains(&special.as_str());
            if special && sql.has_special_numbers() {
                Ok(sql.text(trimmed))
            } else if !special && trimmed.parse::<f64>().is_ok() {
                Ok(trimmed.to_owned())
            } else {
                Err(format!("«{}» necesita un número.", column.name))
            }
        }
        LogicalType::Bytes => match hex(trimmed) {
            Some(bytes) => Ok(sql.bytes(&bytes)),
            None => Err(format!(
                "«{}» necesita bytes en hexadecimal, como 0x48ff.",
                column.name
            )),
        },
        LogicalType::Temporal(_) => Ok(sql.temporal(text)),
        _ => Ok(sql.text(text)),
    }
}

fn hex(text: &str) -> Option<Vec<u8>> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix(r"\x"))?;
    let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
    let pairs = digits.as_bytes().chunks(2);
    pairs
        .map(|pair| match *pair {
            [high, low] => Some(digit(high)? << 4 | digit(low)?),
            _ => None,
        })
        .collect()
}

/// Sentencia que aplica un cambio, sin separador al final.
pub fn statement(sql: &dyn ChangeSql, table: &Table, change: &Change) -> Result<String, String> {
    let path: Vec<_> = table.path.iter().map(|name| sql.name(name)).collect();
    let path = path.join(".");
    let name = |column: usize| sql.name(&table.columns[column].name);
    let literal = |(column, value): &(usize, NewValue)| {
        literal(sql, &table.columns[*column], value).map(|text| (name(*column), text))
    };
    match change {
        Change::Insert { values } if values.is_empty() => {
            Ok(format!("insert into {path} {}", sql.defaults()))
        }
        Change::Insert { values } => {
            let values: Vec<_> = values.iter().map(literal).collect::<Result<_, _>>()?;
            let (names, values): (Vec<_>, Vec<_>) = values.into_iter().unzip();
            let (names, values) = (names.join(", "), values.join(", "));
            Ok(format!("insert into {path} ({names}) values ({values})"))
        }
        Change::Update { key, before, after } => {
            let set: Vec<_> = after
                .iter()
                .map(|value| literal(value).map(|(name, text)| format!("{name} = {text}")))
                .collect::<Result<_, _>>()?;
            let found = condition(sql, table, key, before)?;
            Ok(format!(
                "update {path} set {} where {found}",
                set.join(", ")
            ))
        }
        Change::Delete { key, before } => {
            let found = condition(sql, table, key, before)?;
            Ok(format!("delete from {path} where {found}"))
        }
    }
}

fn condition(
    sql: &dyn ChangeSql,
    table: &Table,
    key: &[(usize, Value)],
    before: &[(usize, Value)],
) -> Result<String, String> {
    let unknown = || "No se puede buscar la fila por su clave.".to_owned();
    if key.is_empty() {
        return Err(unknown());
    }
    let mut all = Vec::new();
    for (column, value) in key {
        let found = (*value != Value::Null)
            .then(|| sql.keeps(&table.columns[*column], value, true))
            .flatten();
        all.push(found.ok_or_else(unknown)?);
    }
    for (index, value) in before {
        let column = &table.columns[*index];
        if key.iter().any(|(key, _)| key == index) {
            continue;
        }
        match value {
            Value::Null => all.push(format!("{} is null", sql.name(&column.name))),
            value => all.extend(sql.keeps(column, value, false)),
        }
    }
    Ok(all.join(" and "))
}
