//! El anuncio de una versión y su firma.

use std::{fmt, io::Read, str::FromStr};

use aws_lc_rs::{
    digest::{Context, SHA256},
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey},
};
use serde::{Deserialize, Serialize};

use crate::UpdateError;

/// Archivo que acompaña al instalador en cada versión publicada: la firma en la
/// primera línea y, debajo, el anuncio en JSON.
pub const ANNOUNCEMENT: &str = "ferroquery.update";

/// `1.2.3`, sin sufijos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version([u32; 3]);

impl FromStr for Version {
    type Err = UpdateError;

    fn from_str(text: &str) -> Result<Self, UpdateError> {
        let parts: Option<Vec<u32>> = text.split('.').map(|part| part.parse().ok()).collect();
        parts
            .and_then(|parts| parts.try_into().ok())
            .map(Self)
            .ok_or_else(|| UpdateError::new(format!("«{text}» no es una versión.")))
    }
}

impl TryFrom<String> for Version {
    type Error = UpdateError;

    fn try_from(text: String) -> Result<Self, UpdateError> {
        text.parse()
    }
}

impl From<Version> for String {
    fn from(version: Version) -> Self {
        version.to_string()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// Una versión publicada y cómo reconocer su instalador.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: Version,
    pub size: u64,
    /// SHA-256 en hexadecimal.
    pub sha256: String,
}

impl Release {
    pub fn describe(version: Version, installer: impl Read) -> std::io::Result<Self> {
        let (size, sha256) = fingerprint(installer)?;
        Ok(Self {
            version,
            size,
            sha256,
        })
    }

    /// Comprueba la firma antes de leer nada del anuncio.
    pub fn verify(announcement: &[u8], public_key: &[u8]) -> Result<Self, UpdateError> {
        let rejected = || UpdateError::new("La versión publicada no lleva la firma de Ferroquery.");
        let end = announcement.iter().position(|byte| *byte == b'\n');
        let (signature, body) = announcement.split_at(end.ok_or_else(rejected)?);
        let body = &body[1..];
        let signature = std::str::from_utf8(signature).ok().and_then(from_hex);
        UnparsedPublicKey::new(&ED25519, public_key)
            .verify(body, &signature.ok_or_else(rejected)?)
            .map_err(|_| rejected())?;
        serde_json::from_slice(body).map_err(|_| {
            UpdateError::new("Esta versión no entiende el anuncio. Descarga la nueva de la web.")
        })
    }

    pub(crate) fn matches(&self, installer: impl Read) -> std::io::Result<bool> {
        Ok(fingerprint(installer)? == (self.size, self.sha256.clone()))
    }
}

/// La clave privada con la que se firman las versiones.
pub struct Signer(Ed25519KeyPair);

impl Signer {
    /// Una clave nueva y su texto, que es lo que hay que guardar en secreto.
    pub fn generate() -> Result<(Self, String), UpdateError> {
        let failed = |_| UpdateError::new("No se pudo crear la clave.");
        let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(failed)?;
        let secret = to_hex(document.as_ref());
        Ok((Self::parse(&secret)?, secret))
    }

    pub fn parse(secret: &str) -> Result<Self, UpdateError> {
        from_hex(secret.trim())
            .and_then(|document| Ed25519KeyPair::from_pkcs8(&document).ok())
            .map(Self)
            .ok_or_else(|| UpdateError::new("La clave de firma no es válida."))
    }

    pub fn public_key(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }

    /// El contenido de [`ANNOUNCEMENT`].
    pub fn announce(&self, release: &Release) -> Vec<u8> {
        let body = serde_json::to_vec(release).expect("un anuncio siempre se puede escribir");
        let mut announcement = to_hex(self.0.sign(&body).as_ref()).into_bytes();
        announcement.push(b'\n');
        announcement.extend(body);
        announcement
    }
}

fn fingerprint(mut content: impl Read) -> std::io::Result<(u64, String)> {
    let (mut context, mut size) = (Context::new(&SHA256), 0);
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match content.read(&mut buffer)? {
            0 => return Ok((size, to_hex(context.finish().as_ref()))),
            read => {
                context.update(&buffer[..read]);
                size += read as u64;
            }
        }
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    let pairs = text.as_bytes().chunks(2);
    pairs
        .map(|pair| match pair {
            [high, low] => {
                let digit = |byte: u8| char::from(byte).to_digit(16);
                u8::try_from(digit(*high)? * 16 + digit(*low)?).ok()
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        Release::describe("1.10.0".parse().unwrap(), &b"instalador"[..]).unwrap()
    }

    #[test]
    fn versions_are_compared_by_number() {
        let version = |text: &str| text.parse::<Version>().unwrap();
        assert!(version("0.10.0") > version("0.9.9"));
        assert_eq!(version("0.1.0").to_string(), "0.1.0");
        for wrong in ["", "1.2", "1.2.3.4", "1.2.x", "v1.2.3", "../../x"] {
            assert!(wrong.parse::<Version>().is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_signed_announcement_is_read_back() {
        let (signer, secret) = Signer::generate().unwrap();
        let announcement = signer.announce(&release());
        let same = Signer::parse(&secret).unwrap();
        let read = Release::verify(&announcement, same.public_key()).unwrap();
        assert_eq!(read, release());
        assert!(read.matches(&b"instalador"[..]).unwrap());
        assert!(!read.matches(&b"otra cosa."[..]).unwrap());
    }

    #[test]
    fn a_changed_or_foreign_announcement_is_rejected() {
        let signer = Signer::generate().unwrap().0;
        let announcement = signer.announce(&release());
        let text = String::from_utf8(announcement.clone()).unwrap();
        let changed = text.replace("1.10.0", "1.11.0");
        let public = signer.public_key();
        assert!(Release::verify(changed.as_bytes(), public).is_err());
        assert!(Release::verify(b"<html>", public).is_err());
        assert!(Release::verify(b"", public).is_err());
        let other = Signer::generate().unwrap().0;
        assert!(Release::verify(&announcement, other.public_key()).is_err());
    }
}
