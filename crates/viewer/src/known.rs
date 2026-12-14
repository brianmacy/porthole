//! The hosts the user has connected to, and their keys.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use mux::Identity;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    /// Only for people who read the file.
    name: String,
    key: Identity,
}

/// By Tailscale's id of the device, so that another device cannot take over a name.
pub struct Known {
    file: PathBuf,
    hosts: BTreeMap<String, Entry>,
}

impl Known {
    pub fn load(file: PathBuf) -> Result<Self> {
        let hosts = if file.try_exists()? {
            mux::load(&file)?
        } else {
            BTreeMap::new()
        };
        Ok(Self { file, hosts })
    }

    pub fn key(&self, id: &str) -> Option<Identity> {
        self.hosts.get(id).map(|entry| entry.key)
    }

    pub fn add(&mut self, id: String, name: String, key: Identity) -> Result<()> {
        self.change(|hosts| hosts.insert(id, Entry { name, key }))
    }

    pub fn forget(&mut self, id: &str) -> Result<()> {
        self.change(|hosts| hosts.remove(id))
    }

    fn change(
        &mut self,
        change: impl FnOnce(&mut BTreeMap<String, Entry>) -> Option<Entry>,
    ) -> Result<()> {
        let mut hosts = self.hosts.clone();
        change(&mut hosts);
        mux::save(&self.file, &hosts)?;
        self.hosts = hosts;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn hosts_are_remembered_until_forgotten() {
        let file = std::env::temp_dir().join(format!("viewer-{}-hosts.yaml", std::process::id()));
        let load = || Known::load(file.clone()).unwrap();
        let key = Identity::try_from("7".repeat(64)).unwrap();
        let mut known = load();
        assert_eq!(known.key("n1"), None);
        // A name that YAML could take for something else.
        known.add("n1".into(), "no: - x".into(), key).unwrap();
        assert_eq!(load().key("n1"), Some(key));
        assert_eq!(load().key("n2"), None);
        known.forget("n1").unwrap();
        assert_eq!(load().key("n1"), None);
        fs::remove_file(file).unwrap();
    }
}
