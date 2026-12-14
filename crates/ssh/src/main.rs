//! `rd-ssh COMMAND...` runs macOS's own sshd for one connection from `rdd`.
//!
//! launchd starts it as root for each connection to a Unix socket that only `rdd` may use, with that connection as its
//! standard input. sshd insists on a connection with an IP address, so this gives it one end of a TCP connection inside
//! this Mac and passes the bytes on. Nothing ever listens on a port. Who may log in is up to sshd.

use std::{
    env,
    ffi::OsString,
    future::pending,
    io,
    net::{Ipv4Addr, SocketAddr},
    os::{fd::AsFd, fd::OwnedFd, unix},
    process::{Child, Command},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncWriteExt, copy},
    net::{TcpSocket, TcpStream, UnixStream},
    time::timeout,
};

/// For connecting within this Mac, which takes less than a millisecond.
const PATIENCE: Duration = Duration::from_secs(1);
const ATTEMPTS: u32 = 10;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut arguments = env::args_os().skip(1);
    let program = arguments.next().context("usage: rd-ssh COMMAND...")?;
    let daemon = unix::net::UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    daemon.set_nonblocking(true)?;
    let mut daemon = UnixStream::from_std(daemon).context("standard input is not a Unix socket")?;
    let (mut ours, theirs) = pair().await?;
    let mut server = start(&program, arguments, theirs)?;
    {
        let (mut from_daemon, mut to_daemon) = daemon.split();
        let (mut from_server, mut to_server) = ours.split();
        let requests = async {
            copy(&mut from_daemon, &mut to_server).await?;
            to_server.shutdown().await?;
            // The server may still have something to say.
            pending::<io::Result<u64>>().await
        };
        // An error means that one side is gone suddenly, which is one of the ways connections end.
        let _ = tokio::select! {
            result = copy(&mut from_server, &mut to_daemon) => result,
            result = requests => result,
        };
    }
    drop((daemon, ours));
    let status = server.wait()?;
    ensure!(
        status.success(),
        "{} ended with {status}",
        program.display()
    );
    Ok(())
}

/// Two ends of a new TCP connection inside this Mac. They connect to each other at the same moment, so neither has to
/// listen, and nobody else can get in between.
async fn pair() -> Result<(TcpStream, TcpStream)> {
    let mut last = None;
    for _ in 0..ATTEMPTS {
        let end = || -> io::Result<_> {
            let socket = TcpSocket::new_v4()?;
            socket.bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
            socket.set_nodelay(true)?;
            let address = socket.local_addr()?;
            Ok((socket, address))
        };
        let ((a, a_address), (b, b_address)) = (end()?, end()?);
        let both = async { tokio::try_join!(a.connect(b_address), b.connect(a_address)) };
        match timeout(PATIENCE, both).await {
            Ok(Ok(pair)) => return Ok(pair),
            // One was too early and got turned away.
            Ok(Err(e)) => last = Some(e),
            Err(_) => last = Some(io::ErrorKind::TimedOut.into()),
        }
    }
    Err(last.map_or_else(|| anyhow::anyhow!("never tried"), Into::into))
        .context("this Mac could not connect to itself")
}

/// Starts the server, which then owns `connection` alone.
fn start(
    program: &OsString,
    arguments: impl Iterator<Item = OsString>,
    connection: TcpStream,
) -> Result<Child> {
    let connection = connection.into_std()?;
    connection.set_nonblocking(false)?;
    let connection = OwnedFd::from(connection);
    Command::new(program)
        .args(arguments)
        .stdin(connection.try_clone()?)
        .stdout(connection)
        .spawn()
        .with_context(|| program.display().to_string())
}
