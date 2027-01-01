//! Empaqueta la aplicación como `Ferroquery.app`, dentro de un disco que se
//! abre para arrastrarla a Aplicaciones.
//!
//! La firma es local, sin cuenta de desarrollador: sirve en el Mac que la crea.

use std::{fs, path::Path, process::Command};

const PACKAGE: &str = "dbv-ui";

/// Ejecuta una orden y falla si no termina bien.
fn run_command(command: &mut Command) -> Result<(), String> {
    let name = command.get_program().to_string_lossy().into_owned();
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{name} falló ({status})")),
        Err(error) => Err(format!("No se pudo ejecutar {name}: {error}")),
    }
}

/// Crea `Ferroquery.app` en `folder`, todavía sin firmar.
fn assemble(folder: &Path, source: &Path, binary: &Path, version: &str) -> std::io::Result<()> {
    let contents = folder.join("Ferroquery.app/Contents");
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::create_dir_all(contents.join("Resources"))?;
    let info = fs::read_to_string(source.join("Info.plist"))?;
    fs::write(
        contents.join("Info.plist"),
        info.replace("{version}", version),
    )?;
    fs::copy(
        source.join("Ferroquery.icns"),
        contents.join("Resources/Ferroquery.icns"),
    )?;
    fs::copy(binary, contents.join("MacOS/Ferroquery"))?;
    Ok(())
}

pub fn run() -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("El instalador solo se puede crear en un Mac.".into());
    }
    let metadata = cargo_metadata::MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|error| error.to_string())?;
    let package = metadata
        .packages
        .iter()
        .find(|package| package.name.as_str() == PACKAGE)
        .ok_or("No se encontró el módulo de la interfaz.")?;
    let root = metadata.workspace_root.as_std_path();
    let target = metadata.target_directory.as_std_path();

    println!("Compilando Ferroquery. La primera vez tarda varios minutos.");
    run_command(
        Command::new(env!("CARGO"))
            .args(["build", "--release", "--locked", "--package", PACKAGE])
            .current_dir(root),
    )?;

    // Se rehace entero: así no queda nada de una versión anterior.
    let output = target.join("package");
    let volume = output.join("Ferroquery");
    if volume.exists() {
        fs::remove_dir_all(&volume).map_err(|error| error.to_string())?;
    }
    assemble(
        &volume,
        &root.join("crates/dbv-ui/macos"),
        &target.join("release").join(PACKAGE),
        &package.version.to_string(),
    )
    .map_err(|error| format!("No se pudo montar la aplicación: {error}"))?;
    run_command(
        Command::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(volume.join("Ferroquery.app")),
    )?;
    run_command(
        Command::new("ln")
            .args(["-s", "/Applications"])
            .arg(volume.join("Aplicaciones")),
    )?;

    let disk = output.join("Ferroquery.dmg");
    run_command(
        Command::new("hdiutil")
            .args(["create", "-quiet", "-ov", "-format", "UDZO"])
            .args(["-volname", "Ferroquery", "-srcfolder"])
            .arg(&volume)
            .arg(&disk),
    )?;
    println!("Instalador creado en {}", disk.display());
    println!("Arrastra Ferroquery a Aplicaciones en la ventana que se abre.");
    run_command(Command::new("open").arg(&disk))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::assemble;

    #[test]
    fn the_bundle_has_every_part_and_the_version() {
        let folder = std::env::temp_dir().join(format!("ferroquery-{}", std::process::id()));
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/dbv-ui/macos");
        assemble(&folder, &source, &std::env::current_exe().unwrap(), "1.2.3").unwrap();
        let contents = folder.join("Ferroquery.app/Contents");
        let info = std::fs::read_to_string(contents.join("Info.plist")).unwrap();
        assert!(info.contains("<string>1.2.3</string>") && !info.contains('{'));
        let icon = std::fs::read(contents.join("Resources/Ferroquery.icns")).unwrap();
        assert!(icon.starts_with(b"icns"));
        assert!(contents.join("MacOS/Ferroquery").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
