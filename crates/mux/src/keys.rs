//! Each side's own key, and how it recognizes the other side.

use std::{
    fmt::{self, Debug, Display, Formatter},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

use anyhow::{Context, Error, Result, ensure};
use aws_lc_rs::digest::{SHA256, digest};
use quinn::Connection;
use rcgen::{CertificateParams, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::{Deserialize, Serialize};

use crate::session::HOST_NAME;

/// Which end of the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The Mac that is shown.
    Host,
    /// The Mac that shows it.
    Viewer,
}

impl Side {
    fn file(self, extension: &str) -> String {
        let name = match self {
            Self::Host => "host",
            Self::Viewer => "viewer",
        };
        format!("{name}.{extension}")
    }
}

/// Tells one key from all others: the SHA-256 of its certificate.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Identity([u8; 32]);

impl Identity {
    pub(crate) fn of(certificate: &CertificateDer<'_>) -> Self {
        let mut bytes = [0; 32];
        bytes.copy_from_slice(digest(&SHA256, certificate).as_ref());
        Self(bytes)
    }

    /// Who is at the other end. The handshake has proved that they hold the key.
    pub fn of_peer(connection: &Connection) -> Result<Self> {
        let certificates = connection
            .peer_identity()
            .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok());
        let first = certificates.as_ref().and_then(|all| all.first());
        Ok(Self::of(
            first.context("the other side has no certificate")?,
        ))
    }

    /// The first 80 bits, for people to compare. Finding another key with the same ones is out of reach.
    pub fn code(&self) -> String {
        // Without letters and digits that look alike.
        const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let bits = self.0[..10]
            .iter()
            .fold(0_u128, |bits, byte| bits << 8 | u128::from(*byte));
        let letter = |i: u32| char::from(LETTERS[(bits >> (75 - 5 * i)) as usize & 31]);
        let group = |i: u32| (4 * i..4 * i + 4).map(letter).collect::<String>();
        [0, 1, 2, 3].map(group).join(" ")
    }
}

impl Display for Identity {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl Debug for Identity {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(self, f)
    }
}

impl From<Identity> for String {
    fn from(identity: Identity) -> Self {
        identity.to_string()
    }
}

impl TryFrom<String> for Identity {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        let digits = text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
        ensure!(digits, "not the 64 digits of a key: {text}");
        let mut bytes = [0; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)?;
        }
        Ok(Self(bytes))
    }
}

/// One side's own key.
pub struct Keys {
    pub(crate) own: CertificateDer<'static>,
    pub(crate) private: PrivateKeyDer<'static>,
}

impl Keys {
    /// Reads `side`'s `.key` and `.pem` files in `folder`. Makes them if there are none yet.
    pub fn open(folder: &Path, side: Side) -> Result<Self> {
        let (key, certificate) = (folder.join(side.file("key")), folder.join(side.file("pem")));
        if !key.try_exists()? && !certificate.try_exists()? {
            generate(folder, side)?;
        }
        Ok(Self {
            own: CertificateDer::from_pem_file(&certificate)
                .with_context(|| certificate.display().to_string())?,
            private: PrivateKeyDer::from_pem_file(&key)
                .with_context(|| key.display().to_string())?,
        })
    }

    /// What the other side recognizes us by.
    pub fn identity(&self) -> Identity {
        Identity::of(&self.own)
    }
}

/// Makes a new post-quantum key (ML-DSA-65). Existing keys are not replaced.
fn generate(folder: &Path, side: Side) -> Result<()> {
    let name = match side {
        Side::Host => HOST_NAME,
        Side::Viewer => "remote-desktop-viewer",
    };
    let key = KeyPair::generate_for(&rcgen::PKCS_ML_DSA_65)?;
    let certificate = CertificateParams::new([name.to_owned()])?.self_signed(&key)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(folder)?;
    let write = |extension, mode, text: String| -> Result<()> {
        let path = folder.join(side.file(extension));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&path)
            .with_context(|| path.display().to_string())?
            .write_all(text.as_bytes())?;
        Ok(())
    };
    write("key", 0o600, key.serialize_pem())?;
    write("pem", 0o644, certificate.pem())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_survive_text_and_bad_text_is_an_error() {
        let identity = Identity(std::array::from_fn(|i| i as u8 * 7));
        let text = String::from(identity);
        assert_eq!(Identity::try_from(text.clone()).unwrap(), identity);
        for bad in ["", &text[1..], &text.replace('0', "g"), &"é".repeat(32)] {
            assert!(Identity::try_from(bad.to_owned()).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_code_shows_every_one_of_its_bits() {
        let zero = Identity([0; 32]);
        assert_eq!(zero.code(), "AAAA AAAA AAAA AAAA");
        for bit in 0..80 {
            let mut bytes = [0; 32];
            bytes[bit / 8] = 1 << (bit % 8);
            let different = |(a, b): &(char, char)| a != b;
            let code = Identity(bytes).code();
            assert_eq!(
                zero.code()
                    .chars()
                    .zip(code.chars())
                    .filter(different)
                    .count(),
                1
            );
        }
    }
}
