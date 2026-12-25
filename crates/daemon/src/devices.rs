//! The devices whose user has logged in to this Mac once, each with that user's login on the tailnet: somebody else who
//! got hold of a device's key is not known with it.
//!
//! Each device has to be let in first: an administrator of this Mac makes a code, and somebody enters it on the device.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt, fs,
    net::IpAddr,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, ensure};
use mux::{Code, Identity};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Written by rdd. Remove a device's lines to forget it.
    file: PathBuf,
    /// The code for the next new device, while there is one. Written by `rdd new-code`.
    new_code: PathBuf,
    /// For how long a code can be used.
    new_code_minutes: u32,
    /// How often devices that nobody has logged in from may end the session of another one in `new_take_over_minutes`.
    new_take_overs: usize,
    new_take_over_minutes: u32,
}

impl Config {
    /// The same, but with its files in `folder`.
    #[cfg(feature = "serve-here")]
    pub fn within(self, folder: &std::path::Path) -> Self {
        Self {
            file: folder.join("devices.yaml"),
            new_code: folder.join("new-code.yaml"),
            ..self
        }
    }

    fn seconds(&self) -> u64 {
        u64::from(self.new_code_minutes) * 60
    }

    /// Makes a code for one new device, in place of the one before. Returns also for how many minutes it works.
    pub fn new_code(&self) -> Result<(Code, u32)> {
        let code = Code::random()?;
        let until = now()? + self.seconds();
        mux::save(
            &self.new_code,
            &NewCode {
                code: code.clone(),
                until,
            },
        )?;
        Ok((code, self.new_code_minutes))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    /// Where it was on the tailnet when its user logged in.
    address: IpAddr,
    /// Its user's login name on the tailnet. Versions up to 0.1.5 did not keep it. Since 2026-12-21 such a device is forgotten
    /// when the service starts, and needs a code again: it would have let in anybody on the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

impl Device {
    fn is_of(&self, user: &str) -> bool {
        self.user.as_deref() == Some(user)
    }
}

/// What `new_code` contains.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCode {
    code: Code,
    /// In seconds since 1970.
    until: u64,
}

fn now() -> Result<u64> {
    Ok(SystemTime::UNIX_EPOCH.elapsed()?.as_secs())
}

/// A device that has used a code, until its user has logged in.
struct LetIn {
    device: Identity,
    user: String,
    at: Instant,
}

/// The device has to show a code that works.
#[derive(Debug)]
pub struct NeedsCode;

impl fmt::Display for NeedsCode {
    /// For viewers up to 0.1.5. Later ones know what to do.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "That Mac wants a code from new devices, which this Porthole can’t enter. Update Porthole here, then connect again.",
        )
    }
}

impl std::error::Error for NeedsCode {}

pub struct Devices {
    config: Config,
    paired: Mutex<BTreeMap<Identity, Device>>,
    let_in: Mutex<Vec<LetIn>>,
    /// When new devices ended the sessions of others.
    taken: Mutex<VecDeque<Instant>>,
}

impl Devices {
    pub fn load(config: Config) -> Result<Self> {
        let known = config.file.try_exists();
        let mut paired: BTreeMap<Identity, Device> =
            if known.with_context(|| config.file.display().to_string())? {
                mux::load(&config.file)?
            } else {
                BTreeMap::new()
            };
        let before = paired.len();
        paired.retain(|_, it| it.user.is_some());
        if paired.len() < before {
            mux::save(&config.file, &paired)?;
            warn!(
                devices = before - paired.len(),
                "forgot devices paired by Porthole 0.1.5 or older, which need a code again"
            );
        }
        info!(devices = paired.len(), "paired");
        Ok(Self {
            config,
            paired: Mutex::new(paired),
            let_in: Mutex::default(),
            taken: Mutex::default(),
        })
    }

    /// Whether `user` has logged in from `device` before.
    fn knows(&self, device: Identity, user: &str) -> bool {
        let paired = self.paired.lock().unwrap_or_else(PoisonError::into_inner);
        paired.get(&device).is_some_and(|it| it.is_of(user))
    }

