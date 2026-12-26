//! Each side's own key, and how it recognizes the other side.

use std::{
    fmt::{self, Debug, Display, Formatter},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

use anyhow::{Context, Error, Result, anyhow, ensure};
use aws_lc_rs::{
    digest::{SHA256, digest},
    hmac, rand,
};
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

/// For people. Without letters and digits that look alike.
const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Five bits for each letter, in groups of four.
fn letters(bytes: &[u8]) -> String {
    let bits = bytes
        .iter()
        .fold(0_u128, |bits, byte| bits << 8 | u128::from(*byte));
    let count = bytes.len() * 8 / 5;
    let letter = |i: usize| char::from(LETTERS[(bits >> (5 * (count - 1 - i))) as usize & 31]);
    let group = |start: usize| (start..start + 4).map(letter).collect::<String>();
    (0..count)
        .step_by(4)
        .map(group)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A random code for letting in one device once. Somebody reads it on the host and types it on the device.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Code(String);

impl Code {
    /// How many letters people type.
    const LENGTH: usize = 8;

    /// One that nobody can foresee.
    pub fn random() -> Result<Self> {
        let mut bytes = [0; Self::LENGTH * 5 / 8];
        rand::fill(&mut bytes)?;
        Ok(Self(letters(&bytes)))
    }

    /// Reads what somebody has typed, in capital or small letters, with or without the space. `None` if it is no code.
    pub fn parse(text: &str) -> Option<Self> {
        let typed = text.chars().filter(|c| !c.is_whitespace() && *c != '-');
        let typed: String = typed.map(|c| c.to_ascii_uppercase()).collect();
        let is_code =
            typed.len() == Self::LENGTH && typed.bytes().all(|byte| LETTERS.contains(&byte));
        is_code.then(|| Self(format!("{} {}", &typed[..4], &typed[4..])))
    }

    /// Shows the host that `viewer` knows the code, without saying it. Good only for this connection between these two: the
    /// host sees during the handshake that the viewer has its key, and the viewer sees the same of the host.
    pub fn proof(
        &self,
        connection: &Connection,
        host: Identity,
        viewer: Identity,
    ) -> Result<[u8; 32]> {
        let tag = hmac::sign(&self.key(), &meeting(connection, host, viewer)?);
        Ok(tag.as_ref().try_into()?)
    }

    /// Whether `proof` is what [`Self::proof`] makes on the other side.
    pub fn is_proven(
        &self,
        proof: &[u8; 32],
        connection: &Connection,
        host: Identity,
        viewer: Identity,
    ) -> Result<bool> {
        let meeting = meeting(connection, host, viewer)?;
        Ok(hmac::verify(&self.key(), &meeting, proof).is_ok())
    }

    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, self.0.as_bytes())
    }
}

/// Who meets whom, and in which connection.
fn meeting(connection: &Connection, host: Identity, viewer: Identity) -> Result<[u8; 96]> {
    let mut all = [0; 96];
    let (secret, rest) = all.split_at_mut(32);
    connection
        .export_keying_material(secret, b"porthole pairing", b"")
        .map_err(|_| anyhow!("the connection has no secret"))?;
    rest[..32].copy_from_slice(&host.0);
    rest[32..].copy_from_slice(&viewer.0);
    Ok(all)
}

impl TryFrom<String> for Code {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text).ok_or("not a code")
    }
}

impl From<Code> for String {
    fn from(code: Code) -> Self {
        code.0
    }
}

/// Not the code itself, which could end up in a log.
impl fmt::Debug for Code {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("Code(…)")
    }
}

impl Display for Code {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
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
        letters(&self.0[..10])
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
        ensure!(
            digits,
            "not the 64 digits of a key: {}",
            crate::quoted(&text)
        );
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
    fn codes_are_never_the_same_and_survive_typing() {
        let code = Code::random().unwrap();
        assert_ne!(code, Code::random().unwrap());
        let text = code.to_string();
        assert_eq!(text.len(), 9);
        let small = text.to_lowercase();
        for typed in [
            &text,
            &small.replace(' ', ""),
            &small.replace(' ', "-"),
            &format!(" {text}\n"),
        ] {
            assert_eq!(Code::parse(typed), Some(code.clone()), "{typed:?}");
        }
        for bad in ["", "ABCD", "ABCD EFG1", "ABCD EFGHJ", "ABCD ÉÉ", "'; rm -r"] {
            assert_eq!(Code::parse(bad), None, "{bad:?}");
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
