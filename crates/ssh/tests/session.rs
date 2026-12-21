//! Runs `rd-ssh` the way launchd does.

use std::{
    io::{Read, Write},
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command},
    thread,
};

fn run(command: &[&str]) -> (UnixStream, Child) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let theirs = OwnedFd::from(theirs);
    let child = Command::new(env!("CARGO_BIN_EXE_rd-ssh"))
        .args(command)
        .stdin(theirs.try_clone().unwrap())
        .stdout(theirs)
        .spawn()
        .unwrap();
    (ours, child)
}

#[test]
fn passes_on_every_byte_in_both_directions() {
    let (mut connection, mut child) = run(&["/bin/cat"]);
    let sent: Vec<u8> = (0..5_000_000_u32).map(|i| (i % 251) as u8).collect();
    let writer = thread::spawn({
        let (mut connection, sent) = (connection.try_clone().unwrap(), sent.clone());
        move || {
            connection.write_all(&sent).unwrap();
            connection.shutdown(Shutdown::Write).unwrap();
        }
    });
    let mut received = Vec::new();
    connection.read_to_end(&mut received).unwrap();
    writer.join().unwrap();
    assert!(received == sent);
    assert!(child.wait().unwrap().success());
}

#[test]
fn the_server_gets_a_connection_with_an_address_and_its_failure_is_reported() {
    let script = "import socket, sys; s = socket.socket(fileno=0); s.sendall(repr(s.getpeername()).encode()); sys.exit(3)";
    let (mut connection, mut child) = run(&["/usr/bin/python3", "-c", script]);
    let mut peer = String::new();
    connection.read_to_string(&mut peer).unwrap();
    // Not 127.0.0.1, which rules in sshd_config may trust.
    assert!(peer.starts_with("('::1', "), "{peer}");
    assert!(!child.wait().unwrap().success());
}
