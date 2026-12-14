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
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, NSURL, ns_string};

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

/// What the user does with the app as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The user wants to quit. The program has to end itself.
    Quit,
    /// The user clicked the app in the Dock.
    Reopened,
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
            // SAFETY: NSApplication and NSWindow implement these, and take any sender.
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
            (ns_string!("Hide Porthole"), sel!(hide:), ns_string!("h")),
            (
                ns_string!("Quit Porthole"),
                sel!(terminate:),
                ns_string!("q"),
            ),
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
