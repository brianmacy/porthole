//! What the app and the service of one Mac tell each other, through two files. See ADR 0011.

use std::{
    fs::{self, Permissions},
    net::Ipv4Addr,
    os::unix::fs::PermissionsExt,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

/// Who may connect to this Mac, and how. Only an administrator can change it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choices {
    /// What this Mac calls itself on the tailnet.
    pub name: String,
    /// Tailscale login names. Everyone else is ignored.
    pub users: Vec<String>,
    /// Whether they reach macOS's own sshd too, which still asks for a key or a password.
    pub ssh: bool,
    /// Whether macOS offers no restarts that would leave it waiting for the disk password. Ignored without FileVault.
    pub block_restarts: bool,
    /// Whether to ask the router for a port, so that others reach this Mac without Tailscale's relay. See ADR 0017.
    #[serde(default = "yes")]
    pub port_mapping: bool,
    /// For the rules of the tailnet, such as `tag:server`. The user who signs in must own them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// For files from before a choice that is on unless somebody turns it off.
fn yes() -> bool {
    true
}

impl Choices {
    /// Fails for a file that would let nobody in, or has a typing error that looks like a name.
    pub fn load(file: &Path) -> Result<Self> {
        let choices: Self = mux::load(file)?;
        choices
            .check()
            .with_context(|| file.display().to_string())?;
        Ok(choices)
    }

    /// Whether the service can work with them.
    pub fn check(&self) -> Result<()> {
        ensure!(!self.name.trim().is_empty(), "this Mac needs a name");
        ensure!(!self.users.is_empty(), "nobody may connect");
        for user in &self.users {
            let mut parts = user.split('@');
            let both = [parts.next(), parts.next()].map(|part| part.is_some_and(|p| !p.is_empty()));
            let plain = !user.contains(|c: char| c.is_whitespace() || c.is_control() || c == ',');
            ensure!(
                both == [true, true] && parts.next().is_none() && plain,
                "“{user}” is not a Tailscale login name, such as alice@example.com"
            );
        }
        Ok(())
    }
}

/// How the service is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    /// What another Mac shows when it connects for the first time.
    pub code: String,
    /// What the service is doing at the moment.
    pub phase: Phase,
    /// Who is connected now, such as "alice@example.com on alices-macbook".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visitor: Option<String>,
    /// What is wrong with this Mac's place on the tailnet, the worst first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<Problem>,
}

/// Something that the user should know, and maybe do something about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Problem {
    /// A few words.
    pub title: String,
    /// All of it.
    pub text: String,
    /// A web page that helps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// Whether `link` may be opened: only a web page, and only over an encrypted connection.
pub fn is_web_page(link: &str) -> bool {
    link.strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty())
}

/// Where the service is on the way to the tailnet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Asking Tailscale.
    Joining,
    /// Somebody has to open this link. It puts this Mac into the tailnet of whoever does, so keep it private.
    SignIn(String),
    /// Others can connect to this address.
    Ready(Ipv4Addr),
}

impl Status {
    /// Only for the service and the group of the folder, which are the administrators of this Mac.
    pub fn save(&self, file: &Path) -> Result<()> {
        mux::save(file, self)?;
        // As it was created, but this matters too much to depend on it.
        fs::set_permissions(file, Permissions::from_mode(0o640))
            .with_context(|| file.display().to_string())
    }

    /// Reads what the service has written.
    pub fn load(file: &Path) -> Result<Self> {
        mux::load(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(users: &[&str]) -> Choices {
        Choices {
            name: "mini".into(),
            users: users.iter().map(|&user| user.into()).collect(),
            ssh: true,
            block_restarts: false,
            port_mapping: true,
            tags: Vec::new(),
        }
    }

    #[test]
    fn only_login_names_are_users() {
        for good in ["alice@example.com", "bob@github", "eve@passkey"] {
            choices(&[good]).check().unwrap();
        }
        for bad in [
            "",
            "alice",
            "@example.com",
            "alice@",
            "a@b@c",
            "a b@c",
            "a@b,c@d",
            "a@b\n",
        ] {
            assert!(
                choices(&["alice@example.com", bad]).check().is_err(),
                "{bad:?}"
            );
        }
        assert!(choices(&[]).check().is_err());
    }

    #[test]
    fn both_files_survive_the_trip() {
        let path = |name| std::env::temp_dir().join(format!("host-{}-{name}", std::process::id()));
        let (file, status_file) = (path("choices.yaml"), path("status.yaml"));
        // Could be taken for something else in YAML.
        let mut choices = choices(&["yes@example.com", "007@github"]);
        choices.name = "no".into();
        mux::save(&file, &choices).unwrap();
        assert_eq!(Choices::load(&file).unwrap(), choices);
        for phase in [
            Phase::Joining,
            Phase::SignIn("https://login.tailscale.com/a/1".into()),
            Phase::Ready([100, 64, 0, 1].into()),
        ] {
            for visitor in [None, Some("alice@example.com on alices-macbook".into())] {
                let status = Status {
                    code: "ABCD-EFGH".into(),
                    phase: phase.clone(),
                    visitor,
                    problems: vec![Problem {
                        title: "yes: no".into(),
                        text: "The server says: \"# no\"".into(),
                        link: Some("https://example.com/a?b#c".into()),
                    }],
                };
                status.save(&status_file).unwrap();
                assert_eq!(Status::load(&status_file).unwrap(), status);
                let mode = fs::metadata(&status_file).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o640);
            }
        }
        for file in [file, status_file] {
            fs::remove_file(file).unwrap();
        }
    }

    /// The version that brings the port mapping turns it on, but never again after somebody has turned it off.
    #[test]
    fn port_mapping_is_on_unless_somebody_turned_it_off() {
        let file = std::env::temp_dir().join(format!("host-{}-ports.yaml", std::process::id()));
        let old = "name: mini\nusers: [alice@example.com]\nssh: true\nblock_restarts: false\n";
        fs::write(&file, old).unwrap();
        let mut choices = Choices::load(&file).unwrap();
        assert!(choices.port_mapping);
        choices.port_mapping = false;
        mux::save(&file, &choices).unwrap();
        assert!(!Choices::load(&file).unwrap().port_mapping);
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_status_from_before_visitors_and_problems_loads() {
        let file = std::env::temp_dir().join(format!("host-{}-old.yaml", std::process::id()));
        fs::write(&file, "code: ABCD-EFGH\nphase: joining\n").unwrap();
        let status = Status::load(&file).unwrap();
        fs::remove_file(file).unwrap();
        assert_eq!((status.visitor, status.problems), (None, Vec::new()));
    }
}
