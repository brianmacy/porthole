//! Whether others may connect to this Mac, and who. See ADR 0011.

use std::{
    env, fs,
    net::IpAddr,
    path::{Path, PathBuf},
    process::{self, Stdio},
};

use anyhow::{Context, Result};
use host::{Choices, Phase, Status};
use mac_sys::settings::{Button, Control, Group, Id, Mark, Row};
use mux::Code;
use serde::Deserialize;
use tokio::process::Command;

use crate::{
    admin::{as_root, output, quoted},
    updates::{self, Version},
};

pub const ON: Id = 10;
pub const USERS: Id = 11;
pub const SSH: Id = 12;
pub const BLOCK_RESTARTS: Id = 13;
pub const SIGN_IN: Id = 14;
pub const APPLY: Id = 15;
pub const UPDATE: Id = 16;
pub const REVERT: Id = 17;
pub const PORT_MAPPING: Id = 18;
pub const NEW_CODE: Id = 19;
/// The first of the pages that help with a problem.
const HELP: Id = 40;

/// Below the settings while there is nothing to apply.
const UNCHANGED: &str = "Changes here need an administrator’s password.";
/// Only root can look into it, so nobody can change what is copied there.
const PRIVATE: &str = "/private/var/root";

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
    /// The script that makes a code for a new device.
    new_code: PathBuf,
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
    port_mapping: bool,
}

/// Makes a code for a new device. `None` if the user did not want to give the password.
pub async fn new_code(config: &Config) -> Result<Option<Code>> {
    let script = config.new_code.to_str();
    let script = quoted(script.context("the script has a strange name")?);
    let prompt = "Porthole wants to let a new device connect to this Mac.";
    let Some(text) = as_root(&script, prompt).await? else {
        return Ok(None);
    };
    let code = Code::parse(&text);
    code.context("the service made no code").map(Some)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Turn the service on, or change its settings.
    On(Choices),
    /// Install this app's version of the service, with the settings that it has.
    Update(Choices),
    Off,
}

