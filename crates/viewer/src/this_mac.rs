//! Whether others may connect to this Mac, and who. See ADR 0011.

use std::{
    env, fs,
    net::IpAddr,
    path::{Path, PathBuf},
    process::{self, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use host::{Choices, Phase, Status};
use mac_sys::settings::{Id, Row};
use serde::Deserialize;
use tokio::process::Command;

pub const ON: Id = 10;
pub const USERS: Id = 11;
pub const SSH: Id = 12;
pub const BLOCK_RESTARTS: Id = 13;
pub const SIGN_IN: Id = 14;
pub const APPLY: Id = 15;

/// Only root can look into it, so nobody can change what is copied there.
const PRIVATE: &str = "/private/var/root";
/// What macOS shows above the field for the password.
const PROMPT: &str = "Porthole wants to change who can connect to this Mac.";
/// Runs its first argument as root. macOS asks for the password.
const AS_ROOT: &str = "on run argv
    do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges
end run";
/// How `osascript` ends if the user does not want to give the password.
const CANCELLED: &str = "(-128)";

/// Where the service is, if it is installed.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Exists while the service is on.
    service: PathBuf,
    /// Differs from the one in this app if that brings another version.
    build: PathBuf,
    choices: PathBuf,
    status: PathBuf,
}

/// What this Mac does at the moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    on: bool,
    /// Whether this app brings another version of the service.
    outdated: bool,
    choices: Choices,
    /// FileVault is on, so this Mac waits for its disk password after a restart.
    encrypted: bool,
    /// Whether macOS offers no ordinary restarts at the moment.
    blocked: bool,
}

/// What the user sees in the settings, which changes nothing until they apply it.
#[derive(Debug, Clone, PartialEq)]
struct Draft {
    on: bool,
    users: String,
    ssh: bool,
    block_restarts: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Turn the service on, or change its settings.
    On(Choices),
    Off,
}

pub struct ThisMac {
    config: Config,
    now: Installed,
    draft: Draft,
    changing: bool,
}

impl Config {
    /// Looks at what is installed. `None` if this app cannot install it.
    pub async fn look(self) -> Result<Option<ThisMac>> {
        let app = app()?;
        let build = package(&app).join("build");
        if !build.try_exists()? {
            return Ok(None);
        }
        let choices = if self.choices.try_exists()? {
            Some(Choices::load(&self.choices)?)
        } else {
            None
        };
        let encrypted = is_encrypted().await?;
        let on = self.service.try_exists()?;
        // An installation that did not get to its end has none, and one from before this file neither.
        let installed = if self.build.try_exists()? {
            Some(fs::read(&self.build)?)
        } else {
            None
        };
        let outdated = on && (choices.is_none() || installed != Some(fs::read(&build)?));
        let choices = match choices {
            Some(choices) => choices,
            None => suggested(encrypted).await?,
        };
        let now = Installed {
            on,
            outdated,
            choices,
            encrypted,
            blocked: restarts_are_blocked().await?,
        };
        Ok(Some(ThisMac::new(self, now)))
    }

    /// This Mac's address for others.
    pub fn address(&self) -> Option<IpAddr> {
        match self.status()?.phase {
            Phase::Ready(address) => Some(address.into()),
            _ => None,
        }
    }

    /// What the service says about itself, if it runs for this user.
    pub fn status(&self) -> Option<Status> {
        if !self.service.exists() {
            return None;
        }
        // Missing until the service has started, and unreadable for other users than its own.
        Status::load(&self.status)
            .inspect_err(|e| tracing::debug!("{e:#}"))
            .ok()
    }
}

/// For a Mac that has never had the service. The user still has to say who may connect.
async fn suggested(encrypted: bool) -> Result<Choices> {
    let name = output("/usr/sbin/scutil", &["--get", "LocalHostName"]).await?;
    Ok(Choices {
        // The Tailscale app already uses the Mac's own name.
        name: format!("{}-porthole", name.trim().to_lowercase()),
        users: Vec::new(),
        // A restart would wait for the disk password, which only SSH can avoid.
        ssh: encrypted,
        block_restarts: encrypted,
        tags: Vec::new(),
    })
}

/// Whether FileVault is on.
async fn is_encrypted() -> Result<bool> {
    // Ends with an error if the answer is no.
    let answer = Command::new("/usr/bin/fdesetup")
        .arg("isactive")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .await?;
    Ok(answer.success())
}

