//! Restarting a host. Its own program does that over SSH in Terminal, so that Porthole never sees a password.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::Command,
};

use anyhow::{Result, ensure};

use crate::tailnet::Host;

/// What Terminal shall run. It removes itself, so that nobody can open it again by accident.
pub fn script(user: &str, host: &Host, program: &str) -> Result<String> {
    let args = arguments(user, host)?.map(|arg| format!("'{arg}'"));
    Ok(format!(
        "#!/bin/bash\nrm -- \"$0\"; exec /usr/bin/ssh -t {} '{program}'\n",
        args.join(" ")
    ))
}

/// For `ssh`, without anything that a shell could take for something else.
fn arguments(user: &str, host: &Host) -> Result<[String; 8]> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    ensure!(
        !user.is_empty() && user.chars().all(is_plain),
        "“{user}” is not the short name of a macOS user"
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
