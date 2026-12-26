//! The program as macOS sees it.

use std::rc::Rc;

use anyhow::{Context, Result};
use dispatch2::{DispatchQueue, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAboutPanelOptionCredits, NSAboutPanelOptionVersion, NSApplication,
    NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply, NSBeep,
    NSColor, NSEventMask, NSEventModifierFlags, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSMenu, NSMenuItem, NSMutableParagraphStyle,
    NSParagraphStyleAttributeName, NSRunningApplication, NSTextAlignment, NSWindow, NSWorkspace,
};
use objc2_foundation::{
    NSAppleEventManager, NSArray, NSAttributedString, NSDate, NSDefaultRunLoopMode, NSDictionary,
    NSNotification, NSObject, NSObjectProtocol, NSString, NSURL, ns_string,
};

/// `keyAEPropData` of an open-application Apple event.
const PROPERTIES: u32 = u32::from_be_bytes(*b"prdt");
/// `keyAELaunchedAsLogInItem`: macOS opened the app because the user logged in.
const AT_LOGIN: u32 = u32::from_be_bytes(*b"lgit");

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

/// Handles the next event, or waits for one for a moment. Only for when macOS waits for us and does not do it itself.
pub(crate) fn handle_next_event(main: MainThreadMarker) {
    let app = NSApplication::sharedApplication(main);
    // SAFETY: an immutable string constant exported by Foundation.
    let mode = unsafe { NSDefaultRunLoopMode };
    let soon = NSDate::dateWithTimeIntervalSinceNow(0.02);
    let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(
        NSEventMask::Any,
        Some(&soon),
        mode,
        true,
    );
    if let Some(event) = event {
        app.sendEvent(&event);
    }
}

/// What the user does with the app as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The user wants to quit. The program has to end itself.
    Quit,
    /// The user clicked the app in the Dock.
    Reopened,
    /// The user comes back from another app.
    Returned,
    /// The user chose Settings in the menu.
    Settings,
    /// The app has started. `at_login` if macOS opened it because the user logged in.
    Launched {
        /// Whether macOS opened it as a login item.
        at_login: bool,
    },
    /// Somebody opened a link for this app, such as `porthole://settings/this-mac`.
    Opened(String),
    /// The user chose the menu item about updates.
    Updates,
}

/// Finds the menu item about updates.
const UPDATES: isize = 1;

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

        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _: &NSNotification) {
            self.ivars()(Event::Launched {
                at_login: is_login_launch(),
            });
        }

        #[unsafe(method(application:openURLs:))]
        fn opened(&self, _: &NSApplication, urls: &NSArray<NSURL>) {
            for url in urls {
                if let Some(url) = url.absoluteString() {
                    self.ivars()(Event::Opened(url.to_string()));
                }
            }
        }
    }

    impl Delegate {
        #[unsafe(method(showAbout:))]
        fn show_about(&self, _: &NSMenuItem) {
            show_about(self.mtm());
        }

        #[unsafe(method(showSettings:))]
        fn show_settings(&self, _: &NSMenuItem) {
            self.ivars()(Event::Settings);
        }

        #[unsafe(method(checkForUpdates:))]
        fn check_for_updates(&self, _: &NSMenuItem) {
            self.ivars()(Event::Updates);
        }
    }
);

/// Runs an app with windows until the program ends. `ready` must not block; everything else belongs on other threads.
pub fn run(handler: impl Fn(Event) + 'static, ready: impl FnOnce()) -> Result<()> {
    let main = MainThreadMarker::new().context("windows belong to the main thread")?;
    let app = NSApplication::sharedApplication(main);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // No window of the app is a document, so tabs would only add menu items that do nothing useful.
    NSWindow::setAllowsAutomaticWindowTabbing(false, main);
    app.setMainMenu(Some(&menu(main)));
    let delegate = Delegate::alloc(main).set_ivars(Rc::new(handler));
    // SAFETY: plain NSObject init on a freshly allocated object.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    ready();
    app.run();
    Ok(())
}

/// What the app is, below its version. The version alone, because the build number is the same.
const ABOUT: &str = "Remote desktop for your Macs on Tailscale.";

fn show_about(main: MainThreadMarker) {
    let style = NSMutableParagraphStyle::new();
    style.setAlignment(NSTextAlignment::Center);
    // SAFETY: immutable constants, and each value has the type that its key wants.
    let credits = unsafe {
        let keys = [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ];
        let font = NSFont::systemFontOfSize(NSFont::smallSystemFontSize());
        let color = NSColor::secondaryLabelColor();
        let values: [&AnyObject; 3] = [&font, &color, &style];
        let attributes = NSDictionary::from_slices(&keys, &values);
        NSAttributedString::new_with_attributes(&NSString::from_str(ABOUT), &attributes)
    };
    let empty = NSString::new();
    // SAFETY: immutable constants, and each value has the type that its key wants.
    let options = unsafe {
        let keys = [NSAboutPanelOptionVersion, NSAboutPanelOptionCredits];
        let values: [&AnyObject; 2] = [&empty, &credits];
        NSDictionary::from_slices(&keys, &values)
    };
    // SAFETY: the dictionary has only keys of the About panel, with values of their types.
    unsafe {
        NSApplication::sharedApplication(main).orderFrontStandardAboutPanelWithOptions(&options)
    };
}

