//! Funciones, procedimientos y disparadores.

use dbv_core::{
    connector::{DbResult, Program, ProgramKind, Session as _},
    error::{DbError, ErrorKind},
};

use crate::{
    ddl::missing,
    session::{MsSession, TYPE},
    text::{path, quote},
};

pub(crate) async fn routines(session: &mut MsSession, parent: &[String]) -> DbResult<Vec<Program>> {
    let [schema] = parent else {
        return Ok(Vec::new());
    };
    let text = ROUTINES.replace("{type}", TYPE);
    let rows = session.catalog(&text, &[schema]).await?;
    let routines = rows.into_iter().map(|[name, kind, detail]| Program {
        name,
        kind: match kind.trim_end() {
            "P" | "PC" => ProgramKind::Procedure,
            _ => ProgramKind::Function,
        },
        detail,
        enabled: true,
    });
    Ok(routines.collect())
}

pub(crate) async fn triggers(session: &mut MsSession, object: &[String]) -> DbResult<Vec<Program>> {
    let [schema, table] = object else {
        return Ok(Vec::new());
    };
    let rows = session.catalog(TRIGGERS, &[schema, table]).await?;
    let triggers = rows.into_iter().map(|[name, detail, disabled]| Program {
        name,
        kind: ProgramKind::Trigger,
        detail,
        enabled: disabled == "0",
    });
    Ok(triggers.collect())
}

pub(crate) async fn source(
    session: &mut MsSession,
    kind: ProgramKind,
    object: &[String],
) -> DbResult<String> {
    // Un disparador es del esquema de su tabla.
    let (Some(schema), Some(name)) = (object.first(), object.last()) else {
        return Err(missing(session));
    };
    let text = module(session, schema, name).await?;
    let [table, name] = match (kind, object) {
        (ProgramKind::Trigger, [_, table, name]) => [table, name],
        _ => return Ok(text),
    };
    let triggers = triggers(session, &[schema.clone(), table.clone()]).await?;
    let enabled = triggers
        .iter()
        .all(|found| found.name != *name || found.enabled);
    // El estado no forma parte de la creación, que además debe ir sola en su lote.
    Ok(match enabled {
        true => text,
        false => format!(
            "{text}\ngo\n\ndisable trigger {} on {};\n",
            path(&[schema.clone(), name.clone()]),
            path(&[schema.clone(), table.clone()])
        ),
    })
}

/// Texto con el que se creó una vista, una función, un procedimiento o un disparador.
pub(crate) async fn module(session: &mut MsSession, schema: &str, name: &str) -> DbResult<String> {
    let rows = session.catalog(MODULE, &[schema, name]).await?;
    let Some([text, ansi_nulls, quoted]) = rows.into_iter().next() else {
        return Err(missing(session));
    };
    if text.is_empty() {
        let message = format!(
            "SQL Server no deja ver el código de {}: está cifrado, es de .NET o falta permiso.",
            quote(name)
        );
        return Err(DbError::new(ErrorKind::Server, message, session.state()));
    }
    // Se guardan con el código y cambian lo que significa. Lo normal es que estén activadas.
    let mut settings = String::new();
    for (option, value) in [("ansi_nulls", ansi_nulls), ("quoted_identifier", quoted)] {
        if value == "0" {
            settings.push_str(&format!("set {option} off\ngo\n"));
        }
    }
    Ok(format!("{settings}{}\n", text.trim()))
}

const ROUTINES: &str = "\
select o.name, o.type,
  '(' + coalesce(stuff((
      select ', ' + c.name + ' ' + {type}
        + case c.is_output when 1 then ' output' else '' end
      from {db}.sys.parameters c
      join {db}.sys.types t on t.user_type_id = c.user_type_id
      where c.object_id = o.object_id and c.parameter_id > 0
      order by c.parameter_id
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, ''), '') + ')'
  + case when o.type in ('IF', 'TF', 'FT') then ' returns table' else coalesce((
      select ' returns ' + {type}
      from {db}.sys.parameters c
      join {db}.sys.types t on t.user_type_id = c.user_type_id
      where c.object_id = o.object_id and c.parameter_id = 0), '') end
from {db}.sys.objects o
join {db}.sys.schemas s on s.schema_id = o.schema_id
where s.name = {0} and o.is_ms_shipped = 0
  and o.type in ('P', 'PC', 'FN', 'IF', 'TF', 'FS', 'FT', 'AF')
order by o.name";

const TRIGGERS: &str = "\
select r.name,
  case r.is_instead_of_trigger when 1 then 'instead of ' else 'after ' end + stuff((
      select ', ' + lower(e.type_desc)
      from {db}.sys.trigger_events e
      where e.object_id = r.object_id
      order by e.type
      for xml path(''), type).value('.', 'nvarchar(max)'), 1, 2, ''),
  r.is_disabled
from {db}.sys.triggers r
join {db}.sys.objects o on o.object_id = r.parent_id
join {db}.sys.schemas s on s.schema_id = o.schema_id
where s.name = {0} and o.name = {1}
order by r.name";

const MODULE: &str = "\
select m.definition, m.uses_ansi_nulls, m.uses_quoted_identifier
from {db}.sys.objects o
join {db}.sys.schemas s on s.schema_id = o.schema_id
left join {db}.sys.sql_modules m on m.object_id = o.object_id
where s.name = {0} and o.name = {1}";
