//! Funciones más usadas de cada motor, con sus argumentos.

use dbv_core::capabilities::{Language, Syntax};

use crate::{
    mongo,
    parts::{Part, parts},
    redis,
    split::{at, statements},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Function {
    pub name: &'static str,
    /// `None` si se escribe sin paréntesis.
    pub arguments: Option<&'static str>,
}

const fn f(name: &'static str, arguments: &'static str) -> Function {
    Function {
        name,
        arguments: Some(arguments),
    }
}

const fn bare(name: &'static str) -> Function {
    Function {
        name,
        arguments: None,
    }
}

#[rustfmt::skip]
const COMMON: &[Function] = &[
    f("abs", "número"), f("avg", "expresión"), f("ceil", "número"),
    f("coalesce", "valor, alternativa, …"), f("concat", "valor, …"),
    f("concat_ws", "separador, valor, …"), f("count", "expresión"),
    bare("current_date"), bare("current_timestamp"), bare("current_user"),
    f("dense_rank", ""), f("exp", "número"), f("first_value", "expresión"),
    f("floor", "número"), f("greatest", "valor, …"), f("lag", "expresión, filas, alternativa"),
    f("last_value", "expresión"), f("lead", "expresión, filas, alternativa"),
    f("least", "valor, …"), f("left", "texto, largo"), f("length", "texto"), f("ln", "número"),
    f("lower", "texto"), f("lpad", "texto, largo, relleno"), f("ltrim", "texto"),
    f("max", "expresión"), f("md5", "texto"), f("min", "expresión"), f("mod", "número, divisor"),
    f("now", ""), f("ntile", "grupos"), f("nullif", "valor, igual_a"),
    f("percent_rank", ""), f("power", "base, exponente"), f("rank", ""),
    f("repeat", "texto, veces"), f("replace", "texto, busca, cambia"), f("reverse", "texto"),
    f("right", "texto, largo"), f("round", "número, decimales"), f("row_number", ""),
    f("rpad", "texto, largo, relleno"), f("rtrim", "texto"), f("sign", "número"),
    f("sqrt", "número"), f("substring", "texto, desde, largo"), f("sum", "expresión"),
    f("trim", "texto"), f("upper", "texto"),
];

#[rustfmt::skip]
const POSTGRES: &[Function] = &[
    f("age", "fecha, desde"), f("array_agg", "expresión"), f("array_length", "lista, dimensión"),
    f("array_to_string", "lista, separador"), f("bool_and", "condición"),
    f("bool_or", "condición"), f("date_part", "'parte', fecha"), f("date_trunc", "'parte', fecha"),
    f("encode", "bytes, 'formato'"), f("extract", "parte from fecha"), f("format", "plantilla, valor, …"),
    f("gen_random_uuid", ""), f("generate_series", "desde, hasta, paso"), f("initcap", "texto"),
    f("json_agg", "expresión"), f("json_build_object", "clave, valor, …"),
    f("jsonb_agg", "expresión"), f("jsonb_array_elements", "jsonb"),
    f("jsonb_build_object", "clave, valor, …"), f("jsonb_each", "jsonb"),
    f("jsonb_object_keys", "jsonb"), f("jsonb_set", "jsonb, ruta, valor, crear"),
    f("nextval", "'secuencia'"), f("pg_size_pretty", "bytes"),
    f("pg_total_relation_size", "'tabla'"), f("percentile_cont", "fracción"), f("random", ""),
    f("regexp_matches", "texto, patrón, opciones"), f("regexp_replace", "texto, patrón, cambia, opciones"),
    f("row_to_json", "fila"), f("split_part", "texto, separador, posición"),
    f("string_agg", "expresión, separador"), f("string_to_array", "texto, separador"),
    f("strpos", "texto, busca"), f("to_char", "valor, 'formato'"), f("to_date", "texto, 'formato'"),
    f("to_json", "valor"), f("to_jsonb", "valor"), f("to_number", "texto, 'formato'"),
    f("to_timestamp", "segundos"), f("to_tsquery", "consulta"), f("to_tsvector", "texto"),
    f("translate", "texto, letras, cambios"), f("trunc", "número, decimales"), f("unnest", "lista"),
    // Supabase
    f("auth.uid", ""), f("auth.jwt", ""), f("auth.role", ""),
];

#[rustfmt::skip]
const MYSQL: &[Function] = &[
    f("char_length", "texto"), f("curdate", ""), f("curtime", ""), f("database", ""),
    f("date", "fecha"), f("date_add", "fecha, interval cantidad unidad"),
    f("date_format", "fecha, 'formato'"), f("date_sub", "fecha, interval cantidad unidad"),
    f("datediff", "fecha, desde"), f("day", "fecha"), f("dayofweek", "fecha"),
    f("field", "valor, lista, …"), f("find_in_set", "texto, lista"), f("format", "número, decimales"),
    f("from_unixtime", "segundos"), f("group_concat", "expresión"), f("hour", "fecha"),
    f("if", "condición, si, si_no"), f("ifnull", "valor, alternativa"), f("instr", "texto, busca"),
    f("json_array", "valor, …"), f("json_arrayagg", "expresión"), f("json_contains", "json, valor, ruta"),
    f("json_extract", "json, 'ruta'"), f("json_object", "clave, valor, …"),
    f("json_objectagg", "clave, valor"), f("json_set", "json, 'ruta', valor"), f("json_unquote", "json"),
    f("last_day", "fecha"), f("last_insert_id", ""), f("locate", "busca, texto"),
    f("minute", "fecha"), f("month", "fecha"), f("monthname", "fecha"), f("quarter", "fecha"),
    f("rand", ""), f("second", "fecha"), f("str_to_date", "texto, 'formato'"),
    f("substring_index", "texto, separador, veces"), f("sysdate", ""), f("time", "fecha"),
    f("timediff", "hora, desde"), f("timestampadd", "unidad, cantidad, fecha"),
    f("timestampdiff", "unidad, desde, hasta"), f("truncate", "número, decimales"),
    f("unix_timestamp", "fecha"), f("uuid", ""), f("week", "fecha"), f("weekday", "fecha"),
    f("year", "fecha"),
];

#[rustfmt::skip]
const SQLSERVER: &[Function] = &[
    f("abs", "número"), f("avg", "expresión"), f("ceiling", "número"), f("charindex", "busca, texto, desde"),
    f("checksum", "valor, …"), f("choose", "posición, valor, …"), f("coalesce", "valor, alternativa, …"),
    f("concat", "valor, …"), f("concat_ws", "separador, valor, …"), f("convert", "tipo, valor, estilo"),
    f("count", "expresión"), f("count_big", "expresión"), bare("current_timestamp"), bare("current_user"),
    f("datalength", "expresión"), f("dateadd", "unidad, cantidad, fecha"),
    f("datediff", "unidad, desde, hasta"), f("datediff_big", "unidad, desde, hasta"),
    f("datefromparts", "año, mes, día"), f("datename", "unidad, fecha"), f("datepart", "unidad, fecha"),
    f("datetrunc", "unidad, fecha"), f("day", "fecha"), f("db_id", "'base'"), f("db_name", "id"),
    f("dense_rank", ""), f("eomonth", "fecha, meses"), f("error_message", ""), f("error_number", ""),
    f("exp", "número"), f("first_value", "expresión"), f("floor", "número"), f("format", "valor, 'formato', 'cultura'"),
    f("getdate", ""), f("getutcdate", ""), f("greatest", "valor, …"), f("hashbytes", "'algoritmo', valor"),
    f("iif", "condición, si, si_no"), f("isdate", "texto"), f("isjson", "texto"),
    f("isnull", "valor, alternativa"), f("isnumeric", "texto"), f("json_modify", "json, 'ruta', valor"),
    f("json_query", "json, 'ruta'"), f("json_value", "json, 'ruta'"), f("lag", "expresión, filas, alternativa"),
    f("last_value", "expresión"), f("lead", "expresión, filas, alternativa"), f("least", "valor, …"),
    f("left", "texto, largo"), f("len", "texto"), f("log", "número, base"), f("lower", "texto"),
    f("ltrim", "texto"), f("max", "expresión"), f("min", "expresión"), f("month", "fecha"), f("newid", ""),
    f("ntile", "grupos"), f("nullif", "valor, igual_a"), f("object_id", "'nombre', 'tipo'"),
    f("object_name", "id"), f("openjson", "json, 'ruta'"), f("patindex", "'%patrón%', texto"),
    f("percent_rank", ""), f("power", "base, exponente"), f("quotename", "nombre, comillas"), f("rand", "semilla"),
    f("rank", ""), f("replace", "texto, busca, cambia"), f("replicate", "texto, veces"), f("reverse", "texto"),
    f("right", "texto, largo"), f("round", "número, decimales"), f("row_number", ""), f("rtrim", "texto"),
    f("scope_identity", ""), f("sign", "número"), f("space", "largo"), f("sqrt", "número"),
    f("stdev", "expresión"), f("string_agg", "expresión, separador"), f("string_split", "texto, separador"),
    f("stuff", "texto, desde, largo, cambia"), f("substring", "texto, desde, largo"), f("sum", "expresión"),
    f("switchoffset", "fecha, zona"), bare("system_user"), f("sysdatetime", ""), f("sysdatetimeoffset", ""),
    f("sysutcdatetime", ""), f("todatetimeoffset", "fecha, zona"), f("translate", "texto, letras, cambios"),
    f("trim", "texto"), f("try_convert", "tipo, valor, estilo"), f("upper", "texto"), f("year", "fecha"),
];

/// Tipos que se sugieren detrás de `::` y en `cast(… as …)`.
#[rustfmt::skip]
const POSTGRES_TYPES: &[&str] = &[
    "bigint", "boolean", "bytea", "char", "date", "double precision", "inet", "integer",
    "interval", "json", "jsonb", "numeric", "real", "smallint", "text", "time", "timestamp",
    "timestamptz", "uuid", "varchar", "xml",
];

#[rustfmt::skip]
const MYSQL_TYPES: &[&str] = &[
    "binary", "char", "date", "datetime", "decimal", "double", "float", "json", "nchar",
    "signed", "time", "unsigned", "year",
];

#[rustfmt::skip]
const SQLSERVER_TYPES: &[&str] = &[
    "bigint", "binary", "bit", "char", "date", "datetime", "datetime2", "datetimeoffset", "decimal",
    "float", "int", "json", "money", "nchar", "numeric", "nvarchar", "nvarchar(max)", "real",
    "smalldatetime", "smallint", "smallmoney", "sql_variant", "time", "tinyint", "uniqueidentifier",
    "varbinary", "varchar", "varchar(max)", "xml",
];

pub fn functions(syntax: &Syntax) -> impl Iterator<Item = &'static Function> {
    let own = match (syntax.dollar_quotes, syntax.backticks) {
        (true, _) => POSTGRES,
        (_, true) => MYSQL,
        _ => &[],
    };
    // Muchas de las comunes no existen en SQL Server.
    let (common, own) = match syntax.brackets {
        true => (SQLSERVER, &[][..]),
        false => (COMMON, own),
    };
    common.iter().chain(own)
}

