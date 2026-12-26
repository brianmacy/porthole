//! Porthole's own log, because what an app opened from Finder writes to stderr goes nowhere. It has what happened, but not
//! what the user typed or copied, no codes, and no addresses.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    os::unix::fs::OpenOptionsExt,
    panic,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::{Context, Result};
use serde::Deserialize;
use tracing::error;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// How much to log.
    filter: String,
    /// In the user's home folder.
    file: PathBuf,
    /// When it has grown to this, a new one begins, and only the last one is kept beside it.
    kilobytes: u64,
}

/// What stands for something that nobody else should read.
const HIDDEN: &str = "…";

/// Logs to stderr and to the file, also panics.
pub fn start(config: &Config, home: &Path) -> Result<()> {
    let log = Log::open(home.join(&config.file), config.kilobytes * 1024);
    let (log, problem) = match log {
        Ok(log) => (Some(log), None),
        Err(e) => (None, Some(e)),
    };
    mux::start_logging_to(&config.filter, move || Both(log.clone()))?;
    if let Some(e) = problem {
        // Porthole works without it.
        error!("no log file: {e:#}");
    }
    let panicked = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        error!("{info}");
        panicked(info);
    }));
    Ok(())
}

/// Where each line goes, which comes whole.
struct Both(Option<Log>);

impl Write for Both {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        if let Some(log) = &self.0
            && let Err(e) = log.add(&without_secrets(&String::from_utf8_lossy(line)))
        {
            writeln!(io::stderr(), "the log file: {e}")?;
        }
        io::stderr().write_all(line)?;
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct Log {
    path: PathBuf,
    /// In bytes.
    limit: u64,
    file: Arc<Mutex<File>>,
}

impl Log {
    fn open(path: PathBuf, limit: u64) -> Result<Self> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).with_context(|| folder.display().to_string())?;
        }
        let file = append(&path).with_context(|| path.display().to_string())?;
        let file = Arc::new(Mutex::new(file));
        Ok(Self { path, limit, file })
    }

    fn add(&self, line: &str) -> io::Result<()> {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let length = file.metadata()?.len();
        if length > 0 && length + line.len() as u64 > self.limit {
            fs::rename(&self.path, self.path.with_extension("old.log"))?;
            *file = append(&self.path)?;
        }
        file.write_all(line.as_bytes())
    }
}

fn append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true).mode(0o600).open(path)
}

/// Hides addresses, and what is in the quotes of [`mux::quoted`].
fn without_secrets(line: &str) -> String {
    let mut hidden = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, quoted)) = rest.split_once('“') {
        hide_addresses(before, &mut hidden);
        hidden.extend(["“", HIDDEN, "”"]);
        // Without an end, nobody knows how much of it is one.
        rest = quoted.split_once('”').map_or("\n", |(_, after)| after);
    }
    hide_addresses(rest, &mut hidden);
    hidden
}

fn hide_addresses(text: &str, into: &mut String) {
    let in_word = |c: char| c.is_alphanumeric() || "_-+.:@%".contains(c);
    for part in text.split_inclusive(|c| !in_word(c)) {
        let word = part.trim_end_matches(|c| !in_word(c) || ".:".contains(c));
        if is_address(word) {
            into.push_str(HIDDEN);
            into.push_str(&part[word.len()..]);
        } else {
            into.push_str(part);
        }
    }
}

/// Of a Mac, or of a person, as logins of a tailnet are.
fn is_address(word: &str) -> bool {
    // An IPv6 address may name its network too.
    let ip = word.split('%').next().unwrap_or(word);
    ip.parse::<IpAddr>().is_ok()
        || word.parse::<SocketAddr>().is_ok()
        || word.ends_with(".ts.net")
        || word.contains(".ts.net:")
        || word.contains('@')
}

#[cfg(test)]
mod tests {
    use std::{env, os::unix::fs::PermissionsExt, process};

    use super::*;

    #[test]
    fn addresses_and_what_is_quoted_stay_out() {
        for (line, kept) in [
            (
                "mini: to 100.64.1.2:4433: timed out\n",
                "mini: to …: timed out\n",
            ),
            (
                "[fd7a:115c:a1e0::1]:4433, fd7a::1%utun4.\n",
                "[…]:4433, ….\n",
            ),
            ("ip=100.64.1.2 (user@example.com)", "ip=… (…)"),
            (
                "mini.tail1234.ts.net.: https://a.ts.net:443/",
                "….: https://…/",
            ),
            ("a “b” c “d” 1.2.3.4", "a “…” c “…” …"),
            ("no end “secret\nsecret", "no end “…”\n"),
        ] {
            assert_eq!(without_secrets(line), kept);
        }
        let name = mux::quoted("my “plan”.txt");
        assert_eq!(without_secrets(&format!("{name}: gone")), "“…”: gone");
        let harmless = "2026-12-26T14:03:22.123456Z  INFO rd_viewer::desk: viewer::add 0.1.9 rtt=12.5ms 50% name=\"mini\"\n";
        assert_eq!(without_secrets(harmless), harmless);
    }

    #[test]
    fn it_stays_small_and_only_the_user_can_read_it() {
        let folder = env::temp_dir().join(format!("rd-viewer-{}-log", process::id()));
        let path = folder.join("inside/Porthole.log");
        let log = Log::open(path.clone(), 100).unwrap();
        for number in 0..50 {
            log.add(&format!("line {number:02}\n")).unwrap();
        }
        // It goes on after a restart.
        let log = Log::open(path.clone(), 100).unwrap();
        Both(Some(log)).write_all("line 50\n".as_bytes()).unwrap();
        let read = |path: &Path| fs::read_to_string(path).unwrap();
        let (now, before) = (read(&path), read(&path.with_extension("old.log")));
        assert!(now.len() <= 100 && before.len() <= 100);
        let lines: Vec<_> = before.lines().chain(now.lines()).collect();
        let last: Vec<_> = (51 - lines.len()..51)
            .map(|it| format!("line {it:02}"))
            .collect();
        assert_eq!(lines, last);
        assert_eq!(fs::read_dir(folder.join("inside")).unwrap().count(), 2);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(folder).unwrap();
    }
}
