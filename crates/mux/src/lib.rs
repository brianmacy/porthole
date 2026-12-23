//! The encrypted connection between viewer and host, and how messages travel on it. See ADR 0004.

mod keys;
mod session;

use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    mem,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use anyhow::{Context, Result};
pub use keys::{Code, Identity, Keys, Side};
use proto::{HEADER, Message, header};
use serde::{Serialize, de::DeserializeOwned};
pub use session::{
    HOST_NAME, LEFT, LOGGED_IN, NEEDS_CODE, REPLACED, Transport, host_config, send_bulk,
    viewer_config,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing_subscriber::EnvFilter;
use zeroize::Zeroizing;

/// Reads one message. Must not be cancelled halfway, or the next call starts in the middle of a message; what was read is wiped
/// then.
pub async fn read<M: Message>(from: &mut (impl AsyncRead + Unpin)) -> Result<M> {
    let mut start = [0; HEADER];
    from.read_exact(&mut start).await?;
    let (kind, length) = header::<M>(start)?;
    // Filled where it is, never moved: it may hold a password. Wiped here if reading fails or stops halfway; otherwise the message
    // takes it over, and wipes it itself.
    let mut contents = Zeroizing::new(vec![0; length]);
    from.read_exact(&mut contents)
        .await
        .context("the message was cut off")?;
    Ok(M::decode(kind, mem::take(&mut *contents))?)
}

/// Writes one message.
pub async fn write(to: &mut (impl AsyncWrite + Unpin), message: &impl Message) -> Result<()> {
    let bytes = message.encode();
    if message.is_secret() {
        // Wiped when it goes, even if sending it stops halfway.
        let bytes = Zeroizing::new(bytes);
        to.write_all(&bytes).await?;
    } else {
        to.write_all(&bytes).await?;
    }
    Ok(())
}

/// Reads a YAML settings file.
pub fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = fs::read_to_string(path).with_context(|| path.display().to_string())?;
    serde_saphyr::from_str(&text).with_context(|| path.display().to_string())
}

/// `contents` as YAML.
pub fn to_text(contents: &impl Serialize) -> Result<String> {
    Ok(serde_saphyr::to_string(contents)?)
}

/// Replaces a YAML file that only its owner may read, all at once.
pub fn save(path: &Path, contents: &impl Serialize) -> Result<()> {
    let text = to_text(contents)?;
    let new = path.with_extension("new");
    let write = || -> Result<()> {
        // Left over if the Mac went off at the wrong moment.
        match fs::remove_file(&new) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(fs::rename(&new, path)?)
    };
    write().with_context(|| path.display().to_string())
}

/// Logs to stderr. `filter` says how much, such as `warn,rdd=info`.
pub fn start_logging(filter: &str) -> Result<()> {
    start_logging_to(filter, std::io::stderr)
}

/// Logs to what `writer` makes, once for each line, which it gets whole.
pub fn start_logging_to<W: Write + 'static>(
    filter: &str,
    writer: impl Fn() -> W + Send + Sync + 'static,
) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::builder().parse(filter)?)
        .with_writer(writer)
        .with_ansi(false)
        .init();
    Ok(())
}

#[cfg(test)]
mod tests {
    use proto::{FromViewer, ToViewer, Update};

    use super::*;

    #[tokio::test]
    async fn messages_follow_each_other_and_a_cut_off_one_is_an_error() {
        let update = ToViewer::Update(Update {
            sequence: 1,
            body: vec![7; 1000],
        });
        let goodbye = ToViewer::Goodbye {
            reason: "done".into(),
        };
        let mut bytes = Vec::new();
        write(&mut bytes, &update).await.unwrap();
        write(&mut bytes, &goodbye).await.unwrap();
        let mut from = &bytes[..];
        assert_eq!(read::<ToViewer>(&mut from).await.unwrap(), update);
        assert_eq!(read::<ToViewer>(&mut from).await.unwrap(), goodbye);
        assert!(read::<ToViewer>(&mut from).await.is_err());
        assert!(read::<ToViewer>(&mut &bytes[..500]).await.is_err());
        assert!(read::<FromViewer>(&mut &bytes[..]).await.is_err());
    }
}
