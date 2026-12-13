//! The program as macOS sees it.

use anyhow::{Context, Result};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

/// Handles macOS events until the program ends. Everything else belongs on other threads. Without this macOS neither
/// creates virtual displays nor notices changes to displays.
pub fn run_in_background() -> Result<()> {
    let main = MainThreadMarker::new().context("only the main thread can handle events")?;
    let app = NSApplication::sharedApplication(main);
    // No Dock icon and no menus.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
    Ok(())
}
