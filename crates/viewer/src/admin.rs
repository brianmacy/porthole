//! Running commands, also as root, which macOS asks an administrator's password for. The app never sees the password.

use std::process::Stdio;

use anyhow::{Context, Result, bail, ensure};
use tokio::process::Command;

/// Runs its first argument as root. macOS asks for the password.
const AS_ROOT: &str = "on run argv
    do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges
end run";
/// How `osascript` ends if the user does not want to give the password.
const CANCELLED: &str = "(-128)";

/// Runs `command` with the shell as root, after macOS has shown `prompt` and asked for an administrator's password. Returns
/// what it writes, or `None` if the user did not want to go on.
pub async fn as_root(command: &str, prompt: &str) -> Result<Option<String>> {
    let output = Command::new("/usr/bin/osascript")
        .args(["-e", AS_ROOT, command, prompt])
        .stdin(Stdio::null())
        .output()
        .await?;
    if output.status.success() {
        return Ok(Some(String::from_utf8(output.stdout)?));
    }
    let error = String::from_utf8_lossy(&output.stderr);
    if error.trim_end().ends_with(CANCELLED) {
        return Ok(None);
    }
    bail!("{}", error.trim());
}

/// What `program` writes, if it succeeds.
pub async fn output(program: &str, arguments: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| program.to_owned())?;
    let error = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "{program}: {}", error.trim());
    Ok(String::from_utf8(output.stdout)?)
}

/// One word for the shell, whatever is in it.
pub fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}
