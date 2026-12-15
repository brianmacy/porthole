//! Opening and closing windows without animations, which only look slow and jerky from far away.

use anyhow::{Result, ensure};
use objc2_core_foundation::{
    CFBoolean, CFPreferencesCopyValue, CFPreferencesSetValue, CFPreferencesSynchronize, CFRetained,
    CFString, CFType, Type, kCFPreferencesAnyApplication, kCFPreferencesAnyHost,
    kCFPreferencesCurrentUser,
};
use tracing::warn;

/// Apps look at this whenever they open a window, so those that already run follow it too.
const SETTING: &str = "NSAutomaticWindowAnimationsEnabled";
/// Apps read any text as "no" that does not begin like a "yes". With this one we recognize our own change, even if this
/// program ended before it could undo it.
const OFF: &str = "off while Porthole is connected";

/// The Finder grows a window out of the icon that was opened, and back into it. Only its own setting stops that, and it follows
/// a change at once.
const FINDER: &str = "com.apple.finder";
const FINDER_SETTING: &str = "DisableAllAnimations";
/// The Finder ignores any text there, so our own settings say whether the change is ours.
const OURS: &str = "io.github.brianmacy.remote-desktop-agent";
const FINDER_CHANGED: &str = "FinderAnimationsDisabled";

/// Whose settings to change.
struct Domains {
    all_apps: CFRetained<CFString>,
    finder: CFRetained<CFString>,
    ours: CFRetained<CFString>,
}

impl Domains {
    fn real() -> Self {
        Self {
            all_apps: everywhere().retain(),
            finder: CFString::from_static_str(FINDER),
            ours: CFString::from_static_str(OURS),
        }
    }

    fn turn_off(&self) -> Result<()> {
        if get(&self.all_apps, SETTING).is_none() {
            set(
                &self.all_apps,
                SETTING,
                Some(&CFString::from_static_str(OFF)),
            )?;
        }
        if get(&self.finder, FINDER_SETTING).is_none() {
            let yes = CFBoolean::new(true);
            // First, so that a change is never taken for the user's.
            set(&self.ours, FINDER_CHANGED, Some(yes))?;
            set(&self.finder, FINDER_SETTING, Some(yes))?;
        }
        Ok(())
    }

    fn restore(&self) -> Result<()> {
        let ours = get(&self.all_apps, SETTING)
            .and_then(|value| value.downcast_ref::<CFString>().map(CFString::to_string))
            .is_some_and(|value| value == OFF);
        if ours {
            set(&self.all_apps, SETTING, None)?;
        }
        if get(&self.ours, FINDER_CHANGED).is_some() {
            set(&self.finder, FINDER_SETTING, None)?;
            set(&self.ours, FINDER_CHANGED, None)?;
        }
        Ok(())
    }
}

/// Windows of this user appear without animations as long as this exists.
pub struct Off(Domains);

impl Off {
    /// Leaves alone what the user has chosen.
    pub fn new() -> Result<Self> {
        Self::within(Domains::real())
    }

    fn within(domains: Domains) -> Result<Self> {
        // Undoes the first change too if the second one fails.
        let off = Self(domains);
        off.0.turn_off()?;
        Ok(off)
    }
}

impl Drop for Off {
    fn drop(&mut self) {
        if let Err(e) = self.0.restore() {
            warn!("{e:#}");
        }
    }
}

/// Undoes what an earlier run of this program left behind.
pub fn restore() -> Result<()> {
    Domains::real().restore()
}

/// The settings that count for all apps.
fn everywhere() -> &'static CFString {
    // SAFETY: a constant of CoreFoundation.
    unsafe { kCFPreferencesAnyApplication }
}

/// This user, on any Mac.
fn whose() -> (&'static CFString, &'static CFString) {
    // SAFETY: constants of CoreFoundation.
    unsafe { (kCFPreferencesCurrentUser, kCFPreferencesAnyHost) }
}

fn get(domain: &CFString, key: &str) -> Option<CFRetained<CFType>> {
    let (user, host) = whose();
    CFPreferencesCopyValue(&CFString::from_str(key), domain, user, host)
}

/// `value` is a text or a yes or no.
fn set(domain: &CFString, key: &str, value: Option<&CFType>) -> Result<()> {
    let (user, host) = whose();
    // SAFETY: texts and booleans are property lists.
    unsafe { CFPreferencesSetValue(&CFString::from_str(key), value, domain, user, host) };
    ensure!(
        CFPreferencesSynchronize(domain, user, host),
        "could not save the setting {key}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Instead of the real settings, so that nothing changes on the Mac that runs this.
    fn domains() -> Domains {
        let name = |part| CFString::from_str(&format!("io.github.brianmacy.porthole.test.{part}"));
        Domains {
            all_apps: name("all"),
            finder: name("finder"),
            ours: name("ours"),
        }
    }

    /// The settings for all apps and for the Finder.
    fn now() -> (Option<String>, Option<bool>) {
        let Domains {
            all_apps, finder, ..
        } = domains();
        (
            get(&all_apps, SETTING)
                .map(|value| value.downcast_ref::<CFString>().unwrap().to_string()),
            get(&finder, FINDER_SETTING)
                .map(|value| value.downcast_ref::<CFBoolean>().unwrap().value()),
        )
    }

    #[test]
    fn a_change_is_undone_but_the_users_own_choice_stays() {
        let test = domains();
        let clear = || {
            set(&test.all_apps, SETTING, None).unwrap();
            set(&test.finder, FINDER_SETTING, None).unwrap();
            set(&test.ours, FINDER_CHANGED, None).unwrap();
        };
        clear();

        let off = Off::within(domains()).unwrap();
        assert_eq!(now(), (Some(OFF.into()), Some(true)));
        drop(off);
        assert_eq!(now(), (None, None));

        // As after a crash.
        std::mem::forget(Off::within(domains()).unwrap());
        // A second start before anything was undone.
        std::mem::forget(Off::within(domains()).unwrap());
        domains().restore().unwrap();
        assert_eq!(now(), (None, None));

        for finder in [true, false] {
            let chosen = CFString::from_static_str("YES");
            set(&test.all_apps, SETTING, Some(&chosen)).unwrap();
            set(&test.finder, FINDER_SETTING, Some(CFBoolean::new(finder))).unwrap();
            drop(Off::within(domains()).unwrap());
            domains().restore().unwrap();
            assert_eq!(now(), (Some("YES".into()), Some(finder)));
        }

        clear();
    }
}
