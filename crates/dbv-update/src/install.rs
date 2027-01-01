//! Descarga de una versión y cambio de la aplicación instalada por ella.
//!
//! Usa los programas que trae macOS: `curl`, `hdiutil` y `ditto`.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use tokio::process::Command;

use crate::{
    UpdateError,
    release::{ANNOUNCEMENT, Release, Version},
};

const INSTALLER: &str = "Ferroquery.dmg";
/// Junto a la aplicación, para que el cambio sea solo de nombre.
const STAGING: &str = ".ferroquery-update";
const PROGRESS_STEP: Duration = Duration::from_millis(200);

/// Dónde se publican las versiones y con qué clave se firman.
#[derive(Debug, Clone)]
pub struct Feed {
    /// Dirección de las publicaciones, sin la barra final.
    pub address: String,
    pub public_key: Vec<u8>,
}

impl Feed {
    /// La última versión, si es posterior a `current`.
    pub async fn newer_than(&self, current: Version) -> Result<Option<Release>, UpdateError> {
        let address = format!("{}/latest/download/{ANNOUNCEMENT}", self.address);
        let output = self
            .curl(&address)
            .args(["--max-time", "30", "--max-filesize", "65536"])
            .output()
            .await;
        let output = finished(output).map_err(|_| {
            UpdateError::new(
                "No se pudo buscar la última versión. Comprueba tu conexión a internet.",
            )
        })?;
        let release = Release::verify(&output.stdout, &self.public_key)?;
        Ok((release.version > current).then_some(release))
    }

    async fn download(
        &self,
        release: &Release,
        to: &Path,
        progress: impl Fn(u8),
    ) -> Result<(), UpdateError> {
        let address = format!("{}/download/v{}/{INSTALLER}", self.address, release.version);
        let mut curl = self.curl(&address);
        // Sin límite de tiempo, pero se rinde si deja de llegar.
        curl.args(["--speed-limit", "1", "--speed-time", "60"])
            .arg("--max-filesize")
            .arg(release.size.to_string())
            .arg("--output")
            .arg(to);
        let download = curl.output();
        tokio::pin!(download);
        let output = loop {
            match tokio::time::timeout(PROGRESS_STEP, &mut download).await {
                Ok(output) => break output,
                Err(_) => {
                    let received = fs::metadata(to).map_or(0, |file| file.len());
                    let percent = received.saturating_mul(100) / release.size.max(1);
                    progress(u8::try_from(percent.min(100)).unwrap_or(100));
                }
            }
        };
        finished(output)
            .map_err(|_| UpdateError::new("No se pudo descargar la versión nueva."))
            .map(drop)
    }

    /// Solo HTTPS, también después de una redirección.
    fn curl(&self, address: &str) -> Command {
        // Las pruebas publican en una carpeta.
        let protocol = if self.address.starts_with("file:") {
            "=file"
        } else {
            "=https"
        };
        let mut curl = Command::new("curl");
        // `--disable` ignora el `.curlrc` del usuario y debe ir delante.
        curl.args(["--disable", "--silent", "--fail", "--location"])
            .args(["--proto", protocol, "--connect-timeout", "20"])
            .arg(address)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        curl
    }
}

/// La aplicación instalada, `…/Ferroquery.app`.
#[derive(Debug, Clone)]
pub struct Bundle(PathBuf);

/// Una versión descargada y comprobada, a falta de ponerla en su sitio.
#[derive(Debug)]
pub struct Staged {
    bundle: PathBuf,
    staging: PathBuf,
}

impl Bundle {
    /// La aplicación a la que pertenece este programa. No hay ninguna si se
    /// ejecuta suelto, como con `cargo run`.
    pub fn containing(program: &Path) -> Option<Self> {
        let bundle = program.parent()?.parent()?.parent()?;
        let inside = program.strip_prefix(bundle).ok()?.parent()?;
        let is_bundle = inside == Path::new("Contents/MacOS")
            && bundle
                .extension()
                .is_some_and(|extension| extension == "app");
        is_bundle.then(|| Self(bundle.to_owned()))
    }

    fn staging(&self) -> PathBuf {
        self.0.with_file_name(STAGING)
    }

    /// Borra lo que quedara de una actualización anterior.
    pub fn clean(&self) {
        let _ = fs::remove_dir_all(self.staging());
    }