pub fn types(syntax: &Syntax) -> &'static [&'static str] {
    if syntax.brackets {
        SQLSERVER_TYPES
    } else if syntax.backticks {
        MYSQL_TYPES
    } else {
        POSTGRES_TYPES
    }
}

/// Las que se llaman así, sin distinguir mayúsculas.
pub fn function(name: &str, syntax: &Syntax) -> Option<Function> {
    if syntax.language == Language::MongoDb {
        return mongo::function(name);
    }
    if syntax.language == Language::Redis {
        return redis::function(name);
    }
    let mut all = functions(syntax).copied();
    all.find(|function| function.name.eq_ignore_ascii_case(name))
}

/// La función entre cuyos paréntesis está el cursor, y qué argumento se está escribiendo.
pub fn call(text: &str, cursor: usize, syntax: &Syntax) -> Option<(Function, usize)> {
    if syntax.language == Language::MongoDb {
        return mongo::call(text, cursor);
    }
    if syntax.language == Language::Redis {
        return redis::call(text, cursor);
    }
    let all = statements(text, syntax);
    let range = all[at(&all, cursor)?].clone();
    let inside = range.start..range.end.max(cursor);
    let parts: Vec<Part<'_>> = parts(text, inside, syntax)
        .take_while(|part| part.range.start < cursor)
        .filter(|part| !part.is_space())
        .collect();
    let (mut depth, mut argument) = (0, 0);
    for (index, part) in parts.iter().enumerate().rev() {
        match part.text {
            ")" => depth += 1,
            "(" if depth > 0 => depth -= 1,
            "(" => {
                let (name, before) = parts[..index].split_last()?;
                let schema = match before {
                    [.., schema, dot] if dot.text == "." => format!("{}.", schema.text),
                    _ => String::new(),
                };
                let found = function(&format!("{schema}{}", name.text), syntax)?;
                return name.word.then_some((found, argument));
            }
            "," if depth == 0 => argument += 1,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_around_the_cursor() {
        for (text, expected) in [
            ("select round(|", Some(("round", 0))),
            ("select round(a, |) from t", Some(("round", 1))),
            ("select round(f(a, b), |", Some(("round", 1))),
            ("select round(coalesce(a, |", Some(("coalesce", 1))),
            ("select auth.uid(|)", Some(("auth.uid", 0))),
            ("select round(a)|", None),
            ("select a from t where a in (1, |", None),
            ("select 'round(|'", None),
            ("select \"round\"(|", None),
        ] {
            let cursor = text.find('|').unwrap();
            let found = call(&text.replacen('|', "", 1), cursor, &Syntax::POSTGRES);
            let found = found.map(|(function, argument)| (function.name, argument));
            assert_eq!(found, expected, "{text}");
        }
    }
}
