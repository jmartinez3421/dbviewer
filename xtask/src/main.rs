//! - `cargo xtask check-deps`: hace cumplir la dirección de dependencias de la arquitectura.
//! - `cargo xtask package`: crea el instalador de la aplicación para este Mac.
//! - `cargo xtask package --universal`: crea el que se publica, para cualquier Mac.
//! - `cargo xtask sign`: firma el instalador creado, con la clave de `FERROQUERY_UPDATE_KEY`.
//! - `cargo xtask update-key`: crea la clave con la que se firman las versiones.

mod package;
mod sign;

use std::{collections::BTreeSet, process::ExitCode};

/// Módulos propios de los que puede depender cada módulo.
const ALLOWED: &[(&str, &[&str])] = &[
    ("dbv-core", &[]),
    ("dbv-mql", &[]),
    ("dbv-rql", &[]),
    ("dbv-sql", &["dbv-core", "dbv-mql", "dbv-rql"]),
    ("dbv-transport", &["dbv-core"]),
    ("dbv-driver-postgres", &["dbv-core", "dbv-transport"]),
    ("dbv-driver-mysql", &["dbv-core", "dbv-transport"]),
    ("dbv-driver-sqlserver", &["dbv-core", "dbv-transport"]),
    (
        "dbv-driver-mongodb",
        &["dbv-core", "dbv-mql", "dbv-transport"],
    ),
    (
        "dbv-driver-redis",
        &["dbv-core", "dbv-rql", "dbv-transport"],
    ),
    ("dbv-driver-mock", &["dbv-core"]),
    ("dbv-storage", &["dbv-core"]),
    ("dbv-update", &[]),
    ("dbv-app", &["dbv-core", "dbv-mql", "dbv-rql", "dbv-sql"]),
    (
        "dbv-ui",
        &[
            "dbv-app",
            "dbv-core",
            "dbv-driver-mock",
            "dbv-driver-mongodb",
            "dbv-driver-mysql",
            "dbv-driver-sqlserver",
            "dbv-driver-postgres",
            "dbv-driver-redis",
            "dbv-sql",
            "dbv-storage",
            "dbv-transport",
            "dbv-update",
        ],
    ),
];

/// Devuelve un mensaje por cada dependencia no permitida de `package`.
///
/// Las dependencias de desarrollo también cuentan, salvo el conector simulado,
/// que existe para probar los demás módulos.
fn violations<'a>(package: &str, deps: impl IntoIterator<Item = (&'a str, bool)>) -> Vec<String> {
    let Some((_, allowed)) = ALLOWED.iter().find(|(name, _)| *name == package) else {
        return if package.starts_with("dbv-") {
            vec![format!("{package}: falta en la tabla ALLOWED de xtask")]
        } else {
            Vec::new()
        };
    };
    let forbidden: BTreeSet<&str> = deps
        .into_iter()
        .filter(|(dep, dev)| !(*dev && *dep == "dbv-driver-mock"))
        .map(|(dep, _)| dep)
        .filter(|dep| {
            let own = dep.starts_with("dbv-") && !allowed.contains(dep);
            let ui = dep.starts_with("gpui") && package != "dbv-ui";
            own || ui
        })
        .collect();
    forbidden
        .into_iter()
        .map(|dep| format!("{package} no puede depender de {dep}"))
        .collect()
}

fn check_deps() -> Result<(), String> {
    let metadata = cargo_metadata::MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|error| error.to_string())?;
    let problems: Vec<String> = metadata
        .packages
        .iter()
        .flat_map(|package| {
            let deps = package.dependencies.iter().map(|dep| {
                let dev = dep.kind == cargo_metadata::DependencyKind::Development;
                (dep.name.as_str(), dev)
            });
            violations(package.name.as_str(), deps)
        })
        .collect();
    if problems.is_empty() {
        println!("Dependencias correctas.");
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["check-deps"] => check_deps(),
        ["package"] => package::run(false),
        ["package", "--universal"] => package::run(true),
        ["sign"] => sign::run(),
        ["update-key"] => sign::create_key(),
        _ => Err("Uso: cargo xtask check-deps | package [--universal] | sign | update-key".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::violations;

    #[test]
    fn core_rejects_ui_and_drivers() {
        let found = violations(
            "dbv-core",
            [("gpui-kit", false), ("dbv-driver-mysql", false)],
        );
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn allowed_dependencies_pass() {
        assert!(violations("dbv-sql", [("dbv-core", false), ("serde", false)]).is_empty());
        assert!(violations("dbv-app", [("dbv-driver-mock", true)]).is_empty());
    }

    #[test]
    fn mock_driver_is_only_allowed_in_tests() {
        assert_eq!(violations("dbv-app", [("dbv-driver-mock", false)]).len(), 1);
    }

    #[test]
    fn unknown_own_module_must_be_registered() {
        assert_eq!(violations("dbv-nuevo", []).len(), 1);
    }
}
