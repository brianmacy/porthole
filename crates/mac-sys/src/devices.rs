//! The window that lists the Macs.

use std::cell::{Cell, RefCell};

use anyhow::{Context, Result};
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAttributedStringAttachmentConveniences, NSAttributedStringNSStringDrawing,
    NSAutoresizingMaskOptions, NSButton, NSCellImagePosition, NSColor, NSFont, NSFontAttributeName,
    NSFontWeightMedium, NSFontWeightSemibold, NSForegroundColorAttributeName, NSImage, NSImageView,
    NSLineBreakMode, NSMenu, NSMenuItem, NSMutableParagraphStyle, NSParagraphStyleAttributeName,
    NSScrollView, NSTextAlignment, NSTextAttachment, NSTextField, NSView, NSWindow,
    NSWindowDelegate,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSAttributedString, NSCopying, NSDictionary, NSMutableAttributedString, NSNotification,
    NSObject, NSObjectProtocol, NSString, ns_string,
};

use crate::{
    porthole,
    window::{Answers, alert, label, new_window, picture, show_alert, to_front},
};

const PICTURE: f64 = 120.0;
/// The widest a message gets. It fits the narrowest window, as it keeps its width when the window changes.
const MESSAGE_WIDTH: f64 = 336.0;
/// Above a message: smaller than a Mac's, so that it is not taken for one.
const MESSAGE_PICTURE: f64 = 72.0;
const TILE: CGSize = CGSize::new(168.0, 188.0);
const MARGIN: f64 = 20.0;
/// Width of a field for text.
const FIELD: f64 = 230.0;
const PENCIL: f64 = 20.0;
/// Width of the light beside "Ready".
const LAMP: f64 = 9.0;

/// How it stands with a Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Its screen is in a window.
    Open,
    /// It is asked for its code, or the user compares it.
    Connecting,
    /// One click connects.
    Ready,
    /// The user has not compared its code yet.
    New,
    /// Nobody is there.
    Offline,
}

impl Standing {
    /// In a word, for the user.
    pub fn word(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Connecting => "Connecting…",
            Self::Ready => "Ready",
            Self::New => "New",
            Self::Offline => "Offline",
        }
    }
}

/// One Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Comes back with the user's choice.
    pub id: String,
    /// What the user calls it.
    pub name: String,
    /// What it calls itself, if the user has given it another name.
    pub real_name: Option<String>,
    /// How it stands with it.
    pub standing: Standing,
    /// Whether it can be restarted and forgotten.
    pub known: bool,
}

/// What the window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    /// At least one Mac.
    Items(Vec<Item>),
    /// Why there are none.
    Message {
        /// A porthole above the title: open if all is well, closed if something is in the way.
        porthole: Option<bool>,
        /// In a few words.
        title: String,
        /// What to do about it.
        text: String,
        /// Smaller, below: what went wrong in technical words, which the user can copy. May be empty.
        details: String,
        /// Buttons that do it, one below the other, with what comes back in [`Choice::Act`].
        buttons: Vec<(isize, String)>,
        /// Whether the first button is the usual answer: it is blue, and Return presses it.
        usual: bool,
    },
}

/// What the user wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Connect to the Mac with this id.
    Connect(String),
    /// Forget the Mac with this id.
    Forget(String),
    /// Restart the Mac with this id.
    Restart(String),
    /// Give the Mac with this id another name.
    Rename(String),
    /// They clicked a button of [`Contents::Message`].
    Act(isize),
    /// The window was closed.
    Closed,
    /// The window came to the front, also for an alert.
    Shown,
}

struct State {
    handler: Box<dyn Fn(Choice)>,
    /// What the tags of buttons and menu items count.
    ids: RefCell<Vec<String>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Controller does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Controller;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Controller {}

    // SAFETY: the signature matches NSWindowDelegate.
    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowWillClose:))]
        fn closing(&self, _: &NSNotification) {
            (self.ivars().handler)(Choice::Closed);
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn shown(&self, _: &NSNotification) {
            (self.ivars().handler)(Choice::Shown);
        }
    }

    impl Controller {
        #[unsafe(method(connect:))]
        fn connect(&self, sender: &NSButton) {
            self.choose(sender.tag(), Choice::Connect);
        }

        #[unsafe(method(forget:))]
        fn forget(&self, sender: &NSMenuItem) {
            self.choose(sender.tag(), Choice::Forget);
        }

        #[unsafe(method(restart:))]
        fn restart(&self, sender: &NSMenuItem) {
            self.choose(sender.tag(), Choice::Restart);
        }

        #[unsafe(method(rename:))]
        fn rename(&self, sender: &NSButton) {
            self.choose(sender.tag(), Choice::Rename);
        }

        #[unsafe(method(act:))]
        fn act(&self, sender: &NSButton) {
            (self.ivars().handler)(Choice::Act(sender.tag()));
        }

    }
);

