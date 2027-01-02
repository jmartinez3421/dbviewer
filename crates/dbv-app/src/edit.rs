//! Cambios pendientes sobre las filas de un resultado. Nada llega a la base de datos hasta
//! aplicar el plan, que es la lista de sentencias que se enseñó.

use std::{collections::BTreeMap, fmt, sync::Arc};

use dbv_core::{
    capabilities::{Language, Syntax},
    edit::{Change, Changer, NewValue, Table, TableColumn},
    value::{Column, Value},
};
use dbv_sql::source::single_table;

use crate::export::full_text;

/// Un resultado cuyas filas se pueden cambiar.
#[derive(Clone)]
pub struct Editable {
    changer: &'static dyn Changer,
    table: Arc<Table>,
    /// Columna de la tabla de cada columna del resultado.
    places: Arc<[Option<usize>]>,
    /// Columnas de la tabla que identifican cada fila.
    key: Vec<usize>,
}

/// Identificador de la tabla de la que salen todas las filas, o por qué no se pueden
/// cambiar. `statement` es la consulta que las devolvió.
pub fn origin(columns: &[Column], statement: &str, syntax: &Syntax) -> Result<Vec<String>, String> {
    let mut origins = columns.iter().filter_map(|column| column.origin.as_ref());
    let single = |_: &&_| single_table(statement, syntax).is_some();
    let origin = origins.next().filter(single);
    match origin.filter(|origin| origins.all(|other| other.table == origin.table)) {
        Some(origin) => Ok(origin.table.clone()),
        None => Err(match syntax.language {
            Language::MongoDb => {
                "Solo se pueden editar los documentos de un find() que pida sus \
                                  campos tal como están."
            }
            Language::Redis => {
                "Solo se puede editar una clave entera, leída con GET, HGETALL, LRANGE, SMEMBERS, \
                 ZRANGE … WITHSCORES, XRANGE o JSON.GET, o la lista que da KEYS."
            }
            Language::Sql => "Solo se pueden editar las filas de un SELECT sobre una única tabla.",
        }
        .into()),
    }
}

impl Editable {
    /// `table` es la que describió el motor para [`origin`].
    pub fn new(
        columns: &[Column],
        statement: &str,
        syntax: &Syntax,
        mut table: Table,
        changer: &'static dyn Changer,
    ) -> Result<Self, String> {
        if changer.documents().is_some() {
            add_fields(&mut table, columns);
        }
        // Una vista puede esconder varias tablas aunque el motor diga de cuál sale cada
        // columna.
        let written = single_table(statement, syntax).unwrap_or_default();
        let name = table.path.last().map_or("", String::as_str);
        if written.to_lowercase() != name.to_lowercase() {
            return Err(format!(
                "«{written}» no es una tabla: cambia los datos en «{name}»."
            ));
        }
        let place = |column: &Column| {
            let id = &column.origin.as_ref()?.column;
            table.columns.iter().position(|column| column.id == *id)
        };
        let places: Arc<[_]> = columns.iter().map(place).collect();
        if table.keys.is_empty() {
            return Err(format!(
                "«{name}» no tiene una clave única sin nulos que identifique cada fila."
            ));
        }
        let present = |key: &&Vec<usize>| key.iter().all(|column| places.contains(&Some(*column)));
        let Some(key) = table.keys.iter().find(present).cloned() else {
            let missing = table.keys[0].iter();
            let missing = missing.filter(|column| !places.contains(&Some(**column)));
            let missing: Vec<_> = missing
                .map(|column| format!("«{}»", table.columns[*column].name))
                .collect();
            return Err(format!(
                "Para editar, la consulta debe incluir la clave de la tabla: falta {}.",
                missing.join(", ")
            ));
        };
        Ok(Self {
            changer,
            table: Arc::new(table),
            places,
            key,
        })
    }

    pub fn table(&self) -> &Table {
        &self.table
    }

    /// Columna de la tabla que se ve en la columna `shown` del resultado.
    pub fn column(&self, shown: usize) -> Option<(usize, &TableColumn)> {
        let place = (*self.places.get(shown)?)?;
        Some((place, &self.table.columns[place]))
    }

