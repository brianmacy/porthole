//! Runs `rd-ssh` the way launchd does.

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

/// For everything that is waited for. Nothing takes more than a few seconds.
const LIMIT: Duration = Duration::from_secs(30);

/// Says where a test is. If a test, or the whole Mac, stops there, this is the last line in the log. Unlike `eprintln!` it is
/// written at once, and also when the test passes.
fn step(test: &str, what: &str) {
    let line = format!("ssh, {test}: {what}\n");
    io::stderr().write_all(line.as_bytes()).unwrap();
}

/// Waits for the end of `child`, but not for ever.
fn end(child: &mut Child) -> Option<ExitStatus> {
    let started = Instant::now();
    while started.elapsed() < LIMIT {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

/// Does `work`, which may block, but does not wait for it for ever.
fn within<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(work()));
    let result = receiver.recv_timeout(LIMIT);
    result.unwrap_or_else(|e| panic!("{what}: {e}"))
}

/// Runs a program that ends by itself.
fn call(command: &mut Command) {
    let status = end(&mut command.spawn().unwrap());
    assert!(
        status.is_some_and(|it| it.success()),
        "{command:?}: {status:?}"
    );
}

fn run(command: &[&str]) -> (UnixStream, Child) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    ours.set_read_timeout(Some(LIMIT)).unwrap();
    ours.set_write_timeout(Some(LIMIT)).unwrap();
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
    let step = |what| step("bytes", what);
    step("starting");
    let (mut connection, mut child) = run(&["/bin/cat"]);
    let sent: Vec<u8> = (0..5_000_000_u32).map(|i| (i % 251) as u8).collect();
    let writer = thread::spawn({
        let (mut connection, sent) = (connection.try_clone().unwrap(), sent.clone());
        move || {
            connection.write_all(&sent).unwrap();
            connection.shutdown(Shutdown::Write).unwrap();
        }
    });
    step("reading");
    let mut received = Vec::new();
    connection.read_to_end(&mut received).unwrap();
    writer.join().unwrap();
    assert!(received == sent);
    step("waiting for its end");
    assert!(end(&mut child).expect("rd-ssh did not end").success());
    step("done");
}

#[test]
fn the_server_gets_a_connection_with_an_address_and_its_failure_is_reported() {
    let step = |what| step("address", what);
    step("starting");
    let script = "import socket, sys; s = socket.socket(fileno=0); s.sendall(repr(s.getpeername()).encode()); sys.exit(3)";
    let (mut connection, mut child) = run(&["/usr/bin/python3", "-c", script]);
    step("reading");
    let mut peer = String::new();
    connection.read_to_string(&mut peer).unwrap();
    // Not 127.0.0.1, which rules in sshd_config may trust.
    assert!(peer.starts_with("('::1', "), "{peer}");
    step("waiting for its end");
    assert!(!end(&mut child).expect("rd-ssh did not end").success());
    step("done");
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
    name: &'static str,
    folder: PathBuf,
    ssh: Child,
    sshd: Child,
    lines: ChildStdin,
    answers: Receiver<io::Result<String>>,
}

impl Login {
    /// sshd asks a silent client `questions` times, one second apart. Otherwise it runs as launchd starts it, but as this user and
    /// with a key of its own.
    fn new(name: &'static str, questions: u32) -> Self {
        let step = |what| step(name, what);
        step("making keys");
        let folder = env::temp_dir().join(format!("rd-ssh-{}-{name}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let file = |name: &str| folder.join(name).to_str().unwrap().to_owned();
        for key in ["host", "user"] {
            let mut keygen = Command::new("/usr/bin/ssh-keygen");
            keygen.args(["-q", "-t", "ed25519", "-N", "", "-f", &file(key)]);
            call(&mut keygen);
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
        step("starting ssh");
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
        step("waiting for its connection");
        let connection = within("ssh did not connect", move || listener.accept());
        step("starting rd-ssh and sshd");
        let sshd = serve(connection.unwrap().0, &command);
        let lines = ssh.stdin.take().unwrap();
        let output = BufReader::new(ssh.stdout.take().unwrap());
        let (sender, answers) = mpsc::channel();
        thread::spawn(move || output.lines().try_for_each(|line| sender.send(line)));
        let mut login = Self {
            name,
            folder,
            ssh,
            sshd,
            lines,
            answers,
        };
        login.answers("hello");
        login
    }

    fn answers(&mut self, line: &str) {
        self.step(&format!("waiting for the answer to \"{line}\""));
        writeln!(self.lines, "{line}").unwrap();
        let answer = self.answers.recv_timeout(LIMIT);
        assert_eq!(answer.expect("no answer").unwrap(), line);
        self.step("answered");
    }

    fn step(&self, what: &str) {
        step(self.name, what);
    }

    /// `STOP` is like sleep for `ssh`, and `CONT` wakes it.
    fn signal(&self, name: &str) {
        self.step(&format!("sending {name} to ssh"));
        let mut kill = Command::new("/bin/kill");
        kill.args([format!("-{name}"), self.ssh.id().to_string()]);
        call(&mut kill);
        self.step(&format!("sent {name}"));
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        // Also one that sleeps. sshd ends with it.
        self.step("ending ssh");
        self.ssh.kill().unwrap();
        let ssh = end(&mut self.ssh);
        self.step("waiting for the end of rd-ssh and sshd");
        let sshd = end(&mut self.sshd);
        if sshd.is_none() {
            // sshd loses its connection with it.
            self.sshd.kill().unwrap();
        }
        fs::remove_dir_all(&self.folder).unwrap();
        self.step(&format!("ended: ssh {ssh:?}, rd-ssh {sshd:?}"));
        // A second panic would hide the first one.
        assert!(
            thread::panicking() || (ssh.is_some() && sshd.is_some()),
            "did not end"
        );
    }
}

fn whoami() -> String {
    let name = within("id did not end", || {
        Command::new("/usr/bin/id").arg("-un").output()
    });
    String::from_utf8(name.unwrap().stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

#[test]
fn an_idle_session_stays() {
    let mut login = Login::new("idle", 3);
    login.step("idle for 8 s");
    // Twice as long as sshd waits for a client that is gone.
    thread::sleep(Duration::from_secs(8));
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
    login.step("waiting until sshd gives up");
    end(&mut login.sshd).expect("sshd did not give up");
    let waited = started.elapsed().as_secs_f64();
    assert!((2.0..10.0).contains(&waited), "{waited} s");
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