/// Whether the Apple event that opened the app says that it was opened at login. Only during `applicationDidFinishLaunching:`.
fn is_login_launch() -> bool {
    let event = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent();
    event
        .and_then(|event| event.paramDescriptorForKeyword(PROPERTIES))
        .is_some_and(|properties| properties.enumCodeValue() == AT_LOGIN)
}

/// Shows the app in the Dock and the app switcher, or keeps it in the menu bar only. A window that opens does the first itself.
pub fn set_in_dock(on: bool) {
    run_on_main(|main| {
        let app = NSApplication::sharedApplication(main);
        let policy = if on {
            NSApplicationActivationPolicy::Regular
        } else {
            NSApplicationActivationPolicy::Accessory
        };
        if app.activationPolicy() != policy {
            app.setActivationPolicy(policy);
        }
    });
}

/// Whether an app with this bundle identifier runs for this user.
pub fn is_running(bundle: &str) -> bool {
    let apps =
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle));
    apps.iter().any(|app| !app.isTerminated())
}

/// Names the menu item about updates, such as “Update to 1.2.3…”.
pub fn set_update_item(title: &str) {
    run_on_main(|main| {
        let title = NSString::from_str(title);
        let app = NSApplication::sharedApplication(main);
        let menu = app.mainMenu().and_then(|bar| bar.itemAtIndex(0)?.submenu());
        if let Some(item) = menu.and_then(|menu| menu.itemWithTag(UPDATES)) {
            item.setTitle(&title);
        }
    });
}

/// Shows a badge on the app's icon in the Dock, or none.
pub fn set_badge(label: Option<&str>) {
    run_on_main(|main| {
        let label = label.map(NSString::from_str);
        NSApplication::sharedApplication(main)
            .dockTile()
            .setBadgeLabel(label.as_deref());
    });
}

/// Tells the user that what they have just done does nothing. Does not wait for the main thread.
pub fn beep() {
    DispatchQueue::main().exec_async(|| {
        NSBeep();
    });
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
            if title.is_empty() {
                menu.addItem(&NSMenuItem::separatorItem(main));
                continue;
            }
            // SAFETY: NSApplication, its delegate, windows and text fields implement these for a menu item.
            let item =
                unsafe { menu.addItemWithTitle_action_keyEquivalent(title, Some(*action), key) };
            if *action == sel!(checkForUpdates:) {
                item.setTag(UPDATES);
            }
            if *action == sel!(hideOtherApplications:) {
                item.setKeyEquivalentModifierMask(
                    NSEventModifierFlags::Command | NSEventModifierFlags::Option,
                );
            }
        }
        item.setSubmenu(Some(&menu));
        bar.addItem(&item);
        menu
    };
    let line = (ns_string!(""), sel!(hide:), ns_string!(""));
    add(
        ns_string!("Porthole"),
        &[
            (
                ns_string!("About Porthole"),
                sel!(showAbout:),
                ns_string!(""),
            ),
            (
                ns_string!("Check for Updates…"),
                sel!(checkForUpdates:),
                ns_string!(""),
            ),
            line,
            (
                ns_string!("Settings…"),
                sel!(showSettings:),
                ns_string!(","),
            ),
            line,
            (ns_string!("Hide Porthole"), sel!(hide:), ns_string!("h")),
            (
                ns_string!("Hide Others"),
                sel!(hideOtherApplications:),
                ns_string!("h"),
            ),
            (
                ns_string!("Show All"),
                sel!(unhideAllApplications:),
                ns_string!(""),
            ),
            line,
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
            // A capital letter means Shift.
            (ns_string!("Redo"), sel!(redo:), ns_string!("Z")),
            line,
            (ns_string!("Cut"), sel!(cut:), ns_string!("x")),
            (ns_string!("Copy"), sel!(copy:), ns_string!("c")),
            (ns_string!("Paste"), sel!(paste:), ns_string!("v")),
            (ns_string!("Select All"), sel!(selectAll:), ns_string!("a")),
        ],
    );
    let windows = add(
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
    // macOS lists the open windows there.
    NSApplication::sharedApplication(main).setWindowsMenu(Some(&windows));
    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_that_does_not_exist_is_not_running() {
        assert!(!is_running("io.github.brianmacy.no-such-app"));
    }
}
