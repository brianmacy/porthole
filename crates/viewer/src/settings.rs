//! What the user has chosen in the app.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    /// Whether macOS's own shortcuts go to the hosts. `None` until the user has been asked.
    shortcuts: Option<bool>,
    /// Whether what was copied on one Mac can be pasted on the other. `None` until the user has chosen, and then it can.
    clipboard: Option<bool>,
    /// Whether the app looks for updates by itself. `None` until the user has chosen, and then it does.
    check_updates: Option<bool>,
    /// Whether it installs them by itself. `None` until the user has chosen, and then it does not.
    install_updates: Option<bool>,
    /// The user's own names for hosts, by Tailscale's id. Nobody else sees them.
    #[serde(default)]
    names: BTreeMap<String, String>,
    /// The macOS user for restarting a host, by the same id.
    #[serde(default)]
    users: BTreeMap<String, String>,
    /// Whether Porthole has turned on Open at login once, at its first start. After that only the user does.
    #[serde(default)]
    login_offered: bool,
}

pub struct Settings {
    file: PathBuf,
    contents: Contents,
}

impl Settings {
    pub fn load(file: PathBuf) -> Result<Self> {
        let contents = if file.try_exists()? {
            mux::load(&file)?
        } else {
            Contents::default()
        };
        Ok(Self { file, contents })
    }

    pub fn shortcuts(&self) -> Option<bool> {
        self.contents.shortcuts
    }

    pub fn set_shortcuts(&mut self, on: bool) -> Result<()> {
        self.change(|contents| contents.shortcuts = Some(on))
    }

    pub fn clipboard(&self) -> bool {
        self.contents.clipboard.unwrap_or(true)
    }

    pub fn set_clipboard(&mut self, on: bool) -> Result<()> {
        self.change(|contents| contents.clipboard = Some(on))
    }

    /// What the user has chosen, if anything. Management software may decide otherwise.
    pub fn check_updates(&self) -> Option<bool> {
        self.contents.check_updates
    }

    pub fn set_check_updates(&mut self, on: bool) -> Result<()> {
        self.change(|contents| contents.check_updates = Some(on))
    }

    pub fn install_updates(&self) -> Option<bool> {
        self.contents.install_updates
    }

    pub fn set_install_updates(&mut self, on: bool) -> Result<()> {
        self.change(|contents| contents.install_updates = Some(on))
    }

    pub fn name(&self, id: &str) -> Option<&str> {
        self.contents.names.get(id).map(String::as_str)
    }

    /// An empty name brings the host's own one back.
    pub fn set_name(&mut self, id: String, name: &str) -> Result<()> {
        // Always a single line.
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.change(|contents| {
            if name.is_empty() {
                contents.names.remove(&id);
            } else {
                contents.names.insert(id, name);
            }
        })
    }

    pub fn user(&self, id: &str) -> Option<&str> {
        self.contents.users.get(id).map(String::as_str)
    }

    pub fn set_user(&mut self, id: String, user: String) -> Result<()> {
        self.change(|contents| {
            contents.users.insert(id, user);
        })
    }

    pub fn login_offered(&self) -> bool {
        self.contents.login_offered
    }

    pub fn set_login_offered(&mut self) -> Result<()> {
        self.change(|contents| contents.login_offered = true)
    }

    fn change(&mut self, change: impl FnOnce(&mut Contents)) -> Result<()> {
        let mut contents = self.contents.clone();
        change(&mut contents);
        mux::save(&self.file, &contents)?;
        self.contents = contents;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn asks_once_and_remembers_the_answer() {
        let file =
            std::env::temp_dir().join(format!("viewer-{}-settings.yaml", std::process::id()));
        let load = || Settings::load(file.clone()).unwrap();
        assert_eq!(load().shortcuts(), None);
        assert!(load().clipboard());
        load().set_clipboard(false).unwrap();
        assert!(!load().clipboard());
        for on in [false, true] {
            load().set_shortcuts(on).unwrap();
            assert_eq!(load().shortcuts(), Some(on));
        }
        assert!(!load().login_offered());
        load().set_login_offered().unwrap();
        assert!(load().login_offered());
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn names_stay_until_they_are_empty() {
        let file = std::env::temp_dir().join(format!("viewer-{}-names.yaml", std::process::id()));
        // As written by the version before names.
        fs::write(&file, "shortcuts: true\n").unwrap();
        let load = || Settings::load(file.clone()).unwrap();
        load().set_name("n1".into(), " Basement\n mini ").unwrap();
        assert_eq!(load().name("n1"), Some("Basement mini"));
        assert_eq!(load().name("n2"), None);
        assert_eq!(load().shortcuts(), Some(true));
        assert!(load().clipboard());
        load().set_user("n1".into(), "alice".into()).unwrap();
        assert_eq!(load().user("n1"), Some("alice"));
        assert_eq!(load().user("n2"), None);
        load().set_name("n1".into(), "  ").unwrap();
        assert_eq!(load().name("n1"), None);
        fs::remove_file(file).unwrap();
    }
}