impl Controller {
    fn choose(&self, tag: isize, choice: fn(String) -> Choice) {
        let id = usize::try_from(tag)
            .ok()
            .and_then(|tag| self.ivars().ids.borrow().get(tag).cloned());
        if let Some(id) = id {
            (self.ivars().handler)(choice(id));
        }
    }
}

define_class!(
    /// Arranges its subviews, which all have the same size, in centered rows.
    // SAFETY: NSView may be subclassed, and Rows does not implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<f64>]
    struct Rows;

    impl Rows {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: CGSize) {
            let items = self.subviews();
            let fitting = ((size.width - 2.0 * MARGIN) / TILE.width).floor().max(1.0) as usize;
            let columns = fitting.min(items.len().max(1));
            let rows = items.len().div_ceil(columns);
            let needed = rows as f64 * TILE.height + 2.0 * MARGIN;
            let height = needed.max(self.ivars().get());
            // SAFETY: the superclass implements this method.
            let () = unsafe {
                msg_send![super(self), setFrameSize: CGSize::new(size.width, height)]
            };
            let left = (size.width - columns as f64 * TILE.width) / 2.0;
            let top = (height - rows as f64 * TILE.height) / 2.0;
            for (i, item) in items.iter().enumerate() {
                let (row, column) = ((i / columns) as f64, (i % columns) as f64);
                let corner = CGPoint::new(left + column * TILE.width, top + row * TILE.height);
                item.setFrame(CGRect::new(corner, TILE));
            }
        }
    }
);

/// The window, usable from any thread except the main one.
pub struct Devices(MainThreadBound<Parts>);

struct Parts {
    window: Retained<NSWindow>,
    controller: Retained<Controller>,
    body: Retained<NSView>,
    shown: RefCell<Option<Contents>>,
}

impl Devices {
    /// Makes the window with `size` in points, hidden until [`Self::bring_back`]. `handler` runs on the main thread.
    pub fn open(
        title: &str,
        size: (f64, f64),
        handler: impl Fn(Choice) + Send + 'static,
    ) -> Result<Self> {
        run_on_main(|main| {
            let parts = Parts::new(main, title, size, Box::new(handler))?;
            parts.window.center();
            Ok(Self(MainThreadBound::new(parts, main)))
        })
    }

    /// Replaces what the window shows.
    pub fn show(&self, contents: Contents) {
        run_on_main(|main| self.0.get(main).show(main, contents));
    }

    /// Opens it again after it was closed, or puts it in front.
    pub fn bring_back(&self) {
        run_on_main(|main| to_front(main, &self.0.get(main).window));
    }

    /// Tells the user something, or asks a question. `answer` gets whether the user chose the first of two buttons.
    pub fn ask(
        &self,
        title: &str,
        text: &str,
        answers: Answers<'_>,
        answer: impl FnOnce(bool) + Send + 'static,
    ) {
        run_on_main(|main| {
            let is_question = answers != Answers::Ok;
            let alert = alert(main, title, text, answers);
            let window = &self.0.get(main).window;
            show_alert(&alert, window, move |first| answer(is_question && first));
        });
    }

    /// Asks for one line of text, which is `value` at first. `answer` gets it only if the user chose the first button.
    pub fn ask_text(
        &self,
        title: &str,
        text: &str,
        (yes, no): (&str, &str),
        value: &str,
        answer: impl FnOnce(String) + Send + 'static,
    ) {
        run_on_main(|main| {
            let alert = alert(main, title, text, Answers::Usual(yes, no));
            let field = NSTextField::textFieldWithString(&NSString::from_str(value), main);
            field.setFrameSize(CGSize::new(FIELD, field.fittingSize().height));
            alert.setAccessoryView(Some(&field));
            alert.window().setInitialFirstResponder(Some(&field));
            let window = &self.0.get(main).window;
            show_alert(&alert, window, move |first| {
                if first {
                    answer(field.stringValue().to_string());
                }
            });
        });
    }

