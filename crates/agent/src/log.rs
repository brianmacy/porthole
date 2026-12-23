//! The agent's log goes to the daemon, which keeps it where no other program can write. See ADR 0002.

use std::{
    io::{self, Write},
    mem, panic,
    path::PathBuf,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::{
    io::AsyncWriteExt,
    net::UnixStream,
    sync::mpsc::{Receiver, Sender, channel},
    time::timeout,
};
use tracing::error;

/// Lines that wait for the daemon. More are dropped.
const WAITING: usize = 1024;
/// A daemon that takes longer for a line is taken to be gone.
const PATIENCE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the daemon takes the lines.
    pub socket: PathBuf,
    /// The user that the daemon runs as.
    pub uid: u32,
}

/// One line of the log. Sent whole when tracing is done with it.
struct Line {
    text: Vec<u8>,
    lines: Sender<Vec<u8>>,
}

impl Write for Line {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.text.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        // Too many while the daemon is gone: those are only on stderr.
        let _ = io::stderr().write_all(&self.text);
        let _ = self.lines.try_send(mem::take(&mut self.text));
    }
}

/// Logs to stderr and to the daemon, at the level that `filter` says, such as `warn,rd_agent=info`. Panics are logged too.
pub fn start(filter: &str, config: Config) -> Result<()> {
    let (lines, waiting) = channel(WAITING);
    mux::start_logging_to(filter, move || Line {
        text: Vec::new(),
        lines: lines.clone(),
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    thread::Builder::new()
        .name("log".into())
        .spawn(move || runtime.block_on(ship(waiting, config)))?;
    let panicked = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        error!("{info}");
        panicked(info);
    }));
    Ok(())
}

/// Sends every line to the daemon, if it is there. Ends when no more can come.
async fn ship(mut lines: Receiver<Vec<u8>>, config: Config) {
    let mut daemon = None;
    while let Some(line) = lines.recv().await {
        if daemon.is_none() {
            daemon = connect(&config).await.ok();
        }
        if let Some(stream) = &mut daemon
            && !matches!(timeout(PATIENCE, stream.write_all(&line)).await, Ok(Ok(())))
        {
            daemon = None;
        }
    }
}

async fn connect(config: &Config) -> Result<UnixStream> {
    let name = || config.socket.display().to_string();
    let stream = UnixStream::connect(&config.socket)
        .await
        .with_context(name)?;
    let uid = stream.peer_cred()?.uid();
    ensure!(uid == config.uid, "the daemon runs as user {uid}");
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use tokio::{io::AsyncBufReadExt, net::UnixListener};

    use super::*;

    #[tokio::test]
    async fn lines_reach_only_the_daemon_of_the_right_user() {
        let folder = std::env::temp_dir().join(format!("rd-agent-{}-log", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let socket = folder.join("log.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let me = rustix::process::geteuid().as_raw();
        let (lines, waiting) = channel(WAITING);
        let send = |text: &str| {
            drop(Line {
                text: text.as_bytes().to_vec(),
                lines: lines.clone(),
            });
        };

        // Somebody else.
        let config = Config {
            socket: socket.clone(),
            uid: me + 1,
        };
        assert!(connect(&config).await.is_err());
        drop(listener.accept().await.unwrap());

        let config = Config { socket, uid: me };
        tokio::spawn(ship(waiting, config));
        send("one\n");
        send("two\n");
        let (daemon, _) = listener.accept().await.unwrap();
        let mut daemon = tokio::io::BufReader::new(daemon).lines();
        assert_eq!(daemon.next_line().await.unwrap().unwrap(), "one");
        assert_eq!(daemon.next_line().await.unwrap().unwrap(), "two");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
