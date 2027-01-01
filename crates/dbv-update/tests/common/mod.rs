//! Una web de versiones en una carpeta y aplicaciones de mentira. También lo usan
//! las pruebas de la interfaz.

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, process::Command};

use dbv_update::{ANNOUNCEMENT, Bundle, Feed, Release, Signer, Version};
use tempfile::TempDir;

pub fn version(text: &str) -> Version {
    text.parse().unwrap()
}

pub struct Site {
    pub folder: TempDir,
    pub signer: Signer,
    pub feed: Feed,
}

impl Site {
    pub fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let signer = Signer::generate().unwrap().0;
        let feed = Feed {
            address: format!("file://{}", folder.path().display()),
            public_key: signer.public_key().to_vec(),
        };
        Self {
            folder,
            signer,
            feed,
        }
    }

    pub fn publish(&self, version: Version, installer: &[u8]) -> Release {
        let latest = self.folder.path().join("latest/download");
        let own = self.folder.path().join(format!("download/v{version}"));
        fs::create_dir_all(&latest).unwrap();
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("Ferroquery.dmg"), installer).unwrap();
        let release = Release::describe(version, installer).unwrap();
        fs::write(latest.join(ANNOUNCEMENT), self.signer.announce(&release)).unwrap();
        release
    }
}

/// Una aplicación cuyo programa solo dice su versión.
pub fn application(folder: &Path, version: &str) -> Bundle {
    let program = folder.join("Ferroquery.app/Contents/MacOS/Ferroquery");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::write(&program, format!("#!/bin/sh\necho {version}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    Bundle::containing(&program).unwrap()
}

pub fn installed(folder: &Path) -> String {
    let program = folder.join("Ferroquery.app/Contents/MacOS/Ferroquery");
    let output = Command::new(program).arg("--version").output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Un disco con esa versión dentro.
pub fn disk(version: &str) -> Vec<u8> {
    let folder = tempfile::tempdir().unwrap();
    application(&folder.path().join("contenido"), version);
    let disk = folder.path().join("Ferroquery.dmg");
    let status = Command::new("hdiutil")
        .args(["create", "-quiet", "-format", "UDZO", "-srcfolder"])
        .args([&folder.path().join("contenido"), &disk])
        .status()
        .unwrap();
    assert!(status.success());
    fs::read(disk).unwrap()
}
