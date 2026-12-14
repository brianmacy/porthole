//! Opening and closing windows without animations, which only look slow and jerky from far away.

use anyhow::{Result, ensure};
use objc2_core_foundation::{
    CFPreferencesCopyValue, CFPreferencesSetValue, CFPreferencesSynchronize, CFRetained, CFString,
    CFType, Type, kCFPreferencesAnyApplication, kCFPreferencesAnyHost, kCFPreferencesCurrentUser,
};
use tracing::warn;

/// Apps look at this whenever they open a window, so those that already run follow it too.
const SETTING: &str = "NSAutomaticWindowAnimationsEnabled";
/// Apps read any text as "no" that does not begin like a "yes". With this one we recognize our own change, even if this
/// program ended before it could undo it.
const OFF: &str = "off while Porthole is connected";

/// Windows of this user appear without animations as long as this exists.
pub struct Off {
    domain: CFRetained<CFString>,
}

impl Off {
    /// Does nothing if the user has chosen a setting of their own.
    pub fn new() -> Result<Self> {
        Self::within(everywhere().retain())
    }

    fn within(domain: CFRetained<CFString>) -> Result<Self> {
        if get(&domain).is_none() {
            set(&domain, Some(OFF))?;
        }
        Ok(Self { domain })
    }
}

impl Drop for Off {
    fn drop(&mut self) {
        if let Err(e) = restore_within(&self.domain) {
            warn!("{e:#}");
        }
    }
}

/// Undoes what an earlier run of this program left behind.
pub fn restore() -> Result<()> {
    restore_within(everywhere())
}

fn restore_within(domain: &CFString) -> Result<()> {
    let ours = get(domain)
        .and_then(|value| value.downcast_ref::<CFString>().map(CFString::to_string))
        .is_some_and(|value| value == OFF);
    if ours {
        set(domain, None)?;
    }
    Ok(())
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

fn get(domain: &CFString) -> Option<CFRetained<CFType>> {
    let (user, host) = whose();
    CFPreferencesCopyValue(&CFString::from_str(SETTING), domain, user, host)
}

fn set(domain: &CFString, value: Option<&str>) -> Result<()> {
    let (user, host) = whose();
    let value = value.map(CFString::from_str);
    let value = value.as_ref().map(|value| -> &CFType { value });
    // SAFETY: a string is a property list.
    unsafe { CFPreferencesSetValue(&CFString::from_str(SETTING), value, domain, user, host) };
    ensure!(
        CFPreferencesSynchronize(domain, user, host),
        "could not save the setting for window animations"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Instead of the settings for all apps, so that nothing changes on the Mac that runs this.
    fn domain() -> CFRetained<CFString> {
        CFString::from_static_str("io.github.brianmacy.porthole.test")
    }

    fn text() -> Option<String> {
        get(&domain()).map(|value| value.downcast_ref::<CFString>().unwrap().to_string())
    }

    #[test]
    fn a_change_is_undone_but_the_users_own_choice_stays() {
        set(&domain(), None).unwrap();

        let off = Off::within(domain()).unwrap();
        assert_eq!(text().as_deref(), Some(OFF));
        drop(off);
        assert_eq!(text(), None);

        // As after a crash.
        std::mem::forget(Off::within(domain()).unwrap());
        restore_within(&domain()).unwrap();
        assert_eq!(text(), None);

        set(&domain(), Some("YES")).unwrap();
        drop(Off::within(domain()).unwrap());
        restore_within(&domain()).unwrap();
        assert_eq!(text().as_deref(), Some("YES"));

        set(&domain(), None).unwrap();
    }
}
