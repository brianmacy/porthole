//! The window that lists the Macs.

use std::cell::{Cell, RefCell};

use anyhow::{Context, Result};
use block2::RcBlock;
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAlert, NSAlertFirstButtonReturn, NSApplication, NSAutoresizingMaskOptions,
    NSButton, NSCellImagePosition, NSColor, NSFont, NSFontAttributeName, NSFontWeightMedium,
    NSFontWeightSemibold, NSForegroundColorAttributeName, NSLineBreakMode, NSMenu, NSMenuItem,
    NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSScrollView, NSTextAlignment,
    NSTextField, NSView, NSWindow, NSWindowDelegate,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableAttributedString, NSNotification, NSObject,
    NSObjectProtocol, NSString, ns_string,
};

use crate::{porthole, window::new_window};

const PICTURE: f64 = 120.0;
const TILE: CGSize = CGSize::new(168.0, 188.0);
const MARGIN: f64 = 20.0;
const HINT: f64 = 52.0;

/// One Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Comes back with the user's choice.
    pub id: String,
    /// What the user calls it.
    pub name: String,
    /// Its state in a few words.
    pub detail: String,
    /// Whether anybody is there.
    pub online: bool,
    /// Whether it can be forgotten.
    pub known: bool,
}

/// What the window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    /// At least one Mac.
    Items(Vec<Item>),
    /// Why there are none.
    Message {
        /// In a few words.
        title: String,
        /// What to do about it.
        text: String,
        /// A button that does it.
        button: Option<String>,
    },
}

/// What the user wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Connect to the Mac with this id.
    Connect(String),
    /// Forget the Mac with this id.
    Forget(String),
    /// The button of [`Contents::Message`].
    Act,
    /// The button of the hint at the bottom.
    FollowHint,
    /// The window was closed.
    Closed,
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

        #[unsafe(method(act:))]
        fn act(&self, _: &NSButton) {
            (self.ivars().handler)(Choice::Act);
        }

        #[unsafe(method(followHint:))]
        fn follow_hint(&self, _: &NSButton) {
            (self.ivars().handler)(Choice::FollowHint);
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
    /// Above the hint.
    body: Retained<NSView>,
    hint: RefCell<Option<Retained<NSView>>>,
    shown: RefCell<Option<Contents>>,
}

impl Devices {
    /// Opens the window with `size` in points. `handler` runs on the main thread.
    pub fn open(
        title: &str,
        size: (f64, f64),
        handler: impl Fn(Choice) + Send + 'static,
    ) -> Result<Self> {
        run_on_main(|main| {
            let parts = Parts::new(main, title, size, Box::new(handler))?;
            parts.window.center();
            parts.window.makeKeyAndOrderFront(None);
            NSApplication::sharedApplication(main).activate();
            Ok(Self(MainThreadBound::new(parts, main)))
        })
    }

    /// Replaces what the window shows.
    pub fn show(&self, contents: Contents) {
        run_on_main(|main| self.0.get(main).show(main, contents));
    }

    /// A line at the bottom with a button, or nothing.
    pub fn set_hint(&self, hint: Option<(&str, &str)>) {
        run_on_main(|main| self.0.get(main).set_hint(main, hint));
    }

    /// Opens it again after it was closed, or puts it in front.
    pub fn bring_back(&self) {
        run_on_main(|main| {
            self.0.get(main).window.makeKeyAndOrderFront(None);
            NSApplication::sharedApplication(main).activate();
        });
    }

    /// Tells the user something, or asks a question if there is an `action`. `answer` gets whether the user chose it.
    pub fn ask(
        &self,
        title: &str,
        text: &str,
        action: Option<&str>,
        answer: impl FnOnce(bool) + Send + 'static,
    ) {
        run_on_main(|main| {
            let window = &self.0.get(main).window;
            window.makeKeyAndOrderFront(None);
            let alert = NSAlert::new(main);
            alert.setMessageText(&NSString::from_str(title));
            alert.setInformativeText(&NSString::from_str(text));
            alert.addButtonWithTitle(&NSString::from_str(action.unwrap_or("OK")));
            if action.is_some() {
                alert.addButtonWithTitle(ns_string!("Cancel"));
            }
            let is_question = action.is_some();
            let answer = Cell::new(Some(answer));
            let done = RcBlock::new(move |button| {
                if let Some(answer) = answer.take() {
                    answer(is_question && button == NSAlertFirstButtonReturn);
                }
            });
            alert.beginSheetModalForWindow_completionHandler(window, Some(&done));
        });
    }

    /// What the window looks like, as a PNG. Needs no permission.
    pub fn picture(&self) -> Result<Vec<u8>> {
        run_on_main(|main| {
            let view = self.0.get(main).window.contentView();
            let view = view.context("the window has no contents")?;
            let bitmap = view.bitmapImageRepForCachingDisplayInRect(view.bounds());
            let bitmap = bitmap.context("no memory for the picture")?;
            view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &bitmap);
            porthole::png(&bitmap)
        })
    }
}

fn label(
    main: MainThreadMarker,
    text: &str,
    font: &NSFont,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), main);
    label.setFont(Some(font));
    label.setTextColor(Some(color));
    label
}