pub struct ThisMac {
    config: Config,
    now: Installed,
    draft: Draft,
    /// The button that the user has clicked, until that is done.
    busy: Option<Id>,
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
        port_mapping: true,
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

/// The running app.
pub fn app() -> Result<PathBuf> {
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
            port_mapping,
            ..
        } = &now.choices;
        Self {
            draft: Draft {
                on: now.on,
                users: users.join(", "),
                ssh: *ssh,
                block_restarts: *block_restarts,
                port_mapping: *port_mapping,
            },
            now,
            config,
            busy: None,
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
            PORT_MAPPING => self.draft.port_mapping = on,
            _ => {}
        }
    }

    pub fn set_users(&mut self, users: String) {
        self.draft.users = users;
    }

    /// Nothing else can be changed in the meantime.
    pub fn set_busy(&mut self, button: Option<Id>) {
        self.busy = button;
    }

    pub fn is_updating(&self) -> bool {
        self.busy == Some(UPDATE)
    }

    pub fn status(&self) -> Option<Status> {
        self.config.status()
    }

    /// What brings the service to this app's version. `None` if it has it, or has no settings to keep.
    pub fn update(&self) -> Option<Change> {
        let choices = &self.now.choices;
        let can_update = self.now.on && self.now.outdated && choices.check().is_ok();
        can_update.then(|| Change::Update(choices.clone()))
    }

    /// What brings the service to another version of the app, which is being installed. `None` if this Mac has no service.
    pub fn update_with_app(&self) -> Option<Change> {
        let choices = &self.now.choices;
        (self.now.on && choices.check().is_ok()).then(|| Change::Update(choices.clone()))
    }

    /// What has to be done for the user's wishes. `None` if everything is as they want it.
    pub fn change(&self) -> Result<Option<Change>> {
        let Draft {
            on,
            users,
            ssh,
            block_restarts,
            port_mapping,
        } = &self.draft;
        if !on {
            return Ok(self.now.on.then_some(Change::Off));
        }
        let users = users.split([',', ' ']).filter(|user| !user.is_empty());
        let choices = Choices {
            users: users.map(str::to_owned).collect(),
            ssh: *ssh,
            block_restarts: *block_restarts,
            port_mapping: *port_mapping,
            ..self.now.choices.clone()
        };
        choices.check()?;
        // Somebody has turned FileVault on or off since.
        let blocks = choices.block_restarts && self.now.encrypted;
        let is_new = !self.now.on || choices != self.now.choices || blocks != self.now.blocked;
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
                "Nobody can reach this Mac through Porthole any more, not even with SSH.".to_owned()
            }
            Change::Update(_) => return None,
            Change::On(new) => {
                let old = &self.now.choices;
                let gone = old.users.iter().filter(|user| !new.users.contains(user));
                let gone = gone.map(String::as_str).collect::<Vec<_>>().join(", ");
                let mut losses = Vec::new();
                if !gone.is_empty() {
                    losses.push(format!("These people can’t connect any more: {gone}."));
                }
                if old.ssh && !new.ssh {
                    losses.push(
                        "Tailscale SSH stops working. It is the way in if the screen does not appear, and the only way \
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

    /// Asks whether the user wants `change`, and how to answer yes.
    pub fn question(change: &Change) -> (&'static str, &'static str) {
        match change {
            Change::Off => ("Turn off connections to this Mac?", "Turn Off"),
            Change::On(_) | Change::Update(_) => ("Apply these settings?", "Apply"),
        }
    }

    /// Whether others can connect to this Mac.
    pub fn is_on(&self) -> bool {
        self.now.on
    }

    /// Forgets what the user has changed and not applied.
    pub fn revert(&mut self) {
        *self = Self::new(self.config.clone(), self.now.clone());
    }

    fn is_edited(&self) -> bool {
        self.draft != Self::new(self.config.clone(), self.now.clone()).draft
    }

    /// What the settings show above everything else. `None` if there is no update.
    pub fn update_group(&self) -> Option<Group> {
        self.update()?;
        let title = if self.is_updating() {
            "Updating…"
        } else {
            "Update Service…"
        };
        Some(Group {
            title: String::new(),
            rows: vec![Row {
                mark: None,
                title: "The service has another version than this app".to_owned(),
                note: if self.is_edited() {
                    "Apply or revert your changes first. Applying them also updates the service."
                } else {
                    "Updating keeps your settings. Whoever is connected is cut off for a few seconds."
                }
                .to_owned(),
                control: Control::Button(Button {
                    id: UPDATE,
                    title: title.to_owned(),
                    // It would throw changes away that are not applied.
                    enabled: self.busy.is_none() && !self.is_edited(),
                }),
            }],
        })
    }

    pub fn groups(&self, status: Option<&Status>) -> Vec<Group> {
        let row = |title: &str, note: &str, control| Row {
            mark: None,
            title: title.to_owned(),
            note: note.to_owned(),
            control,
        };
        let enabled = self.busy.is_none();
        let switch = |id, on| Control::Switch { id, on, enabled };
        let Draft {
            on,
            users,
            ssh,
            block_restarts,
            port_mapping,
        } = &self.draft;
        let mut rows = vec![row(
            "Allow Connections to This Mac",
            match (on, self.now.on) {
                (true, false) => "Choose Apply Settings to turn it on.",
                (false, true) => "Choose Apply Settings to turn it off.",
                (false, false) => "Nobody can see or control this Mac through Porthole.",
                (true, true) => "The people below can see and control it from their own Macs.",
            },
            switch(ON, *on),
        )];
        if self.now.on {
            rows.extend(self.status_rows(status));
            rows.extend(Self::problem_rows(status));
        }
        let mut groups = vec![Group {
            title: String::new(),
            rows,
        }];
        if *on {
            let problem = self.change().err().filter(|_| !users.trim().is_empty());
            let mark = problem.is_some().then_some(Mark::Wrong);
            let note = match problem {
                Some(e) => format!("{e:#}."),
                None => {
                    "Their Tailscale login names, separated by commas. They also need the password of a user of this Mac."
                        .to_owned()
                }
            };
            let field = Control::Field {
                id: USERS,
                value: users.clone(),
                example: "alice@example.com, bob@example.com".to_owned(),
                enabled,
            };
            let mut rows = vec![
                Row {
                    mark,
                    ..row("People Who Can Connect", &note, field)
                },
                row(
                    "Allow Tailscale SSH",
                    "For the same people. macOS still asks for a key or a password.",
                    switch(SSH, *ssh),
                ),
                row(
                    "Ask the Router for a Direct Connection",
                    "Faster from some networks. Opens a port on your router for Porthole’s encrypted connection. If this \
                     is off, the connection may go through Tailscale’s relay.",
                    switch(PORT_MAPPING, *port_mapping),
                ),
            ];
            if self.now.encrypted {
                rows.push(row(
                    "Block Ordinary Restarts",
                    "After one, nobody can connect until somebody types the disk password here. Updates of macOS and \
                     Restart… in Porthole still work.",
                    switch(BLOCK_RESTARTS, *block_restarts),
                ));
            }
            groups.push(Group {
                title: String::new(),
                rows,
            });
        }
        groups
    }

    /// What is wrong with this Mac's place on the tailnet.
    fn problem_rows(status: Option<&Status>) -> impl Iterator<Item = Row> {
        let problems = status.map_or(&[][..], |status| &status.problems);
        (HELP..).zip(problems).map(|(id, problem)| Row {
            mark: Some(Mark::Wrong),
            title: problem.title.clone(),
            note: problem.text.clone(),
            control: match &problem.link {
                Some(_) => Control::Button(Button {
                    id,
                    title: "Open Page…".to_owned(),
                    enabled: true,
                }),
                None => Control::None,
            },
        })
    }

    /// How the service is doing.
    fn status_rows(&self, status: Option<&Status>) -> Vec<Row> {
        let row = |mark, title: &str, note: String, control| Row {
            mark: Some(mark),
            title: title.to_owned(),
            note,
            control,
        };
        let name = &self.now.choices.name;
        match status.map(|status| (&status.phase, status)) {
            Some((Phase::Ready(_), status)) => [
                Some(match &status.visitor {
                    Some(visitor) => row(Mark::Good, "Connected", visitor.clone(), Control::None),
                    None => row(
                        Mark::Good,
                        "Ready",
                        format!("Your other Macs show it as {name}."),
                        Control::None,
                    ),
                }),
                Some(Row {
                    mark: None,
                    title: "Code of This Mac".to_owned(),
                    note:
                        "A Mac that connects for the first time shows a code. It must be this one."
                            .to_owned(),
                    control: Control::Value {
                        name: "Code of This Mac".to_owned(),
                        text: status.code.clone(),
                    },
                }),
                // One from before cannot make a code, and lets everybody in.
                (!self.now.outdated).then(|| Row {
                    mark: None,
                    title: "New Devices".to_owned(),
                    note: "A new device needs a code from here to connect. It works once."
                        .to_owned(),
                    control: Control::Button(Button {
                        id: NEW_CODE,
                        title: "Create Code…".to_owned(),
                        enabled: self.busy.is_none(),
                    }),
                }),
            ]
            .into_iter()
            .flatten()
            .collect(),
            Some((Phase::SignIn(_), _)) => vec![row(
                Mark::Waiting,
                "Not signed in to Tailscale",
                "Sign in once to add this Mac to your network.".to_owned(),
                Control::Button(Button {
                    id: SIGN_IN,
                    title: "Sign In…".to_owned(),
                    enabled: true,
                }),
            )],
            Some((Phase::Joining, _)) => vec![row(
                Mark::Waiting,
                "Starting…",
                "It connects to Tailscale.".to_owned(),
                Control::None,
            )],
            None => vec![row(
                Mark::Waiting,
                "Status unknown",
                if self.now.outdated {
                    "The service has another version than this app."
                } else {
                    "Only administrators of this Mac can see it."
                }
                .to_owned(),
                Control::None,
            )],
        }
    }

    /// What is below the settings: a text, whether it says that something is wrong, and buttons. Nothing if there is nothing
    /// to apply.
    pub fn footer(&self) -> (String, bool, Vec<Button>) {
        if !self.draft.on && !self.now.on {
            return Default::default();
        }
        let change = self.change();
        let is_edited = self.is_edited();
        // An update does that too.
        let is_pending = is_edited || self.update().is_none();
        let note = match &change {
            _ if self.busy.is_some() => "macOS asks for an administrator’s password.",
            Err(_) if self.draft.users.trim().is_empty() => {
                "Enter who can connect before you apply."
            }
            Err(_) => "Correct who can connect before you apply.",
            Ok(Some(_)) if !is_pending => UNCHANGED,
            Ok(None) => UNCHANGED,
            Ok(Some(_)) if !self.now.on => "Not applied yet.",
            Ok(Some(_)) if is_edited => {
                "Not applied yet. Applying cuts off whoever is connected for a few seconds."
            }
            Ok(Some(_)) if self.now.blocked => {
                "Restarts are still blocked. Apply the settings again."
            }
            Ok(Some(_)) => "Restarts are not blocked yet. Apply the settings again.",
        };
        let can_apply = is_pending && matches!(change, Ok(Some(_)));
        // Only then is there something to apply that the user has not changed.
        let is_wrong = can_apply && !is_edited && self.now.on && self.busy.is_none();
        let apply = if self.busy == Some(APPLY) {
            "Applying…"
        } else {
            "Apply Settings…"
        };
        let button = |id, title: &str, enabled| Button {
            id,
            title: title.to_owned(),
            enabled: enabled && self.busy.is_none(),
        };
        let buttons = vec![
            button(REVERT, "Revert", is_edited),
            button(APPLY, apply, can_apply),
        ];
        (note.to_owned(), is_wrong, buttons)
    }
}

/// Where to sign in. Only Tailscale's own answer may open something, and only a web page.
pub fn sign_in_link(status: Option<Status>) -> Option<String> {
    match status?.phase {
        Phase::SignIn(link) if host::is_web_page(&link) => Some(link),
        _ => None,
    }
}

/// The page that helps with the problem whose button is `id`.
pub fn help_link(status: Option<Status>, id: Id) -> Option<String> {
    let at = usize::try_from(id.checked_sub(HELP)?).ok()?;
    let problem = status?.problems.into_iter().nth(at)?;
    problem.link.filter(|link| host::is_web_page(link))
}

impl Change {
    /// Where the user asked for it.
    pub fn button(&self) -> Id {
        match self {
            Self::Update(_) => UPDATE,
            Self::On(_) | Self::Off => APPLY,
        }
    }

    /// What macOS shows above the field for the password.
    fn prompt(&self) -> &'static str {
        match self {
            Self::Update(_) => {
                "Porthole wants to update its service on this Mac. Your settings stay as they are."
            }
            Self::On(_) => "Porthole wants to apply your settings for who can connect to this Mac.",
            Self::Off => "Porthole wants to stop all connections to this Mac.",
        }
    }

    /// Asks for an administrator's password and makes the change. Returns whether the user wanted to go on.
    pub async fn make(self) -> Result<bool> {
        let command = self.root_command(&app()?, updates::running()).await?;
        Ok(as_root(&command, self.prompt()).await?.is_some())
    }

    /// What makes the change as root with the scripts in `app`, which must have the same signature as this program, and version
    /// `oldest` or a newer one.
    pub async fn root_command(&self, app: &Path, oldest: Version) -> Result<String> {
        let requirement = requirement(&format!("+{}", process::id())).await?;
        self.command(app, (&requirement, oldest), PRIVATE)
    }

    /// What has to run as root. It works with a copy that nobody can change after the check, which covers everything in the
    /// app, nested code included.
    fn command(
        &self,
        app: &Path,
        (requirement, oldest): (&str, Version),
        private: &str,
    ) -> Result<String> {
        let app = quoted(
            app.to_str()
                .context("the app’s folder has a strange name")?,
        );
        let requirement = quoted(&format!(
            "=({requirement}) and info[CFBundleShortVersionString] >= \"{oldest}\""
        ));
        let private = quoted(&format!("{private}/porthole.XXXXXX"));
        let script = "\"$new/Porthole.app/Contents/Resources/host\"";
        let run = match self {
            Self::On(choices) | Self::Update(choices) => {
                let choices = quoted(&mux::to_text(choices)?);
                format!(
                    "printf %s {choices} > \"$new/choices.yaml\"\n\
                     {script}/install.sh \"$new/choices.yaml\""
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
             codesign --verify --strict --deep -R {requirement} \"$new/Porthole.app\"\n\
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
            port_mapping: true,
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

    fn button(mac: &ThisMac, which: Id) -> Option<(String, bool)> {
        let groups = mac.update_group().into_iter().chain(mac.groups(None));
        let rows = groups.flat_map(|group| group.rows);
        let buttons = rows.filter_map(|row| match row.control {
            Control::Button(button) => Some(button),
            _ => None,
        });
        let mut all = buttons.chain(mac.footer().2);
        let button = all.find(|button| button.id == which)?;
        Some((button.title, button.enabled))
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
        assert_eq!(button(&mac, APPLY), None);
        mac.switch(ON, true, Some("alice@example.com"));
        let Some(Change::On(new)) = mac.change().unwrap() else {
            panic!("nothing to do");
        };
        assert_eq!(new.users, ["alice@example.com"]);
        assert_eq!(new.tags, ["tag:server"]);
        assert_eq!(button(&mac, APPLY), Some(("Apply Settings…".into(), true)));
        assert_eq!(mac.warning(&Change::On(new)), None);
        mac.set_users("alice".into());
        assert_eq!(button(&mac, APPLY), Some(("Apply Settings…".into(), false)));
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
    fn an_update_is_not_a_change_of_settings() {
        let current = this_mac(true, false, choices());
        assert_eq!(button(&current, UPDATE), None);
        // But the next version of the app brings one.
        assert_eq!(current.update_with_app(), Some(Change::Update(choices())));
        assert_eq!(this_mac(false, false, choices()).update_with_app(), None);
        let mut mac = this_mac(true, true, choices());
        let buttons = |mac: &ThisMac| {
            let is_enabled = |which| button(mac, which).unwrap().1;
            (is_enabled(UPDATE), is_enabled(APPLY))
        };
        assert_eq!(buttons(&mac), (true, false));
        assert_eq!(mac.update(), Some(Change::Update(choices())));
        assert_eq!(mac.update_with_app(), mac.update());
        // The update would throw the new settings away. Applying them updates too.
        mac.switch(SSH, false, None);
        assert_eq!(buttons(&mac), (false, true));
        mac.revert();
        assert_eq!(buttons(&mac), (true, false));
        // An update makes up for this too.
        mac.now.encrypted = false;
        assert_eq!(buttons(&mac), (true, false));
        mac.now.outdated = false;
        assert!(button(&mac, APPLY).unwrap().1);
        assert!(!button(&mac, REVERT).unwrap().1);
        mac.now.outdated = true;
        mac.now.encrypted = true;
        mac.set_busy(Some(UPDATE));
        assert_eq!(buttons(&mac), (false, false));
        assert_eq!(button(&mac, UPDATE).unwrap().0, "Updating…");
        assert_eq!(button(&mac, APPLY).unwrap().0, "Apply Settings…");
    }

    #[test]
    fn without_settings_to_keep_there_is_no_update() {
        let nobody = Choices {
            users: Vec::new(),
            ..choices()
        };
        let mut mac = this_mac(true, true, nobody);
        assert_eq!(button(&mac, UPDATE), None);
        mac.set_users("alice@example.com".into());
        assert!(button(&mac, APPLY).unwrap().1);
    }

    #[test]
    fn only_a_service_that_knows_codes_gets_one() {
        let status = Status {
            code: "ABCD".into(),
            phase: Phase::Ready([100, 64, 0, 1].into()),
            visitor: None,
            problems: Vec::new(),
        };
        let offers = |mac: &ThisMac| {
            let rows = mac.groups(Some(&status)).into_iter().flat_map(|it| it.rows);
            let mut buttons = rows.filter_map(|row| match row.control {
                Control::Button(button) if button.id == NEW_CODE => Some(button.enabled),
                _ => None,
            });
            buttons.next()
        };
        let mut mac = this_mac(true, false, choices());
        assert_eq!(offers(&mac), Some(true));
        mac.set_busy(Some(APPLY));
        assert_eq!(offers(&mac), Some(false));
        assert_eq!(offers(&this_mac(true, true, choices())), None);
    }

    #[test]
    fn restarts_are_blocked_only_with_filevault() {
        let mut mac = this_mac(true, false, choices());
        let offers = |mac: &ThisMac| {
            let groups = mac.groups(None);
            let mut rows = groups.iter().flat_map(|group| &group.rows);
            rows.any(|row| {
                matches!(
                    row.control,
                    Control::Switch {
                        id: BLOCK_RESTARTS,
                        ..
                    }
                )
            })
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
    fn asking_the_router_can_be_turned_off() {
        let off = Choices {
            port_mapping: false,
            ..choices()
        };
        let mut mac = this_mac(true, false, choices());
        // Nobody needs it to get in, and not only Macs with FileVault have it.
        mac.now.encrypted = false;
        mac.now.blocked = false;
        let shown = |mac: &ThisMac| {
            let rows = mac.groups(None).into_iter().flat_map(|group| group.rows);
            let mut switches = rows.filter_map(|row| match row.control {
                Control::Switch { id, on, .. } if id == PORT_MAPPING => Some(on),
                _ => None,
            });
            switches.next()
        };
        assert_eq!(shown(&mac), Some(true));
        mac.switch(PORT_MAPPING, false, None);
        assert_eq!(shown(&mac), Some(false));
        let change = mac.change().unwrap().unwrap();
        assert_eq!(change, Change::On(off.clone()));
        assert_eq!(mac.warning(&change), None);
        mac.revert();
        assert_eq!(shown(&mac), Some(true));
        assert_eq!(mac.change().unwrap(), None);

        let mac = this_mac(true, true, off.clone());
        assert_eq!(mac.update(), Some(Change::Update(off)));
    }

    #[test]
    fn only_web_pages_are_opened_for_signing_in() {
        let status = |link: &str| {
            Some(Status {
                code: "ABCD".into(),
                phase: Phase::SignIn(link.into()),
                visitor: None,
                problems: Vec::new(),
            })
        };
        assert!(sign_in_link(status("https://login.tailscale.com/a/1")).is_some());
        assert!(sign_in_link(status("file:///Applications/Calculator.app")).is_none());
        assert!(sign_in_link(None).is_none());
    }

    #[test]
    fn problems_are_shown_in_every_phase_with_the_page_that_helps() {
        let problem = |title: &str, link: Option<&str>| host::Problem {
            title: title.into(),
            text: "What to do.".into(),
            link: link.map(str::to_owned),
        };
        let page = "https://example.com/help";
        let mac = this_mac(true, false, choices());
        for phase in [Phase::Joining, Phase::Ready([100, 64, 0, 1].into())] {
            let status = Status {
                code: "ABCD".into(),
                phase,
                visitor: None,
                problems: vec![
                    problem("No address", None),
                    problem("Too old", Some(page)),
                    problem("Odd", Some("file:///Applications/Calculator.app")),
                ],
            };
            let rows: Vec<_> = mac.groups(Some(&status)).remove(0).rows;
            let wrong = rows.iter().filter(|row| row.mark == Some(Mark::Wrong));
            let titles: Vec<_> = wrong.map(|row| row.title.as_str()).collect();
            assert_eq!(titles, ["No address", "Too old", "Odd"]);
            let buttons = rows.iter().filter_map(|row| match &row.control {
                Control::Button(button) if button.title == "Open Page…" => Some(button.id),
                _ => None,
            });
            let links: Vec<_> = buttons
                .map(|id| help_link(Some(status.clone()), id))
                .collect();
            assert_eq!(links, [Some(page.to_owned()), None]);
            assert_eq!(help_link(Some(status), SIGN_IN), None);
        }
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
                    <key>CFBundleIdentifier</key><string>test</string>\
                    <key>CFBundleShortVersionString</key><string>1.2.10</string></dict></plist>";
        fs::write(app.join("Contents/Info.plist"), info).unwrap();
        let script = |name: &str, text: &str| {
            let file = package.join(name);
            fs::write(&file, format!("#!/bin/sh\n{text}\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let log_word = quoted(log.to_str().unwrap());
        script("install.sh", &format!("cat \"$1\" > {log_word}"));
        script("stop.sh", &format!("echo stopped > {log_word}"));
        // Nested code, where the app's own signature only records which code it has to be.
        let helper = app.join("Contents/Library/LoginItems/Helper.app");
        let helper_program = helper.join("Contents/MacOS/helper");
        fs::create_dir_all(helper_program.parent().unwrap()).unwrap();
        output(
            "/usr/bin/lipo",
            &[
                "/usr/bin/true",
                "-thin",
                "arm64e",
                "-output",
                helper_program.to_str().unwrap(),
            ],
        )
        .await
        .unwrap();
        let info = "<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>helper</string>\
                    <key>CFBundleIdentifier</key><string>test.helper</string></dict></plist>";
        fs::write(helper.join("Contents/Info.plist"), info).unwrap();
        let path = app.to_str().unwrap();
        for signed in [helper.to_str().unwrap(), path] {
            output("/usr/bin/codesign", &["--force", "--sign", "-", signed])
                .await
                .unwrap();
        }
        let requirement = requirement(path).await.unwrap();
        let run_from = async |change: Change, oldest: &str| {
            let (rule, private) = (requirement.as_str(), private.to_str().unwrap());
            let rule = (rule, oldest.parse().unwrap());
            let command = change.command(&app, rule, private).unwrap();
            output("/bin/sh", &["-c", &command]).await
        };
        let run = async |change| run_from(change, "1.2.9").await;

        let mut nasty = choices();
        nasty.name = "it's $(touch x) \\ \"mini\" `id`".into();
        run(Change::On(nasty.clone())).await.unwrap();
        let text = fs::read_to_string(&log).unwrap();
        let copy = folder.join("choices.yaml");
        fs::write(&copy, text).unwrap();
        assert_eq!(Choices::load(&copy).unwrap(), nasty);
        run(Change::Off).await.unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "stopped\n");

        // Somebody puts an older version there, which is signed like the new one.
        fs::remove_file(&log).unwrap();
        for newer in ["1.2.11", "2.0.0"] {
            assert!(run_from(Change::Off, newer).await.is_err());
            assert!(!log.exists());
        }
        run_from(Change::Off, "1.2.10").await.unwrap();

        // Somebody changes the nested code itself, but not its signature.
        fs::remove_file(&log).unwrap();
        let flip = || {
            let mut program = fs::read(&helper_program).unwrap();
            program[0x3000] ^= 1;
            fs::write(&helper_program, program).unwrap();
        };
        flip();
        assert!(run(Change::Off).await.is_err());
        assert!(!log.exists());
        flip();
        run(Change::Off).await.unwrap();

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
