//! The program as macOS sees it.

use std::rc::Rc;

use anyhow::{Context, Result};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::ProtocolObject, sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSMenu, NSMenuItem, NSWorkspace,
};
use objc2_core_foundation::{CFString, CFUserNotification};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSObject, NSObjectProtocol,
    NSString, NSURL, ns_string,
};
use tracing::{info, warn};

/// Handles macOS events until the program ends. Everything else belongs on other threads. Without this macOS neither
/// creates virtual displays nor notices changes to displays.
///
/// While `no_restart` returns a text, macOS cannot restart or shut down in the usual way, and shows that text instead.
/// Logging out still works, and so does `shutdown`.
pub fn run_in_background(no_restart: impl Fn() -> Option<String> + 'static) -> Result<()> {
    let main = MainThreadMarker::new().context("only the main thread can handle events")?;
    let app = NSApplication::sharedApplication(main);
    // No Dock icon and no menus.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let guard = Guard::alloc(main).set_ivars(Box::new(no_restart));
    // SAFETY: plain NSObject init on a freshly allocated object.
    let guard: Retained<Guard> = unsafe { msg_send![super(guard), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*guard)));
    app.run();
    Ok(())
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Guard does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Box<dyn Fn() -> Option<String>>]
    struct Guard;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Guard {}

    // SAFETY: the signature matches NSApplicationDelegate.
    unsafe impl NSApplicationDelegate for Guard {
        #[unsafe(method(applicationShouldTerminate:))]
        fn quitting(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            let event = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent();
            let reason = event.as_deref().and_then(quit_reason);
            info!(reason = %reason.map_or("none".into(), name), "macOS wants this program to quit");
            match self.ivars()() {
                Some(text) if reason.is_some_and(is_restart) => {
                    notify("This Mac did not restart", &text);
                    NSApplicationTerminateReply::TerminateCancel
                }
                _ => NSApplicationTerminateReply::TerminateNow,
            }
        }
    }
);

/// `kAEQuitReason`: why macOS asks an app to quit.
fn quit_reason(event: &NSAppleEventDescriptor) -> Option<u32> {
    let key = u32::from_be_bytes(*b"why?");
    event
        .attributeDescriptorForKeyword(key)
        .or_else(|| event.paramDescriptorForKeyword(key))
        .map(|reason| reason.typeCodeValue())
}

/// `kAERestart`, `kAEShutDown` and the variants that ask the user first.
fn is_restart(reason: u32) -> bool {
    [b"rest", b"shut", b"rrst", b"rsdn"].contains(&&reason.to_be_bytes())
}

fn name(code: u32) -> String {
    code.to_be_bytes().escape_ascii().to_string()
}

/// Shows a text in a window of macOS, without waiting for an answer.
fn notify(title: &str, text: &str) {
    let (title, text) = (CFString::from_str(title), CFString::from_str(text));
    let failed = CFUserNotification::display_notice(
        0.0,
        0,
        None,
        None,
        None,
        Some(&title),
        Some(&text),
        None,
    );
    if failed != 0 {
        warn!(code = failed, "could not show why this Mac did not restart");
    }
}

/// What the user does with the app as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The user wants to quit. The program has to end itself.
    Quit,
    /// The user clicked the app in the Dock.
    Reopened,
    /// The user comes back from another app.
    Returned,
    /// The user chose Settings in the menu.
    Settings,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Rc<dyn Fn(Event)>]
    struct Delegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the signatures match NSApplicationDelegate.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn quitting(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            self.ivars()(Event::Quit);
            NSApplicationTerminateReply::TerminateCancel
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _: &NSApplication, _: bool) -> bool {
            self.ivars()(Event::Reopened);
            false
        }

        #[unsafe(method(applicationDidBecomeActive:))]
        fn returned(&self, _: &NSNotification) {
            self.ivars()(Event::Returned);
        }
    }

    impl Delegate {
        #[unsafe(method(showSettings:))]
        fn show_settings(&self, _: &NSMenuItem) {
            self.ivars()(Event::Settings);
        }
    }
);

