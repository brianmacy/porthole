//! Keeps the displays on.

use anyhow::{Result, ensure};
use objc2_core_foundation::CFString;
use objc2_io_kit::{
    IOPMAssertionCreateWithName, IOPMAssertionDeclareUserActivity, IOPMAssertionID,
    IOPMAssertionRelease, IOPMUserActiveType, IOReturn, kIOPMAssertionLevelOn,
};

/// Apple's name for an assertion that keeps displays on although nobody uses the Mac.
const KEEP_DISPLAYS_ON: &str = "PreventUserIdleDisplaySleep";

/// Displays stay on as long as this exists.
pub struct Awake(Vec<IOPMAssertionID>);

impl Awake {
    /// Switches the displays on too. `reason` appears in `pmset -g assertions`.
    pub fn new(reason: &str) -> Result<Self> {
        let reason = CFString::from_str(reason);
        let mut awake = Self(Vec::new());
        awake.add("switch the displays on", |id| {
            let remote = IOPMUserActiveType::Remote;
            // SAFETY: the name is a live string, and `id` a valid place for the number.
            unsafe { IOPMAssertionDeclareUserActivity(Some(&reason), remote, id) }
        })?;
        awake.add("keep the displays on", |id| {
            let kind = CFString::from_static_str(KEEP_DISPLAYS_ON);
            // SAFETY: as above.
            unsafe {
                IOPMAssertionCreateWithName(Some(&kind), kIOPMAssertionLevelOn, Some(&reason), id)
            }
        })?;
        Ok(awake)
    }

    fn add(
        &mut self,
        what: &str,
        assert: impl FnOnce(*mut IOPMAssertionID) -> IOReturn,
    ) -> Result<()> {
        let mut id = 0;
        let error = assert(&mut id);
        ensure!(error == 0, "could not {what}: {error:#x}");
        self.0.push(id);
        Ok(())
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        for id in &self.0 {
            // Fails only for numbers that are already released. The first one may expire by itself.
            let _ = IOPMAssertionRelease(*id);
        }
    }
}
