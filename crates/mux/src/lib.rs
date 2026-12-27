//! The encrypted connection between viewer and host, and how messages travel on it. See ADR 0004.

mod keys;
mod lanes;
mod refusals;
mod session;
mod window;

use std::{
    fmt::Display,
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    mem,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use bytes::BufMut;
pub use keys::{Code, Identity, Keys, Side};
pub use lanes::{
    Arrived, Buffered, Lanes, Outbox, Packed, Queue, Queues, Socket, accept, read_to_pass,
    send_bulk, send_others, version, widen,
};
use proto::{HEADER, Message, header};
pub use refusals::Refusals;
use serde::{Serialize, de::DeserializeOwned};
pub use session::{
    HOST_NAME, LEFT, LOGGED_IN, NEEDS_CODE, REPLACED, Transport, host_config, older_viewer_config,
    viewer_config,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    runtime::{Builder, Runtime},
};
use tracing::warn;
use tracing_subscriber::EnvFilter;
use zeroize::Zeroizing;

/// Reads one message. Must not be cancelled halfway, or the next call starts in the middle of a message; what was read is wiped
/// then.
pub async fn read<M: Message>(from: &mut (impl AsyncRead + Unpin)) -> Result<M> {
    read_timed(from).await.map(|(message, ..)| message)
}

/// Also returns how many bytes the message has, and how long they took to arrive once it had begun.
pub async fn read_timed<M: Message>(
    from: &mut (impl AsyncRead + Unpin),
) -> Result<(M, usize, Duration)> {
    let mut start = [0; HEADER];
    from.read_exact(&mut start).await?;
    let began = Instant::now();
    let (kind, length) = header::<M>(start)?;
    let message = contents(from, kind, length).await?;
    Ok((message, length, began.elapsed()))
}

async fn contents<M: Message>(
    from: &mut (impl AsyncRead + Unpin),
    kind: u8,
    length: usize,
) -> Result<M> {
    // Filled where it is, never moved: it may hold a password. Wiped here if reading fails or stops halfway; otherwise the message
    // takes it over, and wipes it itself.
    let mut contents = Zeroizing::new(Vec::with_capacity(length));
    fill(from, &mut contents, length).await?;
    Ok(M::decode(kind, mem::take(&mut *contents))?)
}

/// Adds `length` bytes to `to`, which has the room for them already.
async fn fill(from: &mut (impl AsyncRead + Unpin), to: &mut Vec<u8>, length: usize) -> Result<()> {
    let mut to = to.limit(length);
    while to.has_remaining_mut() {
        let read = from.read_buf(&mut to).await?;
        ensure!(read > 0, "the message was cut off");
    }
    Ok(())
}

/// Writes one message.
pub async fn write(to: &mut (impl AsyncWrite + Unpin), message: &impl Message) -> Result<()> {
    let Packed { head, body } = Packed::new(message);
    to.write_all(&head).await?;
    to.write_all(&body).await?;
    Ok(())
}

/// Reads a YAML settings file.
pub fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = fs::read_to_string(path).with_context(|| path.display().to_string())?;
    from_text(&text).with_context(|| path.display().to_string())
}

/// What the YAML in `text` says.
pub fn from_text<T: DeserializeOwned>(text: &str) -> Result<T> {
    Ok(serde_saphyr::from_str(text)?)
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

/// Makes macOS run this thread before those of other programs, for everything between the user's hands, the pictures and the network.
pub fn hurry() {
    if let Err(e) = mac_sys::threads::hurry() {
        warn!("a thread runs with ordinary priority: {e}");
    }
}

/// All its threads [`hurry`]. The one that calls [`Runtime::block_on`] is not among them.
pub fn runtime() -> io::Result<Runtime> {
    Builder::new_multi_thread()
        .enable_all()
        .on_thread_start(hurry)
        .build()
}

/// What the user typed or copied, such as the name of a file, for a message. The viewer's log leaves out what is between
/// these quotes, so there are none inside.
pub fn quoted(text: impl Display) -> String {
    format!("“{}”", text.to_string().replace(['“', '”'], "\""))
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
            body: vec![7; 1000].into(),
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