    /// What the window looks like, as a PNG. Needs no permission.
    pub fn picture(&self) -> Result<Vec<u8>> {
        run_on_main(|main| picture(&self.0.get(main).window))
    }
}

/// Centered lines, all but the first one quieter, with a light before the line `lit`. Leaves room for the pencil next to the first one, and says how big that
/// one is.
fn caption(
    name: &str,
    details: &[&str],
    lit: Option<usize>,
) -> (Retained<NSAttributedString>, CGSize) {
    let style = NSMutableParagraphStyle::new();
    style.setAlignment(NSTextAlignment::Center);
    style.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    style.setParagraphSpacing(1.0);
    let line = |text: &str, font: &NSFont, color: &NSColor| {
        // SAFETY: immutable constants.
        let keys = unsafe {
            [
                NSFontAttributeName,
                NSForegroundColorAttributeName,
                NSParagraphStyleAttributeName,
            ]
        };
        // The style changes between the lines.
        let style = style.copy();
        let values: [&AnyObject; 3] = [font, color, &style];
        let attributes = NSDictionary::from_slices(&keys, &values);
        // SAFETY: each value has the type that its key wants.
        unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(text), &attributes) }
    };
    // SAFETY: an immutable constant.
    let medium = NSFont::systemFontOfSize_weight(14.0, unsafe { NSFontWeightMedium });
    let both = NSMutableAttributedString::new();
    // On both sides, so that the name stays in the middle.
    style.setFirstLineHeadIndent(PENCIL);
    style.setTailIndent(-PENCIL);
    let name = line(&format!("{name}\n"), &medium, &NSColor::labelColor());
    both.appendAttributedString(&name);
    let size = CGSize::new(name.size().width, medium.ascender() - medium.descender());
    style.setFirstLineHeadIndent(0.0);
    style.setTailIndent(0.0);
    let small = NSFont::systemFontOfSize(12.0);
    let quiet = NSColor::secondaryLabelColor();
    for (number, detail) in details.iter().enumerate() {
        if number > 0 {
            both.appendAttributedString(&line("\n", &small, &quiet));
        }
        if lit == Some(number) {
            // The paragraph's style comes from its first character, so that one is not the light.
            both.appendAttributedString(&line("\u{200b}", &small, &quiet));
            both.appendAttributedString(&lamp(&small));
            both.appendAttributedString(&line(" ", &small, &quiet));
        }
        both.appendAttributedString(&line(detail, &small, &quiet));
    }
    (Retained::into_super(both), size)
}

/// A light as high as the small letters of `font`.
fn lamp(font: &NSFont) -> Retained<NSAttributedString> {
    let attachment = NSTextAttachment::new();
    attachment.setImage(Some(&porthole::lamp(LAMP)));
    let up = (font.capHeight() - LAMP) / 2.0;
    attachment.setBounds(CGRect::new(CGPoint::new(0.0, up), CGSize::new(LAMP, LAMP)));
    NSAttributedString::attributedStringWithAttachment(&attachment)
}

impl Parts {
    fn new(
        main: MainThreadMarker,
        title: &str,
        size: (f64, f64),
        handler: Box<dyn Fn(Choice)>,
    ) -> Result<Self> {
        let window = new_window(main, title, size);
        window.setAutorecalculatesKeyViewLoop(true);
        window.setContentMinSize(CGSize::new(TILE.width * 2.0 + 2.0 * MARGIN, 320.0));
        let controller = Controller::alloc(main).set_ivars(State {
            handler,
            ids: RefCell::default(),
        });
        // SAFETY: plain NSObject init on a freshly allocated object.
        let controller: Retained<Controller> = unsafe { msg_send![super(controller), init] };
        window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        let all = window.contentView().context("the window has no contents")?;
        let body = NSView::initWithFrame(NSView::alloc(main), all.bounds());
        body.setAutoresizingMask(both_ways());
        all.addSubview(&body);
        Ok(Self {
            window,
            controller,
            body,
            shown: RefCell::default(),
        })
    }

