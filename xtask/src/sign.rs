//! Firma de las versiones publicadas.
//!
//! La clave privada solo está en los secretos de GitHub Actions. La pública va en
//! el repositorio y dentro de la aplicación, que no instala nada sin esa firma.

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use dbv_update::{ANNOUNCEMENT, Release, Signer, Version, from_hex, to_hex};

use crate::package::PACKAGE;

const SECRET: &str = "FERROQUERY_UPDATE_KEY";
const PUBLIC_KEY: &str = "crates/dbv-ui/macos/update.pub";

/// El anuncio del instalador. Falla si la aplicación instalada no lo aceptaría.
fn announce(
    signer: &Signer,
    public_key: &str,
    version: Version,
    installer: &Path,
) -> Result<Vec<u8>, String> {
    let file = fs::File::open(installer)
        .map_err(|_| "Falta el instalador: créalo con cargo xtask package --universal.")?;
    let release = Release::describe(version, file).map_err(|error| error.to_string())?;
    let announcement = signer.announce(&release);
    let public_key = from_hex(public_key.trim()).unwrap_or_default();
    Release::verify(&announcement, &public_key)
        .map_err(|_| format!("La clave de {SECRET} no es la de {PUBLIC_KEY}."))?;
    Ok(announcement)
}

pub fn run() -> Result<(), String> {
    let secret = std::env::var(SECRET).map_err(|_| format!("Falta la clave en {SECRET}."))?;
    let signer = Signer::parse(&secret).map_err(|error| error.to_string())?;
    let metadata = cargo_metadata::MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|error| error.to_string())?;
    let package = metadata
        .packages
        .iter()
        .find(|package| package.name.as_str() == PACKAGE)
        .ok_or("No se encontró el módulo de la interfaz.")?;
    let version = package.version.to_string().parse::<Version>();
    let version = version.map_err(|error| error.to_string())?;
    let public_key = metadata.workspace_root.as_std_path().join(PUBLIC_KEY);
    let public_key = fs::read_to_string(public_key).map_err(|error| error.to_string())?;
    let output = metadata.target_directory.as_std_path().join("package");
    let announcement = announce(
        &signer,
        &public_key,
        version,
        &output.join("Ferroquery.dmg"),
    )?;
    let path = output.join(ANNOUNCEMENT);
    fs::write(&path, announcement).map_err(|error| error.to_string())?;
    println!("Versión {version} firmada en {}", path.display());
    Ok(())
}

/// Guarda la clave privada en GitHub sin enseñarla y la pública en el repositorio.
pub fn create_key() -> Result<(), String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let (signer, secret) = Signer::generate().map_err(|error| error.to_string())?;
    let mut gh = Command::new("gh")
        .args(["secret", "set", SECRET])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| "Hace falta la orden gh de GitHub, con la sesión iniciada.")?;
    let sent = gh
        .stdin
        .take()
        .expect("tiene entrada")
        .write_all(secret.as_bytes());
    let status = gh.wait().map_err(|error| error.to_string())?;
    if sent.is_err() || !status.success() {
        return Err("GitHub no aceptó la clave. No se ha cambiado nada.".into());
    }
    let public_key = to_hex(signer.public_key()) + "\n";
    fs::write(root.join(PUBLIC_KEY), public_key).map_err(|error| error.to_string())?;
    println!("Clave guardada en GitHub. Falta subir {PUBLIC_KEY} al repositorio.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_key_of_the_application_can_sign() {
        let installer = std::env::current_exe().unwrap();
        let version = "1.2.3".parse().unwrap();
        let signer = Signer::generate().unwrap().0;
        let public_key = to_hex(signer.public_key());
        assert!(announce(&signer, &public_key, version, &installer).is_ok());
        let other = Signer::generate().unwrap().0;
        assert!(announce(&other, &public_key, version, &installer).is_err());
    }
}
