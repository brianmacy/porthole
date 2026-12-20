//! The devices whose user has logged in to this Mac once.

use std::{
    collections::{BTreeMap, VecDeque},
    net::IpAddr,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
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
    /// How often devices that nobody has logged in from may end the session of another one in `new_take_over_minutes`.
    new_take_overs: usize,
    new_take_over_minutes: u32,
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
    /// When new devices ended the sessions of others.
    taken: Mutex<VecDeque<Instant>>,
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
            taken: Mutex::default(),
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

    /// Whether `device` may end the session of another one. One whose user has logged in before always may.
    pub fn may_take_over(&self, device: Identity) -> Result<()> {
        let paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
        if paired.contains_key(&device) {
            return Ok(());
        }
        let period = Duration::from_secs(u64::from(self.config.new_take_over_minutes) * 60);
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        taken.retain(|at| at.elapsed() < period);
        ensure!(
            taken.len() < self.config.new_take_overs,
            "somebody else uses that Mac, and new devices have interrupted them too often; try again in some minutes"
        );
        taken.push_back(Instant::now());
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
        Config {
            file,
            allow_new,
            new_take_overs: 2,
            new_take_over_minutes: 10,
        }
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
        // A new device cannot keep somebody out, but one that is known can always come back.
        for _ in 0..2 {
            devices.may_take_over(other).unwrap();
        }
        assert!(devices.may_take_over(other).is_err());
        devices.may_take_over(device).unwrap();
        fs::write(&file, "nonsense").unwrap();
        assert!(load(true).is_err());
        fs::remove_file(&file).unwrap();
    }
}
