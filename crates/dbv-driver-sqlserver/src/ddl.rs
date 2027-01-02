//! DDL de tablas y vistas. SQL Server guarda el de las vistas, pero no el de las tablas,
//! que se compone con su catálogo.

use dbv_core::{
    connector::{DbResult, Session as _},
    error::{DbError, ErrorKind},
};

use crate::{
    programs,
    session::{MsSession, TYPE},
    text::quote,
};

/// Lo que falta, para que nadie lo tome por una copia exacta.
const NOTICE: &str = "\
-- No incluye permisos, disparadores, particiones, índices especiales ni opciones de almacenamiento.
";

pub(crate) async fn definition(session: &mut MsSession, object: &[String]) -> DbResult<String> {
    let [schema, table] = object else {
        return Err(missing(session));
    };
    let database = session.database().to_owned();
    let names = [schema.as_str(), table.as_str(), database.as_str()];
    // Las tablas con historia son de SQL Server 2016.
    let (temporal, join, generated, period) = match session.version {
        13.. => ("t.temporal_type", TEMPORAL, GENERATED, PERIOD),
        _ => ("0", "", "''", ""),
    };
    let relation = RELATION
        .replace("{temporal}", temporal)
        .replace("{join}", join);
    let found: Vec<[String; 2]> = session.catalog(&relation, &names).await?;
    let Some([kind, versioned]) = found.into_iter().next() else {
        return Err(missing(session));
    };
    if kind.trim_end() == "V" {
        return programs::module(session, schema, table).await;
    }
    let name = format!("{}.{}", quote(schema), quote(table));
    let parts = PARTS
        .replace("{type}", TYPE)
        .replace("{generated}", generated)
        .replace("{period}", period);
    let parts: Vec<[String; 1]> = session.catalog(&parts, &names).await?;
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    let mut text = format!(
        "{NOTICE}create table {name} (\n  {}\n)",
        parts.join(",\n  ")
    );
    if versioned == "2" {
        let history: Vec<[String; 1]> = session.catalog(HISTORY, &names).await?;
        let history = history.into_iter().flatten().next().unwrap_or_default();
        text.push_str(&format!(
            "\nwith (system_versioning = on (history_table = {history}))"
        ));
    }
    text.push_str(";\n");
    let extras: Vec<[String; 1]> = session.catalog(EXTRAS, &names).await?;
    for statement in extras.into_iter().flatten() {
        text.push_str(&format!("\n{statement};\n"));
    }
    Ok(text)
}

pub(crate) fn missing(session: &MsSession) -> DbError {
    let message = "El objeto ya no existe. Actualiza el árbol.";
    DbError::new(ErrorKind::Server, message, session.state())
}

const RELATION: &str = "\
select o.type, cast({temporal} as varchar(9))
from {db}.sys.objects o
join {db}.sys.schemas s on s.schema_id = o.schema_id
{join}where s.name = {0} and o.name = {1} and o.type in ('U', 'V')";

const TEMPORAL: &str = "\
left join {db}.sys.tables t on t.object_id = o.object_id
";

const GENERATED: &str = "\
case c.generated_always_type
  when 1 then ' generated always as row start' when 2 then ' generated always as row end'
  else '' end + case when c.generated_always_type > 0 and c.is_hidden = 1 then ' hidden' else '' end";

const PERIOD: &str = "\
union all
select 5, 0, 'period for system_time (' + quotename(a.name) + ', ' + quotename(z.name) + ')'
from {db}.sys.periods p
join object on object.object_id = p.object_id
join {db}.sys.columns a on a.object_id = p.object_id and a.column_id = p.start_column_id
join {db}.sys.columns z on z.object_id = p.object_id and z.column_id = p.end_column_id
";

const HISTORY: &str = "\
select quotename(hs.name) + '.' + quotename(h.name)
from {db}.sys.tables o
join {db}.sys.schemas s on s.schema_id = o.schema_id
join {db}.sys.tables h on h.object_id = o.history_table_id
join {db}.sys.schemas hs on hs.schema_id = h.schema_id
where s.name = {0} and o.name = {1}";

