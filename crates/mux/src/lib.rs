//! The encrypted connection between viewer and host, and how messages travel on it. See ADR 0004.

mod keys;
mod session;

use std::path::Path;

use anyhow::{Context, Result};
pub use keys::{Keys, Side, generate};
use proto::{HEADER, Message, header};
use serde::de::DeserializeOwned;
pub use session::{HOST_NAME, Transport, host_config, viewer_config};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing_subscriber::EnvFilter;

/// Reads one message. Must not be cancelled halfway, or the next call starts in the middle of a message.
pub async fn read<M: Message>(from: &mut (impl AsyncRead + Unpin)) -> Result<M> {
    let mut start = [0; HEADER];
    from.read_exact(&mut start).await?;
    let (kind, length) = header::<M>(start)?;
    let mut contents = Vec::with_capacity(length);
    from.take(length as u64).read_to_end(&mut contents).await?;
    anyhow::ensure!(contents.len() == length, "the message was cut off");
    Ok(M::decode(kind, contents)?)
}

/// Writes one message.
pub async fn write(to: &mut (impl AsyncWrite + Unpin), message: &impl Message) -> Result<()> {
    Ok(to.write_all(&message.encode()).await?)
}

/// Reads a YAML settings file.
pub fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    serde_saphyr::from_str(&text).with_context(|| path.display().to_string())
}

/// Logs to stderr. `RUST_LOG` chooses how much.
pub fn start_logging() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "warn,rdd=info,rd_agent=info,rd_viewer=info,tailnet=info".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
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
