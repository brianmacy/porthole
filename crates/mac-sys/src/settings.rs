//! The window with the app's settings: rows from top to bottom, which the caller describes.

use std::cell::RefCell;

use anyhow::{Context, Result};
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSButton, NSColor, NSControlStateValueOff,
    NSControlStateValueOn, NSControlTextEditingDelegate, NSFont, NSFontWeightSemibold, NSTextField,
    NSTextFieldDelegate, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString};

use crate::window::{alert, label, new_window, picture, show_alert};

const WIDTH: f64 = 480.0;
const MARGIN: f64 = 20.0;
/// Where the text next to a checkbox starts.
const INDENT: f64 = 20.0;

/// Tells the controls apart.
pub type Id = isize;

/// What the window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// Starts a section.
    Heading(String),
    /// Something that is on or off.
    Check {
        /// Comes back with the user's choice.
        id: Id,
        /// What it does.
        title: String,
        /// Whether it is on.
        on: bool,
        /// Whether the user can change it.
        enabled: bool,
    },
    /// Explains the row above.
    Note(String),
    /// One line of text.
    Field {
        /// Comes back with the user's choice.
        id: Id,
        /// For people who cannot see the note above.
        title: String,
        /// What is in it.
        value: String,
        /// Whether the user can change it.
        enabled: bool,
    },
    /// Does something.
    Button {
        /// Comes back with the user's choice.
        id: Id,
        /// What it does.
        title: String,
        /// Whether the user can click it.
        enabled: bool,
    },
}

impl Row {
    /// Whether the same view can show both.
    fn is_like(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Heading(_), Self::Heading(_)) | (Self::Note(_), Self::Note(_)) => true,
            (Self::Check { id: a, .. }, Self::Check { id: b, .. })
            | (Self::Field { id: a, .. }, Self::Field { id: b, .. })
            | (Self::Button { id: a, .. }, Self::Button { id: b, .. }) => a == b,
            _ => false,
        }
    }

    /// Space above it.
    fn gap(&self) -> f64 {
        match self {
            Self::Heading(_) => 22.0,
            Self::Check { .. } => 12.0,
            Self::Note(_) => 5.0,
            Self::Field { .. } => 6.0,
            Self::Button { .. } => 12.0,
        }
    }
}

/// What the user wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// They turned a checkbox on or off.
    Switched(Id, bool),
    /// They changed a field to this.
    Typed(Id, String),
    /// They clicked a button.
    Pressed(Id),
    /// The window was closed.
    Closed,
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

    // SAFETY: the signature matches NSControlTextEditingDelegate.
    unsafe impl NSControlTextEditingDelegate for Controller {
        #[unsafe(method(controlTextDidChange:))]
        fn typed(&self, change: &NSNotification) {
            let field = change.object().and_then(|it| it.downcast::<NSTextField>().ok());
            if let Some(field) = field {
                let text = field.stringValue().to_string();
                self.ivars()(Choice::Typed(field.tag(), text));
            }
        }
    }

    // SAFETY: it has no required methods.
    unsafe impl NSTextFieldDelegate for Controller {}

    impl Controller {
        #[unsafe(method(switch:))]
        fn switch(&self, sender: &NSButton) {
            let on = sender.state() == NSControlStateValueOn;
            self.ivars()(Choice::Switched(sender.tag(), on));
        }

        #[unsafe(method(press:))]
        fn press(&self, sender: &NSButton) {
            self.ivars()(Choice::Pressed(sender.tag()));
        }
    }
);

/// The window, usable from any thread except the main one.
pub struct Settings(MainThreadBound<Parts>);

struct Parts {
    window: Retained<NSWindow>,
    controller: Retained<Controller>,
    rows: RefCell<Vec<(Row, View)>>,
}

enum View {
    Text(Retained<NSTextField>),
    Button(Retained<NSButton>),
}

impl View {
    fn view(&self) -> &NSView {
        match self {
            Self::Text(text) => text,
            Self::Button(button) => button,
        }
    }
}

impl Settings {
    /// Makes the window without showing it. `handler` runs on the main thread.
    pub fn new(handler: impl Fn(Choice) + Send + 'static) -> Self {
        run_on_main(|main| {
            let window = new_window(main, "Settings", (WIDTH, 100.0));
            window.setStyleMask(NSWindowStyleMask::Titled | NSWindowStyleMask::Closable);
            let controller = Controller::alloc(main).set_ivars(Box::new(handler));
            // SAFETY: plain NSObject init on a freshly allocated object.
            let controller: Retained<Controller> = unsafe { msg_send![super(controller), init] };
            window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
            let parts = Parts {
                window,
                controller,
                rows: RefCell::default(),
            };
            Self(MainThreadBound::new(parts, main))
        })
    }

