//! The devices whose user has logged in to this Mac once, each with that user's login on the tailnet: somebody else who
//! got hold of a device's key is not known with it.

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
    /// Its user's login name on the tailnet. Versions up to 0.1.5 did not keep it; the next login adds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

impl Device {
    fn is_of(&self, user: &str) -> bool {
        self.user.as_deref().is_none_or(|it| it == user)
    }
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

    /// Whether `user` has logged in from `device` before.
    fn knows(&self, device: Identity, user: &str) -> bool {
        let paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
        paired.get(&device).is_some_and(|it| it.is_of(user))
    }

    pub fn check(&self, device: Identity, user: &str) -> Result<()> {
        ensure!(
            self.config.allow_new || self.knows(device, user),
            "this device is not paired with the host, which accepts no new ones"
        );
        Ok(())
    }

    /// Whether `device` may end the session of another one. One whose user has logged in before always may.
    pub fn may_take_over(&self, device: Identity, user: &str) -> Result<()> {
        if self.knows(device, user) {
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

    /// Call only after `user`, as the tailnet calls them, has logged in to macOS from `device`.
    pub fn pair(&self, device: Identity, user: &str, address: IpAddr) -> Result<()> {
        let mut paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
        let known = paired.get(&device).and_then(|it| it.user.as_deref());
        if known == Some(user) {
            return Ok(());
        }
        let mut with_new = paired.clone();
        let user = Some(user.to_owned());
        with_new.insert(device, Device { address, user });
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

    const ALICE: &str = "alice@example.com";
    const BOB: &str = "bob@example.com";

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
        devices.check(device, ALICE).unwrap();
        assert!(load(false).unwrap().check(device, ALICE).is_err());
        devices.pair(device, ALICE, address).unwrap();
        devices.pair(device, ALICE, address).unwrap();
        let devices = load(false).unwrap();
        devices.check(device, ALICE).unwrap();
        let other = Identity::try_from("8".repeat(64)).unwrap();
        assert!(devices.check(other, ALICE).is_err());
        // A new device cannot keep somebody out, but one that is known can always come back.
        for _ in 0..2 {
            devices.may_take_over(other, ALICE).unwrap();
        }
        assert!(devices.may_take_over(other, ALICE).is_err());
        devices.may_take_over(device, ALICE).unwrap();
        fs::write(&file, "nonsense").unwrap();
        assert!(load(true).is_err());
        fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_device_is_known_only_with_the_user_who_logged_in_from_it() {
        let file = std::env::temp_dir().join(format!("rdd-{}-users.yaml", std::process::id()));
        let load = || Devices::load(config(file.clone(), false)).unwrap();
        let device = Identity::try_from("7".repeat(64)).unwrap();
        // As versions up to 0.1.5 wrote it: whoever logs in next is its user.
        fs::write(&file, format!("{device}:\n  address: 100.64.0.1\n")).unwrap();
        let devices = load();
        devices.check(device, BOB).unwrap();
        devices.pair(device, ALICE, [100, 64, 0, 1].into()).unwrap();
        for devices in [devices, load()] {
            devices.check(device, ALICE).unwrap();
            assert!(devices.check(device, BOB).is_err());
        }
        fs::remove_file(&file).unwrap();
    }
}
