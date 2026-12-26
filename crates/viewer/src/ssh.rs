//! Restarting a host, and getting a code for this Mac there. The host's own programs do that over SSH in Terminal, so that
//! Porthole never sees a password.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use mux::Code;
use tokio::time::sleep;

use crate::{admin::quoted, tailnet::Host};

/// How often to look for the code.
const LOOK: Duration = Duration::from_millis(300);

/// What Terminal shall run. It removes itself, so that nobody can open it again by accident.
pub fn script(user: &str, host: &Host, program: &str) -> Result<String> {
    Ok(format!(
        "#!/bin/bash\nrm -- \"$0\"; exec {}\n",
        command(user, host, program)?
    ))
}

fn command(user: &str, host: &Host, program: &str) -> Result<String> {
    let args = arguments(user, host)?.map(|arg| format!("'{arg}'"));
    Ok(format!("/usr/bin/ssh -t {} '{program}'", args.join(" ")))
}

/// Gets codes that let this Mac in from one host.
pub struct CodeGetter {
    pub host: Host,
    /// The program there that makes one.
    pub program: String,
    /// For files, in the user's own folder.
    pub folder: PathBuf,
}

impl CodeGetter {
    /// Opens Terminal, where `user` types their password on the host. Then [`Self::code`] gets the code.
    pub fn open(&self, user: &str) -> Result<()> {
        let script = self.script(user)?;
        self.forget()?;
        open(&self.file().with_extension("command"), &script)
    }

    /// Waits for the code, which works only once.
    pub async fn code(&self) -> Result<Code> {
        loop {
            if let Some(code) = self.look()? {
                self.forget()?;
                return Ok(code);
            }
            sleep(LOOK).await;
        }
    }

    /// Where Terminal leaves what the host says.
    fn file(&self) -> PathBuf {
        self.folder
            .join(format!("new-code-{}", self.host.address.ip()).replace(['.', ':'], "-"))
    }

    /// The password is not in there, because the host does not show it.
    fn script(&self, user: &str) -> Result<String> {
        let file = self.file();
        let file = quoted(file.to_str().context("a strange folder name")?);
        let command = command(user, &self.host, &self.program)?;
        Ok(format!(
            "#!/bin/bash\nrm -- \"$0\"; umask 077; {command} | tee {file}\n"
        ))
    }

    fn look(&self) -> Result<Option<Code>> {
        let file = self.file();
        if !file.try_exists()? {
            return Ok(None);
        }
        let text = fs::read(file)?;
        // Only whole lines.
        let text = String::from_utf8_lossy(&text);
        let lines = text.split_inclusive('\n').filter(|it| it.ends_with('\n'));
        Ok(lines.filter_map(Code::parse).next_back())
    }

    fn forget(&self) -> Result<()> {
        let file = self.file();
        if file.try_exists()? {
            fs::remove_file(file)?;
        }
        Ok(())
    }
}

/// For `ssh`, without anything that a shell could take for something else.
fn arguments(user: &str, host: &Host) -> Result<[String; 8]> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    ensure!(
        !user.is_empty() && user.chars().all(is_plain),
        "{} is not the short name of a macOS user",
        mux::quoted(user)
    );
    let name = host.name.replace(|c| !is_plain(c), "-");
    // The name finds the user's settings and the host's key, as if they had typed it. The address works without MagicDNS.
    Ok([
        "-o".to_owned(),
        format!("HostName={}", host.address.ip()),
        "-o".to_owned(),
        format!("HostKeyAlias={name}"),
        "-l".to_owned(),
        user.to_owned(),
        "--".to_owned(),
        name,
    ])
}

/// Opens `script` in Terminal.
pub fn open(file: &Path, script: &str) -> Result<()> {
    if file.try_exists()? {
        fs::remove_file(file)?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(file)?
        .write_all(script.as_bytes())?;
    let status = Command::new("/usr/bin/open").arg(file).status()?;
    ensure!(status.success(), "Terminal did not open");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> Host {
        Host {
            id: "n1".into(),
            name: name.into(),
            address: "100.64.0.7:4510".parse().unwrap(),
            online: true,
            owner: None,
        }
    }

    /// What ssh itself makes of the arguments.
    #[test]
    fn ssh_gets_the_address_the_name_and_the_user() {
        let args = arguments("alice", &host("basement-mini")).unwrap();
        let output = Command::new("/usr/bin/ssh")
            .args(["-F", "none", "-G"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        let settings = String::from_utf8(output.stdout).unwrap();
        for line in [
            "hostname 100.64.0.7",
            "hostkeyalias basement-mini",
            "user alice",
        ] {
            assert!(settings.lines().any(|it| it == line), "{line}: {settings}");
        }
    }

    #[tokio::test]
    async fn the_code_comes_from_what_the_host_says() {
        let folder = std::env::temp_dir().join(format!("porthole it's {}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let getter = CodeGetter {
            host: host("basement-mini"),
            program: "/new-code.sh".into(),
            folder: folder.clone(),
        };
        // The real script, with something else in place of ssh.
        let script = getter.script("alice").unwrap();
        let ssh = command("alice", &getter.host, &getter.program).unwrap();
        assert!(script.contains(&ssh));
        let run = |says: &str| {
            let script = script.replace(&ssh, &format!("printf '{says}'"));
            let file = folder.join("test.command");
            fs::write(&file, script).unwrap();
            let status = Command::new("/bin/bash")
                .arg(&file)
                .stdout(std::process::Stdio::null())
                .status();
            assert!(status.unwrap().success() && !file.exists());
        };
        run("Password:\\r\\nSorry, try again.\\r\\nPassword:");
        assert!(getter.look().unwrap().is_none());
        run("Password:\\r\\nABCD 23");
        assert!(getter.look().unwrap().is_none());
        run("Password:\\r\\nABCD 2345\\r\\nEnter this code on the new device.\\r\\n");
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &fs::metadata(getter.file()).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(getter.code().await.unwrap().to_string(), "ABCD 2345");
        // Nothing stays behind.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        assert!(getter.open("a;b").is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn nothing_reaches_the_shell() {
        for user in ["", "a b", "$(id)", "a'b", "a;b", "a\nb"] {
            assert!(
                script(user, &host("mini"), "/restart.sh").is_err(),
                "{user}"
            );
        }
        let script = script("alice", &host("Al's $(id) mini"), "/restart.sh").unwrap();
        assert!(
            script.contains("'HostKeyAlias=Al-s---id--mini'"),
            "{script}"
        );
        assert!(script.ends_with(" '/restart.sh'\n"), "{script}");
    }
}
