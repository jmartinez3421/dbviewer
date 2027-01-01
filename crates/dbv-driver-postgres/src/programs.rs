//! Funciones, procedimientos y disparadores.
//!
//! Varias funciones pueden llamarse igual, así que su nombre incluye los parámetros.

use dbv_core::{
    connector::{DbResult, Program, ProgramKind, Session as _},
    error::{DbError, ErrorKind},
};

use crate::{ddl::missing, session::PgSession};

pub(crate) async fn routines(session: &mut PgSession, parent: &[String]) -> DbResult<Vec<Program>> {
    let [schema] = parent else {
        return Ok(Vec::new());
    };
    let rows = session.query(ROUTINES, &[schema]).await?;
    let routine = |row: &tokio_postgres::Row| Program {
        name: row.get(0),
        kind: match row.get(1) {
            true => ProgramKind::Procedure,
            false => ProgramKind::Function,
        },
        detail: row.get(2),
        enabled: true,
    };
    Ok(rows.iter().map(routine).collect())
}

pub(crate) async fn triggers(session: &mut PgSession, object: &[String]) -> DbResult<Vec<Program>> {
    let [schema, table] = object else {
        return Ok(Vec::new());
    };
    let rows = session.query(TRIGGERS, &[schema, table]).await?;
    let trigger = |row: &tokio_postgres::Row| Program {
        name: row.get(0),
        kind: ProgramKind::Trigger,
        detail: row.get(1),
        enabled: row.get(2),
    };
    Ok(rows.iter().map(trigger).collect())
}

pub(crate) async fn source(
    session: &mut PgSession,
    kind: ProgramKind,
    path: &[String],
) -> DbResult<String> {
    let rows = match (kind, path) {
        (ProgramKind::Trigger, [schema, table, name]) => {
            session
                .query(TRIGGER_SOURCE, &[schema, table, name])
                .await?
        }
        (ProgramKind::Function | ProgramKind::Procedure, [schema, name]) => {
            session.query(ROUTINE_SOURCE, &[schema, name]).await?
        }
        _ => Vec::new(),
    };
    let Some(row) = rows.first() else {
        return Err(missing(session));
    };
    row.get::<_, Option<String>>(0).ok_or_else(|| {
        DbError::new(
            ErrorKind::Unsupported,
            "Todavía no se puede mostrar el DDL de una función de agregado.",
            session.state(),
        )
    })
}

const ROUTINES: &str = "\
select p.proname::text || '(' || pg_catalog.pg_get_function_identity_arguments(p.oid) || ')',
  p.prokind = 'p', coalesce(pg_catalog.pg_get_function_result(p.oid), '')
from pg_catalog.pg_proc p
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
where n.nspname = $1::text::name
order by p.proname, 1";

const ROUTINE_SOURCE: &str = "\
select case when p.prokind <> 'a' then
  rtrim(pg_catalog.pg_get_functiondef(p.oid), E'\\n') || E';\\n' end
from pg_catalog.pg_proc p
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
where n.nspname = $1::text::name
  and p.proname::text || '(' || pg_catalog.pg_get_function_identity_arguments(p.oid) || ')' = $2";

// Los bits de `tgtype` están en `catalog/pg_trigger.h`.
const TRIGGERS: &str = "\
select t.tgname::text,
  case when t.tgtype & 2 > 0 then 'before ' when t.tgtype & 64 > 0 then 'instead of '
    else 'after ' end
  || concat_ws(' or ', case when t.tgtype & 4 > 0 then 'insert' end,
    case when t.tgtype & 8 > 0 then 'delete' end, case when t.tgtype & 16 > 0 then 'update' end,
    case when t.tgtype & 32 > 0 then 'truncate' end)
  || ' execute ' || t.tgfoid::regproc::text,
  t.tgenabled <> 'D'
from pg_catalog.pg_trigger t
join pg_catalog.pg_class c on c.oid = t.tgrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where n.nspname = $1::text::name and c.relname = $2::text::name and not t.tgisinternal
order by t.tgname";

/// El estado no forma parte de la creación: si no es el normal, va en otra sentencia.
const TRIGGER_SOURCE: &str = "\
select pg_catalog.pg_get_triggerdef(t.oid) || E';\\n' || case when t.tgenabled = 'O' then '' else
  E'\\nalter table ' || t.tgrelid::regclass::text || case t.tgenabled
    when 'D' then ' disable' when 'R' then ' enable replica' else ' enable always' end
  || ' trigger ' || quote_ident(t.tgname) || E';\\n' end
from pg_catalog.pg_trigger t
join pg_catalog.pg_class c on c.oid = t.tgrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where n.nspname = $1::text::name and c.relname = $2::text::name
  and t.tgname = $3::text::name and not t.tgisinternal";