    fn show(&self, main: MainThreadMarker, contents: Contents) {
        if self.shown.borrow().as_ref() == Some(&contents) {
            return;
        }
        for old in &self.body.subviews() {
            old.removeFromSuperview();
        }
        let view = match &contents {
            Contents::Items(items) => self.items(main, items),
            Contents::Message {
                porthole,
                title,
                text,
                details,
                buttons,
                usual,
            } => self.message(main, *porthole, (title, text, details), buttons, *usual),
        };
        self.body.addSubview(&view);
        self.shown.replace(Some(contents));
    }

    fn items(&self, main: MainThreadMarker, items: &[Item]) -> Retained<NSView> {
        let ids = items.iter().map(|item| item.id.clone()).collect();
        self.controller.ivars().ids.replace(ids);
        let bounds = self.body.bounds();
        let rows = Rows::alloc(main).set_ivars(Cell::new(bounds.size.height));
        // SAFETY: plain NSView init on a freshly allocated view.
        let rows: Retained<Rows> = unsafe { msg_send![super(rows), initWithFrame: bounds] };
        for (tag, item) in items.iter().enumerate() {
            rows.addSubview(&self.item(main, tag as isize, item));
        }
        rows.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        // Arranges the new subviews.
        rows.setFrameSize(bounds.size);
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(main), bounds);
        scroll.setAutoresizingMask(both_ways());
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDrawsBackground(false);
        scroll.setDocumentView(Some(&rows));
        Retained::into_super(scroll)
    }

    fn item(&self, main: MainThreadMarker, tag: isize, item: &Item) -> Retained<NSView> {
        let image = porthole::image(item.standing != Standing::Offline, &item.id, PICTURE);
        let target: &AnyObject = &self.controller;
        // SAFETY: the controller implements `connect:` for a button, and lives as long as the window.
        let button = unsafe {
            NSButton::buttonWithImage_target_action(
                &image,
                Some(target),
                Some(sel!(connect:)),
                main,
            )
        };
        button.setTag(tag);
        button.setBordered(false);
        button.setImagePosition(NSCellImagePosition::ImageAbove);
        let details = [item.real_name.as_deref(), Some(item.standing.word())];
        let details = details.into_iter().flatten().collect::<Vec<_>>();
        let lit = (item.standing == Standing::Ready).then(|| details.len() - 1);
        // All names at the same height.
        let blank = item.real_name.is_none().then_some(" ");
        let lines: Vec<_> = details.iter().copied().chain(blank).collect();
        let (text, name) = caption(&item.name, &lines, lit);
        button.setAttributedTitle(&text);
        let spoken = format!("{}, {}", item.name, details.join(", "));
        button.setAccessibilityLabel(Some(&NSString::from_str(&spoken)));
        button.setToolTip(Some(&NSString::from_str(&format!(
            "Connect to {}",
            item.name
        ))));
        if item.known {
            let menu = NSMenu::new(main);
            for (title, action) in [
                (ns_string!("Restart…"), sel!(restart:)),
                (ns_string!("Forget Its Code"), sel!(forget:)),
            ] {
                // SAFETY: the controller implements both actions for a menu item.
                let entry = unsafe {
                    let entry = menu.addItemWithTitle_action_keyEquivalent(
                        title,
                        Some(action),
                        ns_string!(""),
                    );
                    entry.setTarget(Some(target));
                    entry
                };
                entry.setTag(tag);
            }
            // SAFETY: an ordinary menu, which the button keeps.
            unsafe { button.setMenu(Some(&menu)) };
        }
        let tile = CGRect::new(CGPoint::ZERO, TILE);
        let pencil = self.pencil(main, tag, &item.name);
        let tile = NSView::initWithFrame(NSView::alloc(main), tile);
        tile.addSubview(&button);
        tile.addSubview(&pencil);
        button.setFrame(tile.bounds());
        // Right after the name. The button counts from the top, and its neighbour from the bottom.
        if let Some(cell) = button.cell() {
            let text = cell.titleRectForBounds(button.bounds());
            let width = name.width.min(text.size.width - 2.0 * PENCIL);
            let corner = CGPoint::new(
                (TILE.width + width) / 2.0,
                TILE.height - text.origin.y - (name.height + PENCIL) / 2.0,
            );
            pencil.setFrame(CGRect::new(corner, CGSize::new(PENCIL, PENCIL)));
        }
        tile
    }

    /// Changes the name of a Mac.
    fn pencil(&self, main: MainThreadMarker, tag: isize, name: &str) -> Retained<NSButton> {
        let title = NSString::from_str(&format!("Rename {name}"));
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("pencil"),
            Some(&title),
        );
        let target: &AnyObject = &self.controller;
        // SAFETY: the controller implements `rename:` for a button, and lives as long as the window.
        let button = unsafe {
            NSButton::buttonWithImage_target_action(
                &image.unwrap_or_default(),
                Some(target),
                Some(sel!(rename:)),
                main,
            )
        };
        button.setTag(tag);
        button.setBordered(false);
        button.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        button.setToolTip(Some(&title));
        button.setAccessibilityLabel(Some(&title));
        button
    }

    /// A button that calls `action` of the controller.
    fn button(
        &self,
        main: MainThreadMarker,
        title: &str,
        action: objc2::runtime::Sel,
    ) -> Retained<NSButton> {
        let target: &AnyObject = &self.controller;
        let title = NSString::from_str(title);
        // SAFETY: only called with `act:`, which the controller implements.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(&title, Some(target), Some(action), main)
        };
        button.sizeToFit();
        button
    }

    /// In the middle of the window.
    fn message(
        &self,
        main: MainThreadMarker,
        porthole: Option<bool>,
        (title, text, details): (&str, &str, &str),
        buttons: &[(isize, String)],
        usual: bool,
    ) -> Retained<NSView> {
        let bounds = self.body.bounds();
        let width = (bounds.size.width - 2.0 * MARGIN).min(MESSAGE_WIDTH);
        let mut parts: Vec<(Retained<NSView>, f64)> = Vec::new();
        if let Some(open) = porthole {
            let image = porthole::image(open, "message", MESSAGE_PICTURE);
            let view = NSImageView::imageViewWithImage(&image, main);
            view.setFrameSize(CGSize::new(MESSAGE_PICTURE, MESSAGE_PICTURE));
            // The title says it all.
            view.setAccessibilityElement(false);
            parts.push((Retained::into_super(Retained::into_super(view)), 16.0));
        }
        // SAFETY: an immutable constant.
        let heading = NSFont::systemFontOfSize_weight(17.0, unsafe { NSFontWeightSemibold });
        let secondary = NSColor::secondaryLabelColor();
        let mut labels = vec![
            (label(main, title, &heading, &NSColor::labelColor()), 6.0),
            (
                label(main, text, &NSFont::systemFontOfSize(13.0), &secondary),
                10.0,
            ),
        ];
        if !details.is_empty() {
            let small = label(main, details, &NSFont::systemFontOfSize(11.0), &secondary);
            small.setSelectable(true);
            labels.push((small, 10.0));
        }
        if let Some(last) = labels.last_mut() {
            last.1 = 20.0;
        }
        for (label, gap) in labels {
            label.setAlignment(NSTextAlignment::Center);
            label.setPreferredMaxLayoutWidth(width);
            let height = label.sizeThatFits(CGSize::new(width, 1000.0)).height;
            label.setFrameSize(CGSize::new(width, height));
            parts.push((Retained::into_super(Retained::into_super(label)), gap));
        }
        for (i, (id, title)) in buttons.iter().enumerate() {
            let button = self.button(main, title, sel!(act:));
            button.setTag(*id);
            if usual && i == 0 {
                button.setKeyEquivalent(ns_string!("\r"));
                button.sizeToFit();
            }
            parts.push((Retained::into_super(Retained::into_super(button)), 8.0));
        }
        let height: f64 = parts
            .iter()
            .map(|(view, gap)| view.frame().size.height + gap)
            .sum();
        let corner = CGPoint::new(
            (bounds.size.width - width) / 2.0,
            (bounds.size.height - height) / 2.0,
        );
        let block = CGRect::new(corner, CGSize::new(width, height));
        let block = NSView::initWithFrame(NSView::alloc(main), block);
        let mut top = height;
        for (view, gap) in &parts {
            let size = view.frame().size;
            top -= size.height;
            view.setFrameOrigin(CGPoint::new((width - size.width) / 2.0, top));
            top -= gap;
            block.addSubview(view);
        }
        block.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin
                | NSAutoresizingMaskOptions::ViewMaxXMargin
                | NSAutoresizingMaskOptions::ViewMinYMargin
                | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        block
    }
}

fn both_ways() -> NSAutoresizingMaskOptions {
    NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable
}
