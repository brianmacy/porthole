//! The devices whose user has logged in to this Mac once.

use std::{
    collections::BTreeMap,
    net::IpAddr,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

use anyhow::{Context, Result, ensure};
use mux::Identity;
use serde::{Deserialize, Serialize};
use tracing::info;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Written by rdd. Remove a device's lines to forget it.
    file: PathBuf,
    /// Whether a device that has never been here may see the login page or the lock screen.
    allow_new: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    /// Where it was on the tailnet when its user logged in.
    address: IpAddr,
}

pub struct Devices {
    config: Config,
    paired: Mutex<BTreeMap<Identity, Device>>,
}

impl Devices {
    pub fn load(config: Config) -> Result<Self> {
        let known = config.file.try_exists();
        let paired = if known.with_context(|| config.file.display().to_string())? {
            mux::load(&config.file)?
        } else {
            BTreeMap::new()
        };
        info!(devices = paired.len(), config.allow_new, "paired");
        Ok(Self {
            config,
            paired: Mutex::new(paired),
        })
    }

    pub fn check(&self, device: Identity) -> Result<()> {
        let paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
        ensure!(
            self.config.allow_new || paired.contains_key(&device),
            "this device is not paired with the host, which accepts no new ones"
        );
        Ok(())
    }

    /// Call only after the user of `device` has logged in to macOS.
    pub fn pair(&self, device: Identity, address: IpAddr) -> Result<()> {
        let mut paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
        if paired.contains_key(&device) {
            return Ok(());
        }
        let mut with_new = paired.clone();
        with_new.insert(device, Device { address });
        mux::save(&self.config.file, &with_new)?;
        *paired = with_new;
        info!(%device, %address, "paired with a new device");
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use std::fs;

    use super::*;

    pub fn config(file: PathBuf, allow_new: bool) -> Config {
        Config { file, allow_new }
    }

    #[test]
    fn devices_are_remembered_and_a_broken_file_is_an_error() {
        let file = std::env::temp_dir().join(format!("rdd-{}-devices.yaml", std::process::id()));
        let load = |allow_new| Devices::load(config(file.clone(), allow_new));
        let device = Identity::try_from("7".repeat(64)).unwrap();
        let address = [100, 64, 0, 1].into();
        let devices = load(true).unwrap();
        devices.check(device).unwrap();
        assert!(load(false).unwrap().check(device).is_err());
        devices.pair(device, address).unwrap();
        devices.pair(device, address).unwrap();
        let devices = load(false).unwrap();
        devices.check(device).unwrap();
        let other = Identity::try_from("8".repeat(64)).unwrap();
        assert!(devices.check(other).is_err());
        fs::write(&file, "nonsense").unwrap();
        assert!(load(true).is_err());
        fs::remove_file(&file).unwrap();
    }
}