    /// Texto con el que se empieza a editar un valor leído. `None` si no lo hay.
    pub fn text(&self, value: &Value) -> Option<String> {
        text(self.changer, value)
    }

    /// Ese campo ya no puede cambiar en un documento guardado.
    pub fn is_fixed(&self, column: &TableColumn) -> bool {
        let documents = self.changer.documents();
        documents.is_some_and(|documents| documents.is_fixed(column))
    }

    /// Comprueba que la columna admite el valor, sin preguntar al servidor. `original` son
    /// los valores de la fila, si ya existe.
    pub fn check(
        &self,
        column: usize,
        value: &NewValue,
        original: Option<&Original>,
    ) -> Result<(), String> {
        let before = original.and_then(|original| original.values.get(&column));
        let column = &self.table.columns[column];
        if !column.writable {
            return Err(format!(
                "El valor de «{}» lo pone el servidor.",
                column.name
            ));
        }
        self.changer.literal(column, before, value).map(|_| ())
    }

    /// Reúne los valores leídos de una fila. `read` recibe una columna del resultado y
    /// devuelve `None` si su valor no está en memoria.
    pub fn original(&self, read: impl Fn(usize) -> Option<Value>) -> Option<Arc<Original>> {
        let mut values = BTreeMap::new();
        for (shown, place) in self.places.iter().enumerate() {
            if let Some(place) = place {
                values.insert(*place, read(shown)?);
            }
        }
        Some(Arc::new(Original {
            changer: self.changer,
            values,
        }))
    }

    /// Las sentencias que hacen los cambios, con su fila. Van en el orden en que se pidieron,
    /// salvo que el motor necesite otro.
    pub fn plan(&self, changes: &Changes) -> Result<Vec<(RowId, String)>, String> {
        let mut entries: Vec<_> = changes.state.rows.iter().collect();
        entries.sort_by_key(|(_, entry)| entry.turn);
        let changes = entries.into_iter();
        let mut changes: Vec<_> = changes
            .map(|(row, entry)| (row, self.change(entry)))
            .collect();
        changes.sort_by_key(|(_, change)| self.changer.rank(&self.table, change));
        let plan = changes.into_iter().map(|(row, change)| {
            let text = self.changer.statement(&self.table, &change)?;
            Ok((*row, text))
        });
        plan.collect()
    }

    fn change(&self, entry: &Entry) -> Change {
        let pairs = |values: &BTreeMap<usize, NewValue>| {
            let values = values.iter();
            values
                .map(|(column, value)| (*column, value.clone()))
                .collect()
        };
        let Some(original) = &entry.original else {
            return Change::Insert {
                values: pairs(&entry.values),
            };
        };
        let read = |column: &usize| Some((*column, original.values.get(column)?.clone()));
        let key = self.key.iter().filter_map(read).collect();
        match entry.deleted {
            true => Change::Delete {
                key,
                before: original.values.keys().filter_map(read).collect(),
            },
            false => Change::Update {
                key,
                before: entry.values.keys().filter_map(read).collect(),
                after: pairs(&entry.values),
            },
        }
    }
}

/// Añade los campos que se ven en el resultado. El resultado sabe mejor de qué tipo son.
fn add_fields(table: &mut Table, columns: &[Column]) {
    for column in columns {
        let Some(origin) = &column.origin else {
            continue;
        };
        let known = table.columns.iter_mut().find(|c| c.id == origin.column);
        match known {
            Some(known) => {
                known.native_type.clone_from(&column.native_type);
                known.logical_type = column.logical_type;
            }
            None => table.columns.push(TableColumn {
                id: origin.column.clone(),
                name: column.name.clone(),
                native_type: column.native_type.clone(),
                logical_type: column.logical_type,
                nullable: true,
                writable: true,
                numbered: false,
            }),
        }
    }
}

fn text(changer: &dyn Changer, value: &Value) -> Option<String> {
    let nested = changer.documents().and_then(|all| all.text(value));
    nested.or_else(|| full_text(value.into()))
}

/// Valores leídos de una fila, por columna de la tabla.
pub struct Original {
    changer: &'static dyn Changer,
    values: BTreeMap<usize, Value>,
}

