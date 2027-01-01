//! Servidor SSH local y desechable. Usa los programas `sshd` y `ssh-keygen` de
//! OpenSSH, presentes en macOS y en la mayoría de sistemas Linux.

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::Duration,
};

use dbv_core::connector::{Tunnel, TunnelAuth};
use tempfile::TempDir;

/// Contraseña de la clave [`Sshd::protected_key`].
pub const PASSPHRASE: &str = "frase de paso";

/// Se detiene al descartarlo.
pub struct Sshd {
    process: Child,
    directory: TempDir,
    port: u16,
}

impl Sshd {
    /// Arranca un servidor que solo acepta al usuario actual y sus claves de prueba.
    ///
    /// # Panics
    ///
    /// Si falta OpenSSH o el servidor no arranca.
    pub fn start() -> Self {
        let directory = tempfile::tempdir().expect("carpeta temporal");
        let path = |name: &str| directory.path().join(name);
        generate_key(&path("host"), "ed25519", "");
        generate_key(&path("plain"), "ed25519", "");
        generate_key(&path("protected"), "ed25519", PASSPHRASE);
        generate_key(&path("rsa"), "rsa", "");
        let read = |name: &str| fs::read_to_string(path(name)).expect("clave pública");
        let authorized = ["plain.pub", "protected.pub", "rsa.pub"].map(read).concat();
        fs::write(path("authorized"), authorized).expect("claves autorizadas");

        let free = TcpListener::bind("127.0.0.1:0").expect("puerto libre");
        let port = free.local_addr().expect("puerto libre").port();
        drop(free);
        let config = format!(
            "ListenAddress 127.0.0.1:{port}\n\
             HostKey {host}\n\
             AuthorizedKeysFile {authorized}\n\
             PidFile none\n\
             StrictModes no\n\
             UsePAM no\n\
             PermitRootLogin yes\n\
             PasswordAuthentication no\n",
            host = path("host").display(),
            authorized = path("authorized").display(),
        );
        fs::write(path("config"), config).expect("configuración");
        let known = read("host.pub");
        fs::write(path("known"), format!("[127.0.0.1]:{port} {known}")).expect("servidores");

        if current_user() == "root" {
            // Solo lo exige cuando se ejecuta como administrador.
            fs::create_dir_all("/run/sshd").expect("carpeta de sshd");
        }
        let process = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(path("config"))
            .stderr(fs::File::create(path("log")).expect("registro"))
            .spawn()
            .expect("sshd");
        let server = Self {
            process,
            directory,
            port,
        };
        server.wait_until_ready();
        server
    }

    fn wait_until_ready(&self) {
        for _ in 0..100 {
            if std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            sleep(Duration::from_millis(50));
        }
        let log = fs::read_to_string(self.directory.path().join("log"));
        panic!("sshd no arrancó: {}", log.unwrap_or_default());
    }

    /// Túnel que confía en este servidor y usa la clave sin contraseña.
    pub fn tunnel(&self) -> Tunnel {
        Tunnel {
            host: "127.0.0.1".into(),
            port: self.port,
            user: current_user(),
            auth: TunnelAuth::Key(self.file("plain")),
            known_hosts: Some(self.file("known")),
        }
    }

    pub fn protected_key(&self) -> PathBuf {
        self.file("protected")
    }

    pub fn rsa_key(&self) -> PathBuf {
        self.file("rsa")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn generate_key(path: &Path, kind: &str, passphrase: &str) {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", kind, "-N", passphrase, "-f"])
        .arg(path)
        .stdout(Stdio::null())
        .status()
        .expect("ssh-keygen");
    assert!(status.success(), "ssh-keygen falló");
}

fn current_user() -> String {
    let output = Command::new("id").arg("-un").output().expect("id");
    let name = String::from_utf8(output.stdout).expect("nombre de usuario");
    name.trim().to_owned()
}