/// Columnas y restricciones, en el orden en que se escriben.
const PARTS: &str = "\
with object as (
  select o.object_id from {db}.sys.objects o
  join {db}.sys.schemas s on s.schema_id = o.schema_id
  where s.name = {0} and o.name = {1}
), parts (part, place, text) as (
select 1, c.column_id, quotename(c.name) + case
  when m.definition is not null then
    ' as ' + m.definition + case m.is_persisted when 1 then ' persisted' else '' end
      + case when m.is_persisted = 1 and c.is_nullable = 0 then ' not null' else '' end
  else ' ' + case t.is_user_defined when 1 then quotename(ts.name) + '.' + quotename(t.name)
      else {type} end
    + case when c.collation_name <> db.collation_name
        then ' collate ' + c.collation_name else '' end
    + coalesce(' identity(' + cast(d.seed_value as varchar(40)) + ', '
        + cast(d.increment_value as varchar(40)) + ')', '')
    + case c.is_sparse when 1 then ' sparse' else '' end
    + case c.is_rowguidcol when 1 then ' rowguidcol' else '' end
    + {generated}
    + case c.is_nullable when 1 then '' else ' not null' end
    + coalesce(' constraint ' + quotename(f.name) + ' default ' + f.definition, '')
  end collate database_default
from {db}.sys.columns c
join object on object.object_id = c.object_id
join {db}.sys.types t on t.user_type_id = c.user_type_id
join {db}.sys.schemas ts on ts.schema_id = t.schema_id
join sys.databases db on db.name = {2}
left join {db}.sys.computed_columns m on m.object_id = c.object_id and m.column_id = c.column_id
left join {db}.sys.identity_columns d on d.object_id = c.object_id and d.column_id = c.column_id
left join {db}.sys.default_constraints f on f.object_id = c.default_object_id
union all
select 2, 1 - cast(i.is_primary_key as int),
  'constraint ' + quotename(i.name)
  + case i.is_primary_key when 1 then ' primary key ' else ' unique ' end
  + lower(i.type_desc) collate database_default + ' (' + stuff((
      select ', ' + quotename(c.name) + case k.is_descending_key when 1 then ' desc' else '' end
      from {db}.sys.index_columns k
      join {db}.sys.columns c on c.object_id = k.object_id and c.column_id = k.column_id
      where k.object_id = i.object_id and k.index_id = i.index_id and k.is_included_column = 0
      order by k.key_ordinal
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '') + ')'
from {db}.sys.indexes i
join object on object.object_id = i.object_id
where i.is_primary_key = 1 or i.is_unique_constraint = 1
union all
select 3, f.object_id,
  'constraint ' + quotename(f.name) + ' foreign key (' + stuff((
      select ', ' + quotename(c.name)
      from {db}.sys.foreign_key_columns k
      join {db}.sys.columns c
        on c.object_id = k.parent_object_id and c.column_id = k.parent_column_id
      where k.constraint_object_id = f.object_id
      order by k.constraint_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '')
  + ') references ' + quotename(rs.name) + '.' + quotename(r.name) + ' (' + stuff((
      select ', ' + quotename(c.name)
      from {db}.sys.foreign_key_columns k
      join {db}.sys.columns c
        on c.object_id = k.referenced_object_id and c.column_id = k.referenced_column_id
      where k.constraint_object_id = f.object_id
      order by k.constraint_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '') + ')'
  + case f.delete_referential_action when 1 then ' on delete cascade'
      when 2 then ' on delete set null' when 3 then ' on delete set default' else '' end
  + case f.update_referential_action when 1 then ' on update cascade'
      when 2 then ' on update set null' when 3 then ' on update set default' else '' end
from {db}.sys.foreign_keys f
join object on object.object_id = f.parent_object_id
join {db}.sys.objects r on r.object_id = f.referenced_object_id
join {db}.sys.schemas rs on rs.schema_id = r.schema_id
union all
select 4, k.object_id, 'constraint ' + quotename(k.name) + ' check ' + k.definition
from {db}.sys.check_constraints k
join object on object.object_id = k.parent_object_id
{period})
select text from parts order by part, place";

/// Índices corrientes que no sostienen una restricción.
const EXTRAS: &str = "\
select 'create ' + case i.is_unique when 1 then 'unique ' else '' end
  + lower(i.type_desc) collate database_default + ' index ' + quotename(i.name)
  + ' on ' + quotename(s.name) + '.' + quotename(o.name)
  + coalesce(' (' + stuff((
      select ', ' + quotename(c.name) + case k.is_descending_key when 1 then ' desc' else '' end
      from {db}.sys.index_columns k
      join {db}.sys.columns c on c.object_id = k.object_id and c.column_id = k.column_id
      where k.object_id = i.object_id and k.index_id = i.index_id
        and i.type <> 5 and (k.is_included_column = 0 or i.type = 6)
      order by k.key_ordinal, k.index_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '') + ')', '')
  + coalesce(' include (' + stuff((
      select ', ' + quotename(c.name)
      from {db}.sys.index_columns k
      join {db}.sys.columns c on c.object_id = k.object_id and c.column_id = k.column_id
      where k.object_id = i.object_id and k.index_id = i.index_id
        and i.type in (1, 2) and k.is_included_column = 1
      order by k.index_column_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, '') + ')', '')
  + coalesce(' where ' + i.filter_definition, '')
from {db}.sys.indexes i
join {db}.sys.objects o on o.object_id = i.object_id
join {db}.sys.schemas s on s.schema_id = o.schema_id
where s.name = {0} and o.name = {1} and i.type in (1, 2, 5, 6) and i.is_hypothetical = 0
  and i.is_primary_key = 0 and i.is_unique_constraint = 0
order by i.index_id";