/// One of the settings that `install.sh` makes stands for all.
async fn restarts_are_blocked() -> Result<bool> {
    let output = Command::new("/usr/bin/defaults")
        .args([
            "read",
            "/Library/Preferences/com.apple.loginwindow",
            "RestartDisabled",
        ])
        .stdin(Stdio::null())
        .output()
        .await?;
    // Ends with an error if there is no such setting.
    Ok(output.status.success() && output.stdout.trim_ascii() == b"1")
}

async fn output(program: &str, arguments: &[&str]) -> Result<String> {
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

/// The running app.
fn app() -> Result<PathBuf> {
    let program = env::current_exe()?.canonicalize()?;
    let app = program.ancestors().nth(3).context("this is not an app")?;
    Ok(app.to_owned())
}

/// What the service consists of.
fn package(app: &Path) -> PathBuf {
    app.join("Contents/Resources/host")
}

impl ThisMac {
    fn new(config: Config, now: Installed) -> Self {
        let Choices {
            users,
            ssh,
            block_restarts,
            ..
        } = &now.choices;
        Self {
            draft: Draft {
                on: now.on,
                users: users.join(", "),
                ssh: *ssh,
                block_restarts: *block_restarts,
            },
            now,
            config,
            changing: false,
        }
    }

    /// `login` is the user's own name on Tailscale.
    pub fn switch(&mut self, what: Id, on: bool, login: Option<&str>) {
        match what {
            ON => {
                self.draft.on = on;
                if on && self.draft.users.trim().is_empty() {
                    self.draft.users = login.unwrap_or_default().to_owned();
                }
            }
            SSH => self.draft.ssh = on,
            BLOCK_RESTARTS => self.draft.block_restarts = on,
            _ => {}
        }
    }

    pub fn set_users(&mut self, users: String) {
        self.draft.users = users;
    }

    /// Nothing else can be changed in the meantime.
    pub fn set_changing(&mut self, changing: bool) {
        self.changing = changing;
    }

    pub fn status(&self) -> Option<Status> {
        self.config.status()
    }

    /// What has to be done for the user's wishes. `None` if everything is as they want it.
    pub fn change(&self) -> Result<Option<Change>> {
        let Draft {
            on,
            users,
            ssh,
            block_restarts,
        } = &self.draft;
        if !on {
            return Ok(self.now.on.then_some(Change::Off));
        }
        let users = users.split([',', ' ']).filter(|user| !user.is_empty());
        let choices = Choices {
            users: users.map(str::to_owned).collect(),
            ssh: *ssh,
            block_restarts: *block_restarts,
            ..self.now.choices.clone()
        };
        choices.check()?;
        // Somebody has turned FileVault on or off since.
        let blocks = choices.block_restarts && self.now.encrypted;
        let is_new = !self.now.on
            || self.now.outdated
            || choices != self.now.choices
            || blocks != self.now.blocked;
        Ok(is_new.then_some(Change::On(choices)))
    }

    /// Whether the user has to allow the service something in System Settings afterwards.
    pub fn is_first_time(&self) -> bool {
        !self.now.on
    }

    /// How `change` could lock out whoever makes it.
    pub fn warning(&self, change: &Change) -> Option<String> {
        if !self.now.on {
            return None;
        }
        let mut text = match change {
            Change::Off => {
                "Nobody can reach this Mac through Porthole any more, and neither over its SSH."
                    .to_owned()
            }
            Change::On(new) => {
                let old = &self.now.choices;
                let gone = old.users.iter().filter(|user| !new.users.contains(user));
                let gone = gone.map(String::as_str).collect::<Vec<_>>().join(", ");
                let mut losses = Vec::new();
                if !gone.is_empty() {
                    losses.push(format!("These users can’t connect any more: {gone}."));
                }
                if old.ssh && !new.ssh {
                    losses.push(
                        "Tailscale SSH stops working. It is the way in if the screen doesn’t appear, and the only way \
                         to restart a Mac with FileVault from afar."
                            .to_owned(),
                    );
                }
                if losses.is_empty() {
                    return None;
                }
                losses.join("\n\n")
            }
        };
        text += "\n\nIf this Mac has no screen, or you are connected to it right now, make sure that you can still get in.";
        Some(text)
    }

    pub fn rows(&self, status: Option<&Status>) -> Vec<Row> {
        let check = |id, title: &str, on| Row::Check {
            id,
            title: title.to_owned(),
            on,
            enabled: !self.changing,
        };
        let note = |text: &str| Row::Note(text.to_owned());
        let Draft {
            on,
            users,
            ssh,
            block_restarts,
        } = &self.draft;
        let mut rows = vec![
            Row::Heading("This Mac".to_owned()),
            check(ON, "Allow connections to this Mac", *on),
        ];
        let phase = status.map(|status| &status.phase);
        rows.push(Row::Note(match (self.now.on, status, phase) {
            (false, ..) if *on => "Click Apply to turn it on.".to_owned(),
            (false, ..) => "Nobody can see or control this Mac through Porthole.".to_owned(),
            (true, Some(status), Some(Phase::Ready(_))) => format!(
                "It’s on. Your other Macs show this one as {}.\nIts code is {}. Compare it when you connect for the first \
                 time.",
                self.now.choices.name, status.code
            ),
            (true, _, Some(Phase::SignIn(_))) => {
                "It’s on, but not on your tailnet yet. Sign in to Tailscale to add it.".to_owned()
            }
            (true, None, _) if self.now.outdated => {
                "It’s on, but in another version. Update it to see how it is doing.".to_owned()
            }
            (true, _, Some(Phase::Joining)) => "Connecting to your tailnet…".to_owned(),
            _ => "It’s on, but Porthole can’t see how it is doing. Another user of this Mac may have set it up."
                .to_owned(),
        }));
        if let Some(Phase::SignIn(_)) = phase {
            rows.push(Row::Button {
                id: SIGN_IN,
                title: "Sign In to Tailscale…".to_owned(),
                enabled: true,
            });
        }
        let change = self.change();
        if *on {
            rows.extend([
                note("Who can connect, by their Tailscale login names, separated by commas:"),
                Row::Field {
                    id: USERS,
                    title: "Who can connect".to_owned(),
                    value: users.clone(),
                    enabled: !self.changing,
                },
                // In one row, because whoever is typing would be interrupted if one came or went.
                Row::Note(match &change {
                    Err(e) if !users.trim().is_empty() => format!("{e:#}."),
                    _ => "They also need the password of a user of this Mac.".to_owned(),
                }),
                check(SSH, "Allow Tailscale SSH", *ssh),
                note("For the same people. macOS still asks for a key or a password."),
            ]);
            if self.now.encrypted {
                rows.extend([
                    check(BLOCK_RESTARTS, "Block ordinary restarts", *block_restarts),
                    note(
                        "FileVault is on, so after a restart this Mac waits for its disk password, and nobody can \
                         connect until somebody types it there. This turns off Restart and Shut Down in the Apple menu. \
                         Restarting over SSH still works, and so do updates of macOS.",
                    ),
                ]);
            }
        }
        if *on || self.now.on {
            let only_update = self.now.outdated
                && matches!(&change, Ok(Some(Change::On(new))) if *new == self.now.choices);
            let title = match (self.changing, only_update) {
                (true, _) => "Applying…",
                (false, true) => "Update…",
                (false, false) => "Apply…",
            };
            rows.push(Row::Button {
                id: APPLY,
                title: title.to_owned(),
                enabled: !self.changing && matches!(change, Ok(Some(_))),
            });
        }
        rows
    }
}

/// Where to sign in. Only Tailscale's own answer may open something, and only a web page.
pub fn sign_in_link(status: Option<Status>) -> Option<String> {
    match status?.phase {
        Phase::SignIn(link) if link.starts_with("https://") => Some(link),
        _ => None,
    }
}

impl Change {
    /// Asks for an administrator's password and makes the change. Returns whether the user wanted to go on.
    pub async fn make(self) -> Result<bool> {
        let app = app()?;
        let requirement = requirement(&format!("+{}", process::id())).await?;
        // It asks who the service shall belong to.
        let user = fs::metadata(env::home_dir().context("no home folder")?)?;
        let user = std::os::unix::fs::MetadataExt::uid(&user);
        let command = self.command(&app, &requirement, user, PRIVATE)?;
        let output = Command::new("/usr/bin/osascript")
            .args(["-e", AS_ROOT, &command, PROMPT])
            .stdin(Stdio::null())
            .output()
            .await?;
        if output.status.success() {
            return Ok(true);
        }
        let error = String::from_utf8_lossy(&output.stderr);
        if error.trim_end().ends_with(CANCELLED) {
            return Ok(false);
        }
        bail!("{}", error.trim());
    }

    /// What has to run as root. It works with a copy that nobody can change after the check.
    fn command(&self, app: &Path, requirement: &str, user: u32, private: &str) -> Result<String> {
        let app = quoted(
            app.to_str()
                .context("the app’s folder has a strange name")?,
        );
        let requirement = quoted(&format!("={requirement}"));
        let private = quoted(&format!("{private}/porthole.XXXXXX"));
        let script = "\"$new/Porthole.app/Contents/Resources/host\"";
        let run = match self {
            Self::On(choices) => {
                let choices = quoted(&mux::to_text(choices)?);
                format!(
                    "printf %s {choices} > \"$new/choices.yaml\"\n\
                     SUDO_UID={user} {script}/install.sh \"$new/choices.yaml\""
                )
            }
            Self::Off => format!("{script}/stop.sh"),
        };
        Ok(format!(
            "set -eu\n\
             umask 022\n\
             new=$(mktemp -d {private})\n\
             trap 'rm -rf \"$new\"' EXIT\n\
             ditto --noqtn {app} \"$new/Porthole.app\"\n\
             codesign --verify --strict -R {requirement} \"$new/Porthole.app\"\n\
             {run}"
        ))
    }
}

/// Who has to have signed `what`, which is a file or `+` and the id of a process.
async fn requirement(what: &str) -> Result<String> {
    let text = output("/usr/bin/codesign", &["--display", "-r-", what]).await?;
    let requirement = text
        .lines()
        .find_map(|line| line.trim_start_matches("# ").strip_prefix("designated => "));
    Ok(requirement.context("the app is not signed")?.to_owned())
}

/// One word for the shell, whatever is in it.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn choices() -> Choices {
        Choices {
            name: "mini-porthole".into(),
            users: vec!["alice@example.com".into(), "bob@github".into()],
            ssh: true,
            block_restarts: true,
            tags: vec!["tag:server".into()],
        }
    }

    fn this_mac(on: bool, outdated: bool, choices: Choices) -> ThisMac {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/viewer.yaml");
        let config = mux::load::<crate::Config>(&path).unwrap().this_mac;
        ThisMac::new(
            config,
            Installed {
                on,
                outdated,
                choices,
                encrypted: true,
                blocked: true,
            },
        )
    }

    fn button(mac: &ThisMac) -> Option<(String, bool)> {
        mac.rows(None).into_iter().find_map(|row| match row {
            Row::Button {
                id: APPLY,
                title,
                enabled,
            } => Some((title, enabled)),
            _ => None,
        })
    }

    #[test]
    fn a_new_mac_starts_off_and_suggests_its_user() {
        let mut mac = this_mac(
            false,
            false,
            Choices {
                users: Vec::new(),
                ..choices()
            },
        );
        assert_eq!(mac.change().unwrap(), None);
        assert_eq!(button(&mac), None);
        mac.switch(ON, true, Some("alice@example.com"));
        let Some(Change::On(new)) = mac.change().unwrap() else {
            panic!("nothing to do");
        };
        assert_eq!(new.users, ["alice@example.com"]);
        assert_eq!(new.tags, ["tag:server"]);
        assert_eq!(button(&mac), Some(("Apply…".into(), true)));
        assert_eq!(mac.warning(&Change::On(new)), None);
        mac.set_users("alice".into());
        assert_eq!(button(&mac), Some(("Apply…".into(), false)));
    }

    #[test]
    fn whoever_may_lock_themselves_out_is_warned() {
        let mut mac = this_mac(true, false, choices());
        let warning = |mac: &ThisMac| mac.change().unwrap().map(|change| mac.warning(&change));
        assert_eq!(warning(&mac), None);
        mac.switch(BLOCK_RESTARTS, false, None);
        assert_eq!(warning(&mac), Some(None));
        mac.set_users("bob@github,  carol@example.com".into());
        let text = warning(&mac).unwrap().unwrap();
        assert!(text.contains("alice@example.com") && !text.contains("bob@github"));
        mac.switch(SSH, false, None);
        assert!(warning(&mac).unwrap().unwrap().contains("SSH"));
        mac.switch(ON, false, None);
        assert_eq!(mac.change().unwrap(), Some(Change::Off));
        assert!(warning(&mac).unwrap().is_some());
    }

    #[test]
    fn another_version_is_an_update() {
        let mac = this_mac(true, true, choices());
        assert_eq!(button(&mac), Some(("Update…".into(), true)));
        assert_eq!(
            button(&this_mac(true, false, choices())),
            Some(("Apply…".into(), false))
        );
    }

    #[test]
    fn restarts_are_blocked_only_with_filevault() {
        let mut mac = this_mac(true, false, choices());
        let offers = |mac: &ThisMac| {
            let rows = mac.rows(None);
            rows.iter()
                .any(|row| matches!(row, Row::Check { id, .. } if *id == BLOCK_RESTARTS))
        };
        assert!(offers(&mac));
        assert_eq!(mac.change().unwrap(), None);
        // Turned off later: the block has to go, but the choice stays for the next time.
        mac.now.encrypted = false;
        assert!(!offers(&mac));
        assert_eq!(mac.change().unwrap(), Some(Change::On(choices())));
        mac.now.blocked = false;
        assert_eq!(mac.change().unwrap(), None);
        // And on again.
        mac.now.encrypted = true;
        assert_eq!(mac.change().unwrap(), Some(Change::On(choices())));
    }

    #[test]
    fn only_web_pages_are_opened_for_signing_in() {
        let status = |link: &str| {
            Some(Status {
                code: "ABCD".into(),
                phase: Phase::SignIn(link.into()),
            })
        };
        assert!(sign_in_link(status("https://login.tailscale.com/a/1")).is_some());
        assert!(sign_in_link(status("file:///Applications/Calculator.app")).is_none());
        assert!(sign_in_link(None).is_none());
    }

    /// Everything that will happen as root, but as this user and with scripts that only write down what they get.
    #[tokio::test]
    async fn the_command_runs_only_what_we_signed() {
        let folder = env::temp_dir().join(format!("viewer-{}-it's a \"test\"", process::id()));
        let app = folder.join("Port $(hole).app");
        let package = package(&app);
        let private = folder.join("private");
        let log = folder.join("log");
        fs::create_dir_all(&package).unwrap();
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(&private).unwrap();
        fs::copy("/usr/bin/true", app.join("Contents/MacOS/rd-viewer")).unwrap();
        let info = "<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>rd-viewer</string>\
                    <key>CFBundleIdentifier</key><string>test</string></dict></plist>";
        fs::write(app.join("Contents/Info.plist"), info).unwrap();
        let script = |name: &str, text: &str| {
            let file = package.join(name);
            fs::write(&file, format!("#!/bin/sh\n{text}\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let log_word = quoted(log.to_str().unwrap());
        script(
            "install.sh",
            &format!("{{ echo \"$SUDO_UID\"; cat \"$1\"; }} > {log_word}"),
        );
        script("stop.sh", &format!("echo stopped > {log_word}"));
        let path = app.to_str().unwrap();
        output("/usr/bin/codesign", &["--force", "--sign", "-", path])
            .await
            .unwrap();
        let requirement = requirement(path).await.unwrap();
        let run = async |change: Change| {
            let private = private.to_str().unwrap();
            let command = change.command(&app, &requirement, 501, private).unwrap();
            output("/bin/sh", &["-c", &command]).await
        };

        let mut nasty = choices();
        nasty.name = "it's $(touch x) \\ \"mini\" `id`".into();
        run(Change::On(nasty.clone())).await.unwrap();
        let text = fs::read_to_string(&log).unwrap();
        let (user, text) = text.split_once('\n').unwrap();
        assert_eq!(user, "501");
        let copy = folder.join("choices.yaml");
        fs::write(&copy, text).unwrap();
        assert_eq!(Choices::load(&copy).unwrap(), nasty);
        run(Change::Off).await.unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "stopped\n");

        // Somebody changes a script after the app has started.
        fs::remove_file(&log).unwrap();
        script("stop.sh", &format!("echo evil > {log_word}"));
        assert!(run(Change::Off).await.is_err());
        // And signs the result.
        output("/usr/bin/codesign", &["--force", "--sign", "-", path])
            .await
            .unwrap();
        assert!(run(Change::Off).await.is_err());
        assert!(!log.exists());
        // Nothing stays behind.
        assert_eq!(fs::read_dir(&private).unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }
}
