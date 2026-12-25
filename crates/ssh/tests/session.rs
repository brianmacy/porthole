//! Runs `rd-ssh` the way launchd does.

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn run(command: &[&str]) -> (UnixStream, Child) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    (ours, serve(theirs, command))
}

fn serve<A: AsRef<OsStr>>(connection: UnixStream, command: &[A]) -> Child {
    let connection = OwnedFd::from(connection);
    Command::new(env!("CARGO_BIN_EXE_rd-ssh"))
        .args(command)
        .stdin(connection.try_clone().unwrap())
        .stdout(connection)
        .spawn()
        .unwrap()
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

/// What launchd runs, without `rd-ssh` itself.
fn sshd_command() -> Vec<String> {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../package/ssh.plist");
    let text = fs::read_to_string(file).unwrap();
    let (_, list) = text.split_once("<key>ProgramArguments</key>").unwrap();
    let (list, _) = list.split_once("</array>").unwrap();
    let strings = list.split("<string>").skip(1);
    let strings = strings.map(|it| it.split_once("</string>").unwrap().0.to_owned());
    strings.skip(1).collect()
}

/// The setting `name` of sshd, without its value.
fn setting<'a>(command: &'a mut [String], name: &str) -> &'a mut String {
    let mut settings = command.iter_mut();
    settings
        .find(|it| it.split_once('=').is_some_and(|(it, _)| it == name))
        .unwrap()
}

/// `ssh`, connected to macOS's own sshd, which sends back each line.
struct Login {
    folder: PathBuf,
    ssh: Child,
    sshd: Child,
    answers: BufReader<ChildStdout>,
}

impl Login {
    /// sshd asks a silent client `questions` times, one second apart. Otherwise it runs as launchd starts it, but as this user and
    /// with a key of its own.
    fn new(name: &str, questions: u32) -> Self {
        let folder = env::temp_dir().join(format!("rd-ssh-{}-{name}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let file = |name: &str| folder.join(name).to_str().unwrap().to_owned();
        for key in ["host", "user"] {
            let mut keygen = Command::new("/usr/bin/ssh-keygen");
            keygen.args(["-q", "-t", "ed25519", "-N", "", "-f", &file(key)]);
            assert!(keygen.status().unwrap().success());
        }
        let settings = format!(
            "HostKey \"{}\"\nAuthorizedKeysFile \"{}\"\nStrictModes no\nUsePAM no\nPidFile none\n",
            file("host"),
            file("user.pub"),
        );
        fs::write(file("settings"), settings).unwrap();
        let mut command = sshd_command();
        *setting(&mut command, "ClientAliveInterval") = "ClientAliveInterval=1".to_owned();
        *setting(&mut command, "ClientAliveCountMax") = format!("ClientAliveCountMax={questions}");
        command.extend(["-f".to_owned(), file("settings")]);

        let listener = UnixListener::bind(file("s")).unwrap();
        let mut ssh = Command::new("/usr/bin/ssh")
            .args(["-T", "-F", "/dev/null", "-i", &file("user")])
            .args(["-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes"])
            .args(["-o", "StrictHostKeyChecking=no"])
            .args(["-o", "UserKnownHostsFile=/dev/null"])
            .arg("-o")
            .arg(format!("ProxyCommand=/usr/bin/nc -U '{}'", file("s")))
            .args([&format!("{}@test", whoami()), "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let sshd = serve(listener.accept().unwrap().0, &command);
        let answers = BufReader::new(ssh.stdout.take().unwrap());
        let mut login = Self {
            folder,
            ssh,
            sshd,
            answers,
        };
        login.answers("hello");
        login
    }

    fn answers(&mut self, line: &str) {
        writeln!(self.ssh.stdin.as_ref().unwrap(), "{line}").unwrap();
        let mut answer = String::new();
        self.answers.read_line(&mut answer).unwrap();
        assert_eq!(answer.trim_end(), line);
    }

    /// `STOP` is like sleep for `ssh`, and `CONT` wakes it.
    fn signal(&self, name: &str) {
        let mut kill = Command::new("/bin/kill");
        kill.args([format!("-{name}"), self.ssh.id().to_string()]);
        assert!(kill.status().unwrap().success());
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        // Also one that sleeps. sshd ends with it.
        self.ssh.kill().unwrap();
        self.ssh.wait().unwrap();
        self.sshd.wait().unwrap();
        fs::remove_dir_all(&self.folder).unwrap();
    }
}

fn whoami() -> String {
    let name = Command::new("/usr/bin/id").arg("-un").output().unwrap();
    String::from_utf8(name.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

#[test]
fn an_idle_session_stays() {
    let mut login = Login::new("idle", 1);
    // Several times as long as sshd waits for a client that is gone.
    thread::sleep(Duration::from_secs(6));
    login.answers("still here");
}

#[test]
fn a_session_goes_on_after_a_short_sleep() {
    let mut login = Login::new("nap", 6);
    login.signal("STOP");
    thread::sleep(Duration::from_secs(4));
    login.signal("CONT");
    login.answers("back");
}

#[test]
fn a_client_that_is_away_for_too_long_is_given_up() {
    let mut login = Login::new("away", 2);
    login.signal("STOP");
    let started = Instant::now();
    login.sshd.wait().unwrap();
    let waited = started.elapsed().as_secs_f64();
    assert!((2.0..5.0).contains(&waited), "{waited} s");
}

/// The user guide promises it.
#[test]
fn sshd_waits_a_quarter_of_an_hour() {
    let mut command = sshd_command();
    let mut number = |name| -> u32 {
        let (_, value) = setting(&mut command, name).split_once('=').unwrap();
        value.parse().unwrap()
    };
    // It gives up when it would ask once more.
    let waits = number("ClientAliveInterval") * (number("ClientAliveCountMax") + 1);
    assert_eq!(waits, 15 * 60);
}
