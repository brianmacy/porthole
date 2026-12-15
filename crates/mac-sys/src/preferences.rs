//! Settings that management software such as Mosyle sends to Macs, as configuration profiles.

use objc2_core_foundation::{
    CFBoolean, CFPreferencesAppValueIsForced, CFPreferencesCopyAppValue, CFString,
};

/// The value of a Boolean setting for the app with this bundle identifier, if a profile forces it. `None` if nothing forces
/// it, or if it is not a Boolean.
pub fn forced(domain: &str, key: &str) -> Option<bool> {
    let (domain, key) = (CFString::from_str(domain), CFString::from_str(key));
    if !CFPreferencesAppValueIsForced(&key, &domain) {
        return None;
    }
    let value = CFPreferencesCopyAppValue(&key, &domain)?;
    Some(value.downcast_ref::<CFBoolean>()?.as_bool())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_forced_without_a_profile() {
        assert_eq!(
            forced(
                "io.github.brianmacy.porthole.test",
                "SUEnableAutomaticChecks"
            ),
            None
        );
    }
}
