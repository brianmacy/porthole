//! The window with the app's settings. There is only one so far.

use anyhow::{Context, Result};
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSTextField, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString};

use crate::window::{label, new_window, picture};

const WIDTH: f64 = 440.0;
const MARGIN: f64 = 20.0;
/// Where the text next to a checkbox starts.
const INDENT: f64 = 20.0;
const GAP: f64 = 6.0;

/// What the user wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// They turned the setting on or off.
    Switched(bool),
    /// The button below it.
    Act,
    /// The window was closed.
    Closed,
}

/// The state of the setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting<'a> {
    /// Whether it is on.
    pub on: bool,
    /// What that means at the moment.
    pub note: &'a str,
    /// Whether the user can do something about it with the button.
    pub can_act: bool,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Controller does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Box<dyn Fn(Choice)>]
    struct Controller;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Controller {}

    // SAFETY: the signature matches NSWindowDelegate.
    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowWillClose:))]
        fn closing(&self, _: &NSNotification) {
            self.ivars()(Choice::Closed);
        }
    }

    impl Controller {
        #[unsafe(method(switch:))]
        fn switch(&self, sender: &NSButton) {
            self.ivars()(Choice::Switched(sender.state() == NSControlStateValueOn));
        }

        #[unsafe(method(act:))]
        fn act(&self, _: &NSButton) {
            self.ivars()(Choice::Act);
        }
    }
);

/// The window, usable from any thread except the main one.
pub struct Settings(MainThreadBound<Parts>);

struct Parts {
    window: Retained<NSWindow>,
    /// The window and the buttons do not keep it.
    _controller: Retained<Controller>,
    switch: Retained<NSButton>,
    note: Retained<NSTextField>,
    button: Retained<NSButton>,
}

impl Settings {
    /// Makes the window without showing it. `title` says what the setting does, `action` what its button does.
    /// `handler` runs on the main thread.
    pub fn new(
        title: &str,
        action: &str,
        handler: impl Fn(Choice) + Send + 'static,
    ) -> Result<Self> {
        run_on_main(|main| {
            let parts = Parts::new(main, title, action, Box::new(handler))?;
            Ok(Self(MainThreadBound::new(parts, main)))
        })
    }

    /// Updates what the window shows.
    pub fn show(&self, setting: Setting) {
        run_on_main(|main| self.0.get(main).show(setting));
    }

    /// Opens the window, or puts it in front.
    pub fn bring_forward(&self) {
        run_on_main(|main| {
            let window = &self.0.get(main).window;
            if !window.isVisible() {
                window.center();
            }
            window.makeKeyAndOrderFront(None);
            NSApplication::sharedApplication(main).activate();
        });
    }

    /// What the window looks like, as a PNG. Needs no permission.
    pub fn picture(&self) -> Result<Vec<u8>> {
        run_on_main(|main| picture(&self.0.get(main).window))
    }
}

impl Parts {
    fn new(
        main: MainThreadMarker,
        title: &str,
        action: &str,
        handler: Box<dyn Fn(Choice)>,
    ) -> Result<Self> {
        let window = new_window(main, "Settings", (WIDTH, 100.0));
        window.setStyleMask(NSWindowStyleMask::Titled | NSWindowStyleMask::Closable);
        let controller = Controller::alloc(main).set_ivars(handler);
        // SAFETY: plain NSObject init on a freshly allocated object.
        let controller: Retained<Controller> = unsafe { msg_send![super(controller), init] };
        window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        let target: &AnyObject = &controller;
        // SAFETY: the controller implements both for a button, and lives as long as the window.
        let (switch, button) = unsafe {
            (
                NSButton::checkboxWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(target),
                    Some(sel!(switch:)),
                    main,
                ),
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(action),
                    Some(target),
                    Some(sel!(act:)),
                    main,
                ),
            )
        };
        switch.sizeToFit();
        button.sizeToFit();
        let small = NSFont::systemFontOfSize(12.0);
        let note = label(main, "", &small, &NSColor::secondaryLabelColor());
        let all = window.contentView().context("the window has no contents")?;
        all.addSubview(&switch);
        all.addSubview(&note);
        all.addSubview(&button);
        Ok(Self {
            window,
            _controller: controller,
            switch,
            note,
            button,
        })
    }

    fn show(&self, setting: Setting) {
        self.switch.setState(if setting.on {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.note.setStringValue(&NSString::from_str(setting.note));
        self.button.setHidden(!setting.can_act);

        // From the bottom to the top, because that is how macOS counts.
        let left = MARGIN + INDENT;
        let mut bottom = MARGIN;
        if setting.can_act {
            self.button.setFrameOrigin(CGPoint::new(left, bottom));
            bottom += self.button.frame().size.height + 2.0 * GAP;
        }
        let width = WIDTH - left - MARGIN;
        let height = self.note.sizeThatFits(CGSize::new(width, 1000.0)).height;
        self.note.setFrameSize(CGSize::new(width, height));
        self.note.setFrameOrigin(CGPoint::new(left, bottom));
        bottom += height + GAP;
        self.switch.setFrameOrigin(CGPoint::new(MARGIN, bottom));
        bottom += self.switch.frame().size.height + MARGIN;

        // The title bar stays where it is.
        let before = self.window.frame();
        let top = CGPoint::new(before.origin.x, before.origin.y + before.size.height);
        self.window.setContentSize(CGSize::new(WIDTH, bottom));
        self.window.setFrameTopLeftPoint(top);
    }
}