/// Runs an app with windows until the program ends. `ready` must not block; everything else belongs on other threads.
pub fn run(handler: impl Fn(Event) + 'static, ready: impl FnOnce()) -> Result<()> {
    let main = MainThreadMarker::new().context("windows belong to the main thread")?;
    let app = NSApplication::sharedApplication(main);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.setMainMenu(Some(&menu(main)));
    let delegate = Delegate::alloc(main).set_ivars(Rc::new(handler));
    // SAFETY: plain NSObject init on a freshly allocated object.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    ready();
    app.run();
    Ok(())
}

/// Opens a page of System Settings, an app or a website.
pub fn open(url: &str) -> Result<()> {
    let address = NSURL::URLWithString(&NSString::from_str(url)).context("not an address")?;
    let opened = NSWorkspace::sharedWorkspace().openURL(&address);
    anyhow::ensure!(opened, "macOS could not open {url}");
    Ok(())
}

/// The shortcuts work only while no session has the keyboard, because then they belong to the host.
fn menu(main: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(main);
    let add = |title: &NSString, items: &[(&NSString, objc2::runtime::Sel, &NSString)]| {
        let item = NSMenuItem::new(main);
        let menu = NSMenu::initWithTitle(NSMenu::alloc(main), title);
        for (title, action, key) in items {
            // SAFETY: NSApplication, its delegate, windows and text fields implement these for a menu item.
            unsafe { menu.addItemWithTitle_action_keyEquivalent(title, Some(*action), key) };
        }
        item.setSubmenu(Some(&menu));
        bar.addItem(&item);
    };
    add(
        ns_string!("Porthole"),
        &[
            (
                ns_string!("About Porthole"),
                sel!(orderFrontStandardAboutPanel:),
                ns_string!(""),
            ),
            (
                ns_string!("Settings…"),
                sel!(showSettings:),
                ns_string!(","),
            ),
            (ns_string!("Hide Porthole"), sel!(hide:), ns_string!("h")),
            (
                ns_string!("Quit Porthole"),
                sel!(terminate:),
                ns_string!("q"),
            ),
        ],
    );
    // Without these, the shortcuts do nothing in text fields.
    add(
        ns_string!("Edit"),
        &[
            (ns_string!("Undo"), sel!(undo:), ns_string!("z")),
            (ns_string!("Cut"), sel!(cut:), ns_string!("x")),
            (ns_string!("Copy"), sel!(copy:), ns_string!("c")),
            (ns_string!("Paste"), sel!(paste:), ns_string!("v")),
            (ns_string!("Select All"), sel!(selectAll:), ns_string!("a")),
        ],
    );
    add(
        ns_string!("Window"),
        &[
            (ns_string!("Close"), sel!(performClose:), ns_string!("w")),
            (
                ns_string!("Minimize"),
                sel!(performMiniaturize:),
                ns_string!("m"),
            ),
            (
                ns_string!("Enter Full Screen"),
                sel!(toggleFullScreen:),
                ns_string!(""),
            ),
        ],
    );
    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_restart_from_a_logout() {
        let quit = |reason: &[u8; 4]| {
            let code = |text: &[u8; 4]| u32::from_be_bytes(*text);
            let event = NSAppleEventDescriptor::appleEventWithEventClass_eventID_targetDescriptor_returnID_transactionID(
                code(b"aevt"),
                code(b"quit"),
                None,
                -1,
                0,
            );
            let reason = NSAppleEventDescriptor::descriptorWithEnumCode(code(reason));
            event.setAttributeDescriptor_forKeyword(&reason, code(b"why?"));
            quit_reason(&event)
        };
        assert!(quit(b"rest").is_some_and(is_restart));
        assert!(quit(b"shut").is_some_and(is_restart));
        assert_eq!(quit(b"rlgo").map(is_restart), Some(false));
    }
}