    /// Whether `device` may see the login page or the lock screen. `is_proven` says whether it has shown a certain code. That
    /// works once. The error is [`NeedsCode`] if the device has shown none, or another one.
    pub fn check(
        &self,
        device: Identity,
        user: &str,
        is_proven: impl FnOnce(&Code) -> Result<bool>,
    ) -> Result<()> {
        if self.knows(device, user) {
            return Ok(());
        }
        let period = Duration::from_secs(self.config.seconds());
        // Held until the end, so that only one device can use the code.
        let mut let_in = self.let_in.lock().unwrap_or_else(PoisonError::into_inner);
        let_in.retain(|it| it.at.elapsed() < period);
        // Logging in may take more than one connection.
        if let_in
            .iter()
            .any(|it| it.device == device && it.user == user)
        {
            return Ok(());
        }
        let file = &self.config.new_code;
        let exists = file.try_exists();
        ensure!(
            exists.with_context(|| file.display().to_string())?,
            NeedsCode
        );
        let NewCode { code, until } = mux::load(file)?;
        ensure!(now()? < until && is_proven(&code)?, NeedsCode);
        // Before anything else, because it must not work again.
        fs::remove_file(file).with_context(|| file.display().to_string())?;
        info!(%device, user, "let in with a code");
        let_in.push(LetIn {
            device,
            user: user.to_owned(),
            at: Instant::now(),
        });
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
        // If somebody makes this Mac forget the device, it needs another code.
        let mut let_in = self.let_in.lock().unwrap_or_else(PoisonError::into_inner);
        let_in.retain(|it| it.device != device);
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
            new_code: folder.join("new-code.yaml"),
            new_code_minutes: 15,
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

        fn new_code(&self) -> Code {
            config(&self.0).new_code().unwrap().0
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

    /// Whether `device` gets in with this code or without one.
    fn gets_in(devices: &Devices, device: Identity, user: &str, code: Option<&Code>) -> bool {
        match devices.check(device, user, |right| Ok(Some(right) == code)) {
            Ok(()) => true,
            Err(e) => {
                assert!(e.is::<NeedsCode>(), "{e:#}");
                false
            }
        }
    }

    #[test]
    fn devices_are_remembered_and_a_broken_file_is_an_error() {
        let folder = Folder::new("devices");
        let devices = folder.load().unwrap();
        let (first, other) = (device("7"), device("8"));
        // Not even the first one gets in by itself.
        assert!(!gets_in(&devices, first, ALICE, None));
        devices.pair(first, ALICE, ADDRESS).unwrap();
        devices.pair(first, ALICE, ADDRESS).unwrap();
        for devices in [devices, folder.load().unwrap()] {
            assert!(gets_in(&devices, first, ALICE, None));
            assert!(!gets_in(&devices, other, ALICE, None));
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
        let (new, other) = (device("2"), device("3"));
        let wrong = Code::random().unwrap();
        assert!(!gets_in(&devices, new, ALICE, Some(&wrong)));
        let before = folder.new_code();
        let code = folder.new_code();
        for code in [None, Some(&wrong), Some(&before)] {
            assert!(!gets_in(&devices, new, ALICE, code));
        }
        assert!(gets_in(&devices, new, ALICE, Some(&code)));
        // It may connect again before it is paired, but nobody else can use the code.
        assert!(gets_in(&devices, new, ALICE, None));
        assert!(!gets_in(&devices, new, BOB, Some(&code)));
        assert!(!gets_in(&devices, other, ALICE, Some(&code)));
        devices.pair(new, ALICE, ADDRESS).unwrap();
        assert!(gets_in(&devices, new, ALICE, None));

        // Somebody makes the Mac forget it.
        devices.paired.lock().unwrap().remove(&new);
        assert!(!gets_in(&devices, new, ALICE, Some(&code)));
    }

    #[test]
    fn a_code_ends_by_itself() {
        let folder = Folder::new("late");
        let config = Config {
            new_code_minutes: 0,
            ..config(&folder.0)
        };
        let (late, _) = config.new_code().unwrap();
        let devices = Devices::load(config).unwrap();
        assert!(!gets_in(&devices, device("2"), ALICE, Some(&late)));
    }

    #[test]
    fn a_device_is_known_only_with_the_user_who_logged_in_from_it() {
        let folder = Folder::new("users-of-devices");
        let device = device("7");
        // As versions up to 0.1.5 wrote it.
        let old = format!("{device}:\n  address: 100.64.0.1\n");
        fs::write(folder.0.join("devices.yaml"), old).unwrap();
        // Forgotten, and for good.
        for devices in [folder.load().unwrap(), folder.load().unwrap()] {
            assert!(!gets_in(&devices, device, ALICE, None));
            assert!(!gets_in(&devices, device, BOB, None));
        }
        let text = fs::read_to_string(folder.0.join("devices.yaml")).unwrap();
        assert!(!text.contains(&device.to_string()), "{text}");
        // Once she has logged in from it again, with a code, it is hers.
        let devices = folder.load().unwrap();
        devices.pair(device, ALICE, ADDRESS).unwrap();
        for devices in [devices, folder.load().unwrap()] {
            assert!(gets_in(&devices, device, ALICE, None));
            assert!(!gets_in(&devices, device, BOB, None));
        }
    }
}