    /// Replaces what the window shows. Whoever is typing can go on.
    pub fn show(&self, rows: Vec<Row>) -> Result<()> {
        run_on_main(|main| self.0.get(main).show(main, rows))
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

    /// Tells the user something, or asks a question if there are two `buttons`. `answer` gets whether the user chose the
    /// first one.
    pub fn ask(
        &self,
        title: &str,
        text: &str,
        buttons: Option<(&str, &str)>,
        answer: impl FnOnce(bool) + Send + 'static,
    ) {
        run_on_main(|main| {
            let is_question = buttons.is_some();
            let alert = alert(main, title, text, buttons);
            let window = &self.0.get(main).window;
            show_alert(&alert, window, move |first| answer(is_question && first));
        });
    }

    /// What the window looks like, as a PNG. Needs no permission.
    pub fn picture(&self) -> Result<Vec<u8>> {
        run_on_main(|main| picture(&self.0.get(main).window))
    }
}

impl Parts {
    fn show(&self, main: MainThreadMarker, rows: Vec<Row>) -> Result<()> {
        let mut shown = self.rows.borrow_mut();
        if shown.iter().map(|(row, _)| row).eq(&rows) {
            return Ok(());
        }
        let all = self
            .window
            .contentView()
            .context("the window has no contents")?;
        let alike = shown
            .iter()
            .zip(&rows)
            .all(|((old, _), new)| old.is_like(new));
        if alike && shown.len() == rows.len() {
            for ((old, _), new) in shown.iter_mut().zip(rows) {
                *old = new;
            }
        } else {
            for (_, old) in shown.drain(..) {
                old.view().removeFromSuperview();
            }
            for row in rows {
                let view = self.view(main, &row);
                all.addSubview(view.view());
                shown.push((row, view));
            }
        }
        let heights = shown
            .iter()
            .map(|(row, view)| fill(row, view))
            .collect::<Vec<_>>();
        let gaps = shown.iter().skip(1).map(|(row, _)| row.gap()).sum::<f64>();
        let mut top = heights.iter().sum::<f64>() + gaps + 2.0 * MARGIN;

        // The title bar stays where it is.
        let before = self.window.frame();
        let corner = CGPoint::new(before.origin.x, before.origin.y + before.size.height);
        self.window.setContentSize(CGSize::new(WIDTH, top));
        self.window.setFrameTopLeftPoint(corner);

        top -= MARGIN;
        for (i, ((row, view), height)) in shown.iter().zip(heights).enumerate() {
            top -= height + if i == 0 { 0.0 } else { row.gap() };
            let left = match row {
                Row::Heading(_) | Row::Check { .. } => MARGIN,
                _ => MARGIN + INDENT,
            };
            view.view().setFrameOrigin(CGPoint::new(left, top));
        }
        Ok(())
    }

    fn view(&self, main: MainThreadMarker, row: &Row) -> View {
        let target: &AnyObject = &self.controller;
        match row {
            Row::Heading(_) => {
                // SAFETY: an immutable constant.
                let font = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold });
                View::Text(label(main, "", &font, &NSColor::labelColor()))
            }
            Row::Note(_) => {
                let font = NSFont::systemFontOfSize(12.0);
                View::Text(label(main, "", &font, &NSColor::secondaryLabelColor()))
            }
            Row::Field { id, title, .. } => {
                let field = NSTextField::textFieldWithString(&NSString::new(), main);
                field.setTag(*id);
                field.setAccessibilityLabel(Some(&NSString::from_str(title)));
                // SAFETY: the controller lives as long as the window, and the field does not keep it.
                unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&*self.controller))) };
                View::Text(field)
            }
            Row::Check { id, title, .. } => {
                let title = NSString::from_str(title);
                // SAFETY: the controller implements `switch:` for a button, and lives as long as the window.
                let button = unsafe {
                    let action = Some(sel!(switch:));
                    NSButton::checkboxWithTitle_target_action(&title, Some(target), action, main)
                };
                button.setTag(*id);
                View::Button(button)
            }
            Row::Button { id, title, .. } => {
                let title = NSString::from_str(title);
                // SAFETY: the controller implements `press:` for a button, and lives as long as the window.
                let button = unsafe {
                    let action = Some(sel!(press:));
                    NSButton::buttonWithTitle_target_action(&title, Some(target), action, main)
                };
                button.setTag(*id);
                View::Button(button)
            }
        }
    }
}

/// Puts the contents of `row` into its view. Returns the height.
fn fill(row: &Row, view: &View) -> f64 {
    let left = match row {
        Row::Heading(_) => MARGIN,
        _ => MARGIN + INDENT,
    };
    let width = WIDTH - left - MARGIN;
    match (row, view) {
        (Row::Heading(text) | Row::Note(text), View::Text(view)) => {
            view.setStringValue(&NSString::from_str(text));
            let height = view.sizeThatFits(CGSize::new(width, 1000.0)).height;
            view.setFrameSize(CGSize::new(width, height));
        }
        (Row::Field { value, enabled, .. }, View::Text(view)) => {
            // Setting what is there already would move the cursor.
            if view.stringValue().to_string() != *value {
                view.setStringValue(&NSString::from_str(value));
            }
            view.setEnabled(*enabled);
            view.setFrameSize(CGSize::new(width, view.fittingSize().height));
        }
        (
            Row::Check { title, enabled, .. } | Row::Button { title, enabled, .. },
            View::Button(view),
        ) => {
            view.setTitle(&NSString::from_str(title));
            view.setEnabled(*enabled);
            if let Row::Check { on, .. } = row {
                let state = [NSControlStateValueOff, NSControlStateValueOn];
                view.setState(state[usize::from(*on)]);
            }
            view.sizeToFit();
        }
        // `is_like` keeps rows and views together.
        _ => {}
    }
    view.view().frame().size.height
}