/// Two centered lines, the second one quieter.
fn caption(name: &str, detail: &str) -> Retained<NSAttributedString> {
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
        let values: [&AnyObject; 3] = [font, color, &style];
        let attributes = NSDictionary::from_slices(&keys, &values);
        // SAFETY: each value has the type that its key wants.
        unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(text), &attributes) }
    };
    // SAFETY: an immutable constant.
    let medium = NSFont::systemFontOfSize_weight(14.0, unsafe { NSFontWeightMedium });
    let both = NSMutableAttributedString::new();
    let name = format!("{name}\n");
    both.appendAttributedString(&line(&name, &medium, &NSColor::labelColor()));
    let small = NSFont::systemFontOfSize(12.0);
    both.appendAttributedString(&line(detail, &small, &NSColor::secondaryLabelColor()));
    Retained::into_super(both)
}

impl Parts {
    fn new(
        main: MainThreadMarker,
        title: &str,
        size: (f64, f64),
        handler: Box<dyn Fn(Choice)>,
    ) -> Result<Self> {
        let window = new_window(main, title, size);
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
            hint: RefCell::default(),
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
                title,
                text,
                button,
            } => self.message(main, title, text, button.as_deref()),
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

    fn item(&self, main: MainThreadMarker, tag: isize, item: &Item) -> Retained<NSButton> {
        let image = porthole::image(item.online, &item.id, PICTURE);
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
        button.setAttributedTitle(&caption(&item.name, &item.detail));
        let spoken = format!("{}, {}", item.name, item.detail);
        button.setAccessibilityLabel(Some(&NSString::from_str(&spoken)));
        button.setToolTip(Some(&NSString::from_str(&format!(
            "Connect to {}",
            item.name
        ))));
        if item.known {
            let menu = NSMenu::new(main);
            // SAFETY: the controller implements `forget:` for a menu item.
            let entry = unsafe {
                let entry = menu.addItemWithTitle_action_keyEquivalent(
                    ns_string!("Forget This Mac"),
                    Some(sel!(forget:)),
                    ns_string!(""),
                );
                entry.setTarget(Some(target));
                entry
            };
            entry.setTag(tag);
            // SAFETY: an ordinary menu, which the button keeps.
            unsafe { button.setMenu(Some(&menu)) };
        }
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
        // SAFETY: only called with `act:` and `followHint:`, which the controller implements.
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
        title: &str,
        text: &str,
        button: Option<&str>,
    ) -> Retained<NSView> {
        // SAFETY: an immutable constant.
        let heading = NSFont::systemFontOfSize_weight(17.0, unsafe { NSFontWeightSemibold });
        let title = label(main, title, &heading, &NSColor::labelColor());
        let body = NSFont::systemFontOfSize(13.0);
        let text = label(main, text, &body, &NSColor::secondaryLabelColor());
        let bounds = self.body.bounds();
        let width = (bounds.size.width - 2.0 * MARGIN).min(380.0);
        let mut parts: Vec<(Retained<NSView>, f64)> = Vec::new();
        for (label, gap) in [(title, 6.0), (text, 18.0)] {
            label.setAlignment(NSTextAlignment::Center);
            label.setPreferredMaxLayoutWidth(width);
            let height = label.sizeThatFits(CGSize::new(width, 1000.0)).height;
            label.setFrameSize(CGSize::new(width, height));
            parts.push((Retained::into_super(Retained::into_super(label)), gap));
        }
        if let Some(button) = button {
            let button = self.button(main, button, sel!(act:));
            parts.push((Retained::into_super(Retained::into_super(button)), 0.0));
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

    fn set_hint(&self, main: MainThreadMarker, hint: Option<(&str, &str)>) {
        let Some(all) = self.window.contentView() else {
            return;
        };
        if let Some(old) = self.hint.take() {
            old.removeFromSuperview();
        }
        let size = all.bounds().size;
        let space = if hint.is_some() { HINT } else { 0.0 };
        let above = CGSize::new(size.width, size.height - space);
        self.body
            .setFrame(CGRect::new(CGPoint::new(0.0, space), above));
        let Some((text, action)) = hint else {
            return;
        };
        let bar = CGRect::new(CGPoint::ZERO, CGSize::new(size.width, space));
        let bar = NSView::initWithFrame(NSView::alloc(main), bar);
        bar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        let button = self.button(main, action, sel!(followHint:));
        let taken = button.frame().size;
        let left = size.width - MARGIN - taken.width;
        button.setFrameOrigin(CGPoint::new(left, (space - taken.height) / 2.0));
        button.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        let small = NSFont::systemFontOfSize(12.0);
        let text = label(main, text, &small, &NSColor::secondaryLabelColor());
        let width = left - 2.0 * MARGIN;
        let height = text.sizeThatFits(CGSize::new(width, 100.0)).height;
        let corner = CGPoint::new(MARGIN, (space - height) / 2.0);
        text.setFrame(CGRect::new(corner, CGSize::new(width, height)));
        text.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        bar.addSubview(&text);
        bar.addSubview(&button);
        all.addSubview(&bar);
        self.hint.replace(Some(bar));
    }
}

fn both_ways() -> NSAutoresizingMaskOptions {
    NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable
}
