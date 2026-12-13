//! Each side's own key, and the certificate of the only peer it accepts.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result};
use rcgen::{CertificateParams, KeyPair};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};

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

    fn peer(self) -> Self {
        match self {
            Self::Host => Self::Viewer,
            Self::Viewer => Self::Host,
        }
    }
}

/// One side's own key, and the certificate of the only peer it accepts.
pub struct Keys {
    pub(crate) own: CertificateDer<'static>,
    pub(crate) private: PrivateKeyDer<'static>,
    peer: CertificateDer<'static>,
}

impl Keys {
    /// Reads `side`'s own `.key` and `.pem` files and the other side's `.pem`.
    pub fn load(folder: &Path, side: Side) -> Result<Self> {
        let certificate = |side: Side| {
            let path = folder.join(side.file("pem"));
            CertificateDer::from_pem_file(&path).with_context(|| path.display().to_string())
        };
        let path = folder.join(side.file("key"));
        Ok(Self {
            own: certificate(side)?,
            private: PrivateKeyDer::from_pem_file(&path)
                .with_context(|| path.display().to_string())?,
            peer: certificate(side.peer())?,
        })
    }

    pub(crate) fn trusted_peer(&self) -> Result<Arc<RootCertStore>> {
        let mut roots = RootCertStore::empty();
        roots.add(self.peer.clone())?;
        Ok(Arc::new(roots))
    }
}

/// Makes a new post-quantum key (ML-DSA-65) for `side`. Give the `.pem` file to the other side; the `.key` file never
/// leaves this Mac. Existing keys are not replaced.
pub fn generate(folder: &Path, side: Side) -> Result<()> {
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