    /// Descarga la versión, la comprueba y la deja lista para instalar. `progress`
    /// recibe el porcentaje descargado.
    pub async fn stage(
        &self,
        feed: &Feed,
        release: &Release,
        progress: impl Fn(u8),
    ) -> Result<Staged, UpdateError> {
        // macOS abre desde una copia de solo lectura lo que no está instalado.
        let temporary = self
            .0
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation");
        if temporary || self.0.starts_with("/Volumes") {
            return Err(UpdateError::new(
                "Arrastra Ferroquery a Aplicaciones y ábrela desde allí para poder actualizarla.",
            ));
        }
        let staging = self.staging();
        self.clean();
        fs::create_dir(&staging).map_err(|_| {
            let folder = self.0.parent().unwrap_or(&self.0).display();
            UpdateError::new(format!(
                "No tienes permiso para cambiar aplicaciones en {folder}."
            ))
        })?;
        // Si algo falla o se cancela, no queda nada.
        let staged = Staged {
            bundle: self.0.clone(),
            staging,
        };
        let installer = staged.staging.join(INSTALLER);
        feed.download(release, &installer, progress).await?;
        staged.unpack(release, installer).await?;
        Ok(staged)
    }
}

impl Staged {
    fn next(&self) -> PathBuf {
        self.staging.join("Ferroquery.app")
    }

    async fn unpack(&self, release: &Release, installer: PathBuf) -> Result<(), UpdateError> {
        let broken = || UpdateError::new("La descarga no coincide con la versión publicada.");
        let (expected, file) = (release.clone(), installer.clone());
        let matches = move || expected.matches(fs::File::open(file)?);
        let matches = tokio::task::spawn_blocking(matches).await;
        if !matches!(matches, Ok(Ok(true))) {
            return Err(broken());
        }

        let unpacked = || UpdateError::new("No se pudo abrir la versión descargada.");
        let volume = self.staging.join("disco");
        let mut attach = Command::new("hdiutil");
        attach
            .args(["attach", "-quiet", "-nobrowse", "-readonly", "-noautoopen"])
            .arg("-mountpoint")
            .args([&volume, &installer]);
        attach.stdin(Stdio::null()).kill_on_drop(true);
        finished(attach.output().await).map_err(|_| unpacked())?;
        let mut copy = Command::new("ditto");
        copy.arg(volume.join("Ferroquery.app")).arg(self.next());
        copy.kill_on_drop(true);
        let copied = finished(copy.output().await);
        detach(&volume);
        copied.map_err(|_| unpacked())?;
        let _ = fs::remove_file(installer);

        // Arranca en este Mac y es la versión anunciada: no cambia la que funciona
        // por una que no se abre.
        let mut trial = Command::new(self.next().join("Contents/MacOS/Ferroquery"));
        trial
            .arg("--version")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let trial = tokio::time::timeout(Duration::from_secs(60), trial.output()).await;
        let version = trial
            .ok()
            .and_then(|output| finished(output).ok())
            .and_then(|output| String::from_utf8(output.stdout).ok());
        if version.as_deref().map(str::trim) != Some(release.version.to_string().as_str()) {
            return Err(UpdateError::new(
                "La versión nueva no funciona en este Mac.",
            ));
        }
        Ok(())
    }

    /// Pone la versión nueva en el lugar de la instalada. Si no puede, deja la que
    /// había.
    pub fn install(&self) -> Result<(), UpdateError> {
        let previous = self.staging.join("anterior.app");
        let swapped = fs::rename(&self.bundle, &previous).and_then(|()| {
            fs::rename(self.next(), &self.bundle).inspect_err(|_| {
                let _ = fs::rename(&previous, &self.bundle);
            })
        });
        swapped.map_err(|error| {
            let reason = match error.kind() {
                io::ErrorKind::PermissionDenied => {
                    "macOS no lo permite. Actívalo en Ajustes del Sistema > Privacidad y \
                     seguridad > Gestión de apps, o instala la versión nueva a mano."
                        .to_owned()
                }
                _ => error.to_string(),
            };
            UpdateError::new(format!("No se pudo cambiar la aplicación: {reason}"))
        })
    }

    /// Abre la aplicación en cuanto termine este proceso.
    pub fn open_after_exit(&self) -> Result<(), UpdateError> {
        let script = r#"while kill -0 "$1" 2>/dev/null; do sleep 0.1; done; exec open "$2""#;
        std::process::Command::new("/bin/sh")
            .args(["-c", script, "sh"])
            .arg(std::process::id().to_string())
            .arg(&self.bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(drop)
            .map_err(|_| {
                UpdateError::new("Ferroquery está actualizada. Ciérrala y vuelve a abrirla.")
            })
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let volume = self.staging.join("disco");
        if volume.join("Ferroquery.app").exists() {
            detach(&volume);
        }
        // Si el cambio se quedó a medias, ahí está la única copia que funciona.
        if self.bundle.exists() {
            let _ = fs::remove_dir_all(&self.staging);
        }
    }
}

fn detach(volume: &Path) {
    let _ = std::process::Command::new("hdiutil")
        .args(["detach", "-quiet", "-force"])
        .arg(volume)
        .status();
}

/// La salida de un programa que terminó bien.
fn finished(output: io::Result<Output>) -> io::Result<Output> {
    let output = output?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(output.status.to_string()))
    }
}