impl PartialEq for Original {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
    }
}

impl fmt::Debug for Original {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.values.fmt(f)
    }
}

impl Original {
    /// Es el valor que se leyó.
    fn is(&self, column: usize, value: &NewValue) -> bool {
        match (self.values.get(&column), value) {
            (None, _) => false,
            (Some(Value::Missing), value) => *value == NewValue::Default,
            (Some(read), NewValue::Null) => *read == Value::Null,
            (Some(read), NewValue::Text(new)) => text(self.changer, read).as_ref() == Some(new),
            (Some(_), NewValue::Default) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowId {
    /// Posición en el resultado.
    Read(u64),
    /// Fila añadida, que aún no existe.
    New(u64),
}

/// Cambios sin aplicar, con deshacer y rehacer.
#[derive(Clone, Default)]
pub struct Changes {
    state: Arc<State>,
    undo: Vec<Arc<State>>,
    redo: Vec<Arc<State>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct State {
    rows: BTreeMap<RowId, Entry>,
    /// Filas añadidas y cambios hechos hasta ahora, también los deshechos.
    turns: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    /// Cuándo se cambió por última vez.
    turn: u64,
    /// `None` si es una fila nueva.
    original: Option<Arc<Original>>,
    deleted: bool,
    values: BTreeMap<usize, NewValue>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.state.rows.is_empty()
    }

    /// Olvida los cambios de unas filas, que ya están guardados.
    pub fn forget(&mut self, rows: &[RowId]) {
        let state = Arc::make_mut(&mut self.state);
        rows.iter().for_each(|row| drop(state.rows.remove(row)));
        // Deshacer los recuperaría.
        (self.undo, self.redo) = (Vec::new(), Vec::new());
    }

    /// Filas cambiadas, añadidas o borradas.
    pub fn len(&self) -> usize {
        self.state.rows.len()
    }

    pub fn contains(&self, row: RowId) -> bool {
        self.state.rows.contains_key(&row)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Valor pendiente de una columna de la tabla.
    pub fn get(&self, row: RowId, column: usize) -> Option<&NewValue> {
        self.state.rows.get(&row)?.values.get(&column)
    }

    pub fn is_deleted(&self, row: RowId) -> bool {
        self.state.rows.get(&row).is_some_and(|entry| entry.deleted)
    }

    /// Filas añadidas, en orden.
    pub fn inserted(&self) -> impl Iterator<Item = RowId> {
        let new = self.state.rows.range(RowId::New(0)..);
        new.map(|(row, _)| *row)
    }

    fn change(&mut self, change: impl FnOnce(&mut State)) {
        let before = self.state.clone();
        change(Arc::make_mut(&mut self.state));
        if before.rows != self.state.rows {
            self.undo.push(before);
            self.redo.clear();
        }
    }

    /// Cambia una celda. Volver a escribir el valor leído quita el cambio. `original` no
    /// se usa en las filas nuevas.
    pub fn set(
        &mut self,
        row: RowId,
        column: usize,
        value: NewValue,
        original: Option<Arc<Original>>,
    ) {
        self.change(|state| {
            state.turns += 1;
            let turn = state.turns;
            let entry = state.rows.entry(row).or_insert(Entry {
                turn,
                original,
                deleted: false,
                values: BTreeMap::new(),
            });
            let same = match &entry.original {
                Some(original) => original.is(column, &value),
                None => value == NewValue::Default,
            };
            if entry.deleted || entry.values.get(&column) == Some(&value) {
                return;
            }
            match same {
                true => entry.values.remove(&column),
                false => entry.values.insert(column, value),
            };
            entry.turn = turn;
            if entry.original.is_some() && entry.values.is_empty() {
                state.rows.remove(&row);
            }
        });
    }

    /// Añade una fila con los valores que ponga el servidor.
    pub fn insert(&mut self) -> RowId {
        let id = RowId::New(self.state.turns + 1);
        self.change(|state| {
            state.turns += 1;
            let entry = Entry {
                turn: state.turns,
                original: None,
                deleted: false,
                values: BTreeMap::new(),
            };
            state.rows.insert(id, entry);
        });
        id
    }

    /// Borra filas o, si ya lo estaban todas, las recupera. Las nuevas desaparecen.
    pub fn delete(&mut self, rows: Vec<(RowId, Option<Arc<Original>>)>) {
        let restore = rows.iter().all(|(row, _)| self.is_deleted(*row));
        self.change(|state| {
            // Las últimas primero: suelen depender de las anteriores.
            for (row, original) in rows.into_iter().rev() {
                state.turns += 1;
                let entry = state.rows.remove(&row);
                let original = entry.and_then(|entry| entry.original).or(original);
                if restore || matches!(row, RowId::New(_)) {
                    continue;
                }
                let entry = Entry {
                    turn: state.turns,
                    original,
                    deleted: true,
                    values: BTreeMap::new(),
                };
                state.rows.insert(row, entry);
            }
        });
    }

    pub fn undo(&mut self) {
        if let Some(mut state) = self.undo.pop() {
            // Un identificador de fila nueva no se puede repetir.
            Arc::make_mut(&mut state).turns = self.state.turns;
            self.redo.push(std::mem::replace(&mut self.state, state));
        }
    }

    pub fn redo(&mut self) {
        if let Some(mut state) = self.redo.pop() {
            Arc::make_mut(&mut state).turns = self.state.turns;
            self.undo.push(std::mem::replace(&mut self.state, state));
        }
    }
}

#[cfg(test)]
mod tests {
    use dbv_core::value::{ColumnOrigin, LogicalType};

    use super::*;
    use dbv_core::edit::ChangeSql;

    struct Sql;

    impl ChangeSql for Sql {
        fn name(&self, name: &str) -> String {
            name.into()
        }
        fn text(&self, text: &str) -> String {
            format!("'{text}'")
        }
        fn bytes(&self, bytes: &[u8]) -> String {
            format!("{bytes:?}")
        }
        fn has_special_numbers(&self) -> bool {
            false
        }
        fn keeps(&self, column: &TableColumn, value: &Value, _: bool) -> Option<String> {
            let text = full_text(value.into())?;
            Some(format!("{}={text}", column.name))
        }
        fn defaults(&self) -> &'static str {
            "default values"
        }
    }

    const COLUMNS: [(&str, LogicalType); 3] = [
        ("id", LogicalType::Integer),
        ("nombre", LogicalType::Text),
        ("total", LogicalType::Decimal),
    ];

    fn columns(names: &[&str]) -> Vec<Column> {
        let column = |name: &&str| Column {
            name: (*name).into(),
            native_type: String::new(),
            logical_type: LogicalType::Text,
            nullable: None,
            origin: (*name != "calculada").then(|| ColumnOrigin {
                table: vec!["7".into()],
                column: (*name).into(),
            }),
        };
        names.iter().map(column).collect()
    }

    fn table(keys: Vec<Vec<usize>>) -> Table {
        let column = |(name, logical_type): (&str, _)| TableColumn {
            id: name.into(),
            name: name.into(),
            native_type: String::new(),
            logical_type,
            nullable: name != "id",
            writable: name != "total",
            numbered: false,
        };
        Table {
            path: vec!["app".into(), "t".into()],
            columns: COLUMNS.map(column).into(),
            keys,
        }
    }

    fn editable(names: &[&str], keys: Vec<Vec<usize>>) -> Result<Editable, String> {
        let syntax = Syntax::POSTGRES;
        Editable::new(
            &columns(names),
            "select * from t",
            &syntax,
            table(keys),
            &Sql,
        )
    }

    fn original(editable: &Editable, id: i64) -> Option<Arc<Original>> {
        let row = [Value::Int(id), Value::Null, Value::Decimal("1.50".into())];
        editable.original(|column| row.get(column).cloned())
    }

    fn all() -> Editable {
        editable(&["id", "nombre", "total"], vec![vec![0]]).unwrap()
    }

    fn text(text: &str) -> NewValue {
        NewValue::Text(text.into())
    }

    #[test]
    fn only_rows_of_one_table_with_its_key_can_change() {
        let syntax = Syntax::POSTGRES;
        let from = |columns: &[Column], sql| origin(columns, sql, &syntax);
        let mut mixed = columns(&["id", "calculada"]);
        assert_eq!(from(&mixed, "select 1 from t"), Ok(vec!["7".into()]));
        assert!(from(&mixed, "select 1 from t, t").is_err());
        assert!(from(&columns(&["calculada"]), "select 1 from t").is_err());
        mixed[1].origin = Some(ColumnOrigin {
            table: vec!["8".into()],
            column: "x".into(),
        });
        assert!(from(&mixed, "select 1 from t").is_err());

        let problem = |names: &[&str], keys| editable(names, keys).err().unwrap();
        assert!(problem(&["id"], vec![]).contains("no tiene una clave única"));
        assert!(problem(&["nombre"], vec![vec![0]]).contains("falta «id»"));
        assert!(editable(&["nombre"], vec![vec![0], vec![1]]).is_ok());
        let view = Editable::new(
            &columns(&["id"]),
            "select * from v",
            &syntax,
            table(vec![vec![0]]),
            &Sql,
        );
        assert!(view.err().unwrap().contains("«v» no es una tabla"));
    }

    #[test]
    fn the_plan_follows_the_order_of_the_changes() {
        let editable = all();
        let mut changes = Changes::default();
        let new = changes.insert();
        changes.set(new, 1, text("x"), None);
        changes.set(RowId::Read(4), 1, text("a"), original(&editable, 4));
        changes.delete(vec![
            (RowId::Read(1), original(&editable, 1)),
            (RowId::Read(2), original(&editable, 2)),
        ]);
        changes.set(RowId::Read(4), 0, text("5"), original(&editable, 4));
        changes.insert();
        let plan = editable.plan(&changes).unwrap();
        let expected = [
            "insert into app.t (nombre) values ('x')",
            "delete from app.t where id=2 and nombre is null and total=1.50",
            "delete from app.t where id=1 and nombre is null and total=1.50",
            "update app.t set id = 5, nombre = 'a' where id=4 and nombre is null",
            "insert into app.t default values",
        ];
        assert!(plan.iter().map(|(_, text)| text).eq(expected));
        assert_eq!(plan[2].0, RowId::Read(1));
        assert_eq!(changes.len(), 5);
    }

    #[test]
    fn going_back_to_the_read_value_is_not_a_change() {
        let editable = all();
        let (row, mut changes) = (RowId::Read(0), Changes::default());
        let original = || original(&editable, 1);
        changes.set(row, 1, NewValue::Null, original());
        assert!(changes.is_empty() && !changes.can_undo());
        changes.set(row, 1, text(""), original());
        assert_eq!(changes.get(row, 1), Some(&text("")));
        changes.set(row, 1, NewValue::Null, original());
        assert!(changes.is_empty());
        changes.undo();
        assert_eq!(changes.len(), 1);
        changes.undo();
        assert!(changes.is_empty() && changes.can_redo());
        changes.redo();
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn deleting_twice_recovers_the_row() {
        let editable = all();
        let (row, mut changes) = (RowId::Read(0), Changes::default());
        changes.set(row, 1, text("a"), original(&editable, 1));
        changes.delete(vec![(row, original(&editable, 1))]);
        assert!(changes.is_deleted(row));
        changes.delete(vec![(row, original(&editable, 1))]);
        assert!(changes.is_empty());
        let new = changes.insert();
        changes.delete(vec![(new, None)]);
        assert!(changes.is_empty());
        // Deshacer no hace que dos filas nuevas compartan identificador.
        changes.undo();
        let other = changes.insert();
        assert_eq!(changes.inserted().collect::<Vec<_>>(), [new, other]);
    }

    #[test]
    fn impossible_values_are_refused_before_applying() {
        let editable = all();
        assert!(editable.check(0, &NewValue::Null, None).is_err());
        assert!(editable.check(0, &text("1.5"), None).is_err());
        assert!(editable.check(0, &text(" 12 "), None).is_ok());
        assert!(editable.check(1, &NewValue::Null, None).is_ok());
        let fixed = editable.check(2, &text("1"), None).unwrap_err();
        assert!(fixed.contains("lo pone el servidor"));
    }
}
