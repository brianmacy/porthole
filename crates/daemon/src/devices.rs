//! The devices whose user has logged in to this Mac once, each with that user's login on the tailnet: somebody else who
//! got hold of a device's key is not known with it.
//!
//! The first device needs nothing but that. Each one after it has to be let in: it shows a code of its own, which an
//! administrator enters on this Mac.

use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::ErrorKind,
    net::IpAddr,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use mux::{Code, Identity};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// So many devices may wait to be let in. After that the one that came first needs another code.
const MAX_WAITING: usize = 16;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Written by rdd. Remove a device's lines to forget it.
    file: PathBuf,
    /// The code of the device to let in. Only root can write it.
    let_in: PathBuf,
    /// For how long a code can be used.
    let_in_minutes: u32,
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

/// A device that has been turned away, and can be let in with this code.
struct Waiting {
    device: Identity,
    user: String,
    code: Code,
    since: Instant,
}

pub struct Devices {
    config: Config,
    paired: Mutex<BTreeMap<Identity, Device>>,
    /// The first came first.
    waiting: Mutex<VecDeque<Waiting>>,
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
        info!(devices = paired.len(), "paired");
        Ok(Self {
            config,
            paired: Mutex::new(paired),
            waiting: Mutex::default(),
            taken: Mutex::default(),
        })
    }

    /// Whether `user` has logged in from `device` before.
    fn knows(&self, device: Identity, user: &str) -> bool {
        let paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
        paired.get(&device).is_some_and(|it| it.is_of(user))
    }

    /// Whether `device` may see the login page or the lock screen. If not, the error says with which code it can be let in.
    pub fn check(&self, device: Identity, user: &str) -> Result<()> {
        let is_first = {
            let paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
            paired.is_empty()
        };
        if is_first || self.knows(device, user) {
            return Ok(());
        }
        let minutes = self.config.let_in_minutes;
        let entered = self.entered()?;
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|it| it.since.elapsed() < Duration::from_secs(u64::from(minutes) * 60));
        let code = match waiting
            .iter()
            .find(|it| it.device == device && it.user == user)
        {
            // Until it is paired, because logging in may take more than one connection.
            Some(it) if entered.as_ref() == Some(&it.code) => return Ok(()),
            Some(it) => it.code.clone(),
            None => {
                let code = Code::random()?;
                if waiting.len() == MAX_WAITING {
                    waiting.pop_front();
                }
                waiting.push_back(Waiting {
                    device,
                    user: user.to_owned(),
                    code: code.clone(),
                    since: Instant::now(),
                });
                code
            }
        };
        bail!(
            "This device is new to that Mac. To let it in, open Porthole there, click Enter Code… under Settings → This \
             Mac, and enter {code}. The code works once, for {minutes} minutes."
        )
    }

    /// The code that an administrator of this Mac entered last.
    fn entered(&self) -> Result<Option<Code>> {
        let file = &self.config.let_in;
        let text = match fs::read_to_string(file) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result.with_context(|| file.display().to_string())?,
        };
        let code = Code::parse(&text);
        if code.is_none() {
            warn!("there is no code in {}", file.display());
        }
        Ok(code)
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
        // Its code must not work again, not even after somebody has made this Mac forget the device.
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|it| it.device != device);
        info!(%device, %address, "paired with a new device");
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use std::path::Path;

    use super::*;

    const ALICE: &str = "alice@example.com";
    const BOB: &str = "bob@example.com";

    pub fn config(folder: &Path) -> Config {
        Config {
            file: folder.join("devices.yaml"),
            let_in: folder.join("let-in"),
            let_in_minutes: 15,
            new_take_overs: 2,
            new_take_over_minutes: 10,
        }
    }

    /// A folder that is gone after the test.
    struct Folder(PathBuf);

    impl Folder {
        fn new(test: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("rdd-{}-{test}", std::process::id()));
            fs::create_dir(&folder).unwrap();
            Self(folder)
        }

        fn load(&self) -> Result<Devices> {
            Devices::load(config(&self.0))
        }

        fn enter(&self, code: &str) {
            fs::write(self.0.join("let-in"), code).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    const ADDRESS: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 1));

    fn device(digit: &str) -> Identity {
        Identity::try_from(digit.repeat(64)).unwrap()
    }

    /// The code in the words for a device that is turned away.
    fn code(devices: &Devices, device: Identity, user: &str) -> String {
        let words = devices.check(device, user).unwrap_err().to_string();
        let code = words.split("enter ").nth(1).unwrap();
        code.split('.').next().unwrap().to_owned()
    }

    #[test]
    fn devices_are_remembered_and_a_broken_file_is_an_error() {
        let folder = Folder::new("devices");
        let devices = folder.load().unwrap();
        let (first, other) = (device("7"), device("8"));
        // Anyone may be the first.
        devices.check(first, ALICE).unwrap();
        devices.check(other, ALICE).unwrap();
        devices.pair(first, ALICE, ADDRESS).unwrap();
        devices.pair(first, ALICE, ADDRESS).unwrap();
        for devices in [devices, folder.load().unwrap()] {
            devices.check(first, ALICE).unwrap();
            assert!(devices.check(other, ALICE).is_err());
            // A new device cannot keep somebody out, but one that is known can always come back.
            for _ in 0..2 {
                devices.may_take_over(other, ALICE).unwrap();
            }
            assert!(devices.may_take_over(other, ALICE).is_err());
            devices.may_take_over(first, ALICE).unwrap();
        }
        fs::write(folder.0.join("devices.yaml"), "nonsense").unwrap();
        assert!(folder.load().is_err());
    }

    #[test]
    fn a_code_lets_in_one_device_once() {
        let folder = Folder::new("codes");
        let devices = folder.load().unwrap();
        devices.pair(device("1"), ALICE, ADDRESS).unwrap();
        let (new, other) = (device("2"), device("3"));
        let its_code = code(&devices, new, ALICE);
        // The viewer tries again by itself.
        assert_eq!(code(&devices, new, ALICE), its_code);
        let others = code(&devices, other, ALICE);
        assert_ne!(others, its_code);
        folder.enter("nonsense");
        assert_eq!(code(&devices, new, ALICE), its_code);
        folder.enter(&its_code.to_lowercase());
        devices.check(new, ALICE).unwrap();
        // It may connect again before it is paired.
        devices.check(new, ALICE).unwrap();
        assert!(devices.check(new, BOB).is_err());
        assert_eq!(code(&devices, other, ALICE), others);
        devices.pair(new, ALICE, ADDRESS).unwrap();
        devices.check(new, ALICE).unwrap();

        // Somebody makes the Mac forget it. The code is still in its file.
        devices.paired.lock().unwrap().remove(&new);
        assert_ne!(code(&devices, new, ALICE), its_code);
        // After a restart every code is another one.
        assert_ne!(code(&folder.load().unwrap(), other, ALICE), others);
    }

    #[test]
    fn a_code_ends_by_itself() {
        let folder = Folder::new("late");
        let config = Config {
            let_in_minutes: 0,
            ..config(&folder.0)
        };
        let devices = Devices::load(config).unwrap();
        devices.pair(device("1"), ALICE, ADDRESS).unwrap();
        let late = code(&devices, device("2"), ALICE);
        folder.enter(&late);
        assert_ne!(code(&devices, device("2"), ALICE), late);
    }

    #[test]
    fn only_so_many_devices_wait() {
        let folder = Folder::new("many");
        let devices = folder.load().unwrap();
        devices.pair(device("1"), ALICE, ADDRESS).unwrap();
        let user = |number| format!("user{number}@example.com");
        let first = code(&devices, device("2"), &user(0));
        for number in 1..=MAX_WAITING {
            code(&devices, device("2"), &user(number));
        }
        assert_eq!(devices.waiting.lock().unwrap().len(), MAX_WAITING);
        assert_ne!(code(&devices, device("2"), &user(0)), first);
    }

    #[test]
    fn a_device_is_known_only_with_the_user_who_logged_in_from_it() {
        let folder = Folder::new("users-of-devices");
        let device = device("7");
        // As versions up to 0.1.5 wrote it: whoever logs in next is its user.
        let old = format!("{device}:\n  address: 100.64.0.1\n");
        fs::write(folder.0.join("devices.yaml"), old).unwrap();
        let devices = folder.load().unwrap();
        devices.check(device, BOB).unwrap();
        devices.pair(device, ALICE, ADDRESS).unwrap();
        for devices in [devices, folder.load().unwrap()] {
            devices.check(device, ALICE).unwrap();
            assert!(devices.check(device, BOB).is_err());
        }
    }
}
