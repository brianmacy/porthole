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
    NSAutoresizingMaskOptions, NSButton, NSCellImagePosition, NSColor, NSControlSize, NSFont,
    NSFontAttributeName, NSFontWeightSemibold, NSForegroundColorAttributeName, NSImage,
    NSImageView, NSLineBreakMode, NSMenu, NSMenuItem, NSMutableParagraphStyle,
    NSParagraphStyleAttributeName, NSProgressIndicator, NSProgressIndicatorStyle, NSScrollView,
    NSStringDrawing, NSTextAlignment, NSTextAttachment, NSTextField, NSView, NSWindow,
    NSWindowDelegate,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSAttributedString, NSCopying, NSDictionary, NSMutableAttributedString, NSNotification,
    NSObject, NSObjectProtocol, NSRange, NSString, ns_string,
};

use crate::{
    porthole::{self, View},
    window::{Question, alert, ask, copy_text, label, new_window, picture, show_alert, to_front},
};

const PICTURE: f64 = 120.0;
/// The widest a message gets. It fits the narrowest window, as it keeps its width when the window changes.
const MESSAGE_WIDTH: f64 = 336.0;
/// Above a message: smaller than a Mac's, so that it is not taken for one.
const MESSAGE_PICTURE: f64 = 96.0;
/// The picture of the only Mac, the words beside it, and the space between.
const ONLY_PICTURE: f64 = 200.0;
const ONLY_WORDS: f64 = 200.0;
const ONLY_GAP: f64 = 32.0;
const TILE: CGSize = CGSize::new(168.0, 192.0);
const MARGIN: f64 = 20.0;
/// Width of a field for text.
const FIELD: f64 = 230.0;
/// Width and height of the button with a Mac's menu.
const MORE: f64 = 20.0;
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

    fn view(self) -> View {
        match self {
            Self::Open | Self::Ready => View::Sun,
            Self::Connecting | Self::New => View::Sea,
            Self::Offline => View::Cover,
        }
    }

    /// What a click does.
    fn action(self) -> &'static str {
        match self {
            Self::Open => "Show Window",
            // A question comes first.
            Self::New => "Connect…",
            Self::Connecting | Self::Ready | Self::Offline => "Connect",
        }
    }

    /// What to expect, where there is room for it.
    fn sentence(self) -> &'static str {
        match self {
            Self::Open | Self::Connecting => "",
            Self::Ready => "Its screen opens in a window.",
            Self::New => "You compare its code once. After that it is ready.",
            Self::Offline => "It is off, asleep or without internet.",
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
    /// At least one Mac. A single one gets the whole window.
    Items(Vec<Item>),
    /// Why there are none.
    Message {
        /// A porthole above the title: open if all is well, closed if something is in the way.
        porthole: Option<bool>,
        /// In a few words.
        title: String,
        /// What to do about it.
        text: String,
        /// What went wrong in technical words, for a button that copies it. May be empty.
        details: String,
        /// Buttons that do it, side by side, with what comes back in [`Choice::Act`].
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
    /// What Copy Details copies.
    details: RefCell<String>,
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
        fn connect(&self, sender: &AnyObject) {
            // SAFETY: a button or a menu item, and both have a tag.
            let tag = unsafe { msg_send![sender, tag] };
            self.choose(tag, Choice::Connect);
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
        fn rename(&self, sender: &NSMenuItem) {
            self.choose(sender.tag(), Choice::Rename);
        }

        /// Opens the menu of a button below it.
        #[unsafe(method(more:))]
        fn more(&self, sender: &NSButton) {
            if let Some(menu) = sender.menu() {
                let below = CGPoint::new(0.0, sender.bounds().size.height + 4.0);
                menu.popUpMenuPositioningItem_atLocation_inView(None, below, Some(sender));
            }
        }

        #[unsafe(method(copyDetails:))]
        fn copy_details(&self, _: &NSButton) {
            copy_text(&self.ivars().details.borrow());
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

    /// Tells the user something, or asks a question. `answer` gets whether the user chose the first of two answers.
    pub fn ask(&self, question: Question<'_>, answer: impl FnOnce(bool) + Send + 'static) {
        run_on_main(|main| ask(main, &self.0.get(main).window, &question, answer));
    }

    /// Asks for one line of text, which is `value` at first. `answer` gets it only if the user chose the first button.
    pub fn ask_text(
        &self,
        question: Question<'_>,
        value: &str,
        answer: impl FnOnce(String) + Send + 'static,
    ) {
        run_on_main(|main| {
            let alert = alert(main, &question);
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

    /// What the window looks like, or the question on it, as a PNG. Needs no permission.
    pub fn picture(&self) -> Result<Vec<u8>> {
        run_on_main(|main| {
            let window = &self.0.get(main).window;
            picture(window.attachedSheet().as_deref().unwrap_or(window))
        })
    }

    /// Takes a question away as if the user had not answered yes.
    pub fn dismiss(&self) {
        run_on_main(|main| {
            let window = &self.0.get(main).window;
            if let Some(sheet) = window.attachedSheet() {
                window.endSheet(&sheet);
            }
        });
    }
}

/// The lines below a picture: the name, how it stands with it, and its real name. Leaves room for the menu's button next to
/// the name, and says how big the name is.
fn caption(item: &Item) -> (Retained<NSAttributedString>, CGSize) {
    let style = NSMutableParagraphStyle::new();
    style.setAlignment(NSTextAlignment::Center);
    // Names often differ only at the end.
    style.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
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
    let bold = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold });
    let text = NSMutableAttributedString::new();
    // On both sides, so that the name stays in the middle.
    style.setFirstLineHeadIndent(MORE);
    style.setTailIndent(-MORE);
    let name = line(&format!("{}\n", item.name), &bold, &NSColor::labelColor());
    text.appendAttributedString(&name);
    let size = CGSize::new(name.size().width, bold.ascender() - bold.descender());
    style.setFirstLineHeadIndent(0.0);
    style.setTailIndent(0.0);
    let (normal, ink) = (NSFont::systemFontOfSize(12.0), NSColor::labelColor());
    if item.standing == Standing::Ready {
        // The paragraph's style comes from its first character, so that one is not the light.
        text.appendAttributedString(&line("\u{200b}", &normal, &ink));
        text.appendAttributedString(&lamp(&normal));
        text.appendAttributedString(&line(" ", &normal, &ink));
    }
    text.appendAttributedString(&line(item.standing.word(), &normal, &ink));
    // All names at the same height.
    let real_name = format!("\n{}", item.real_name.as_deref().unwrap_or(" "));
    let small = NSFont::systemFontOfSize(11.0);
    text.appendAttributedString(&line(&real_name, &small, &NSColor::secondaryLabelColor()));
    (Retained::into_super(text), size)
}

/// A light as high as the small letters of `font`.
fn lamp(font: &NSFont) -> Retained<NSAttributedString> {
    let attachment = NSTextAttachment::new();
    attachment.setImage(Some(&porthole::lamp(LAMP, true)));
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
        window.setContentMinSize(CGSize::new(
            ONLY_PICTURE + ONLY_GAP + ONLY_WORDS + 2.0 * MARGIN,
            320.0,
        ));
        let controller = Controller::alloc(main).set_ivars(State {
            handler,
            ids: RefCell::default(),
            details: RefCell::default(),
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
            Contents::Items(items) => {
                let ids = items.iter().map(|item| item.id.clone()).collect();
                self.controller.ivars().ids.replace(ids);
                match &items[..] {
                    [only] => self.only(main, only),
                    items => self.items(main, items),
                }
            }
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

    /// A picture that connects.
    fn picture(
        &self,
        main: MainThreadMarker,
        tag: isize,
        item: &Item,
        side: f64,
    ) -> Retained<NSButton> {
        let open = item.standing == Standing::Open;
        let image = porthole::image(item.standing.view(), open, &item.id, side);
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
        let verb = item.standing.action().trim_end_matches('…');
        let tip = match item.standing {
            Standing::Open => format!("{verb} of {}", item.name),
            _ => format!("{verb} to {}", item.name),
        };
        button.setToolTip(Some(&NSString::from_str(&tip)));
        let menu = self.menu(main, tag, item);
        // SAFETY: an ordinary menu, which the button keeps.
        unsafe { button.setMenu(Some(&menu)) };
        button
    }

    fn item(&self, main: MainThreadMarker, tag: isize, item: &Item) -> Retained<NSView> {
        let button = self.picture(main, tag, item, PICTURE);
        button.setImagePosition(NSCellImagePosition::ImageAbove);
        let (text, name) = caption(item);
        button.setAttributedTitle(&text);
        let words = [
            Some(item.name.as_str()),
            Some(item.standing.word()),
            item.real_name.as_deref(),
        ];
        let spoken: Vec<_> = words.into_iter().flatten().collect();
        button.setAccessibilityLabel(Some(&NSString::from_str(&spoken.join(", "))));
        let tile = CGRect::new(CGPoint::ZERO, TILE);
        let more = self.more(main, tag, item);
        let tile = NSView::initWithFrame(NSView::alloc(main), tile);
        tile.addSubview(&button);
        tile.addSubview(&more);
        button.setFrame(tile.bounds());
        // Right after the name. The button counts from the top, and its neighbours from the bottom.
        if let Some(cell) = button.cell() {
            let text = cell.titleRectForBounds(button.bounds());
            let width = name.width.min(text.size.width - 2.0 * MORE);
            let middle = TILE.height - text.origin.y - name.height / 2.0;
            let corner = CGPoint::new((TILE.width + width) / 2.0, middle - MORE / 2.0);
            more.setFrame(CGRect::new(corner, CGSize::new(MORE, MORE)));
            if item.standing == Standing::Connecting {
                let spinner = spinner(main);
                let word = NSString::from_str(item.standing.word());
                // SAFETY: no attributes, so none has a wrong type.
                let word = unsafe { word.sizeWithAttributes(None) }.width;
                let size = spinner.frame().size;
                let left = (TILE.width - word) / 2.0 - size.width - 5.0;
                let below = middle - name.height - 1.0 - size.height / 2.0;
                spinner.setFrameOrigin(CGPoint::new(left, below));
                tile.addSubview(&spinner);
            }
        }
        tile
    }

    /// The only Mac: a big picture, and beside it what a click does.
    fn only(&self, main: MainThreadMarker, item: &Item) -> Retained<NSView> {
        let picture = self.picture(main, 0, item, ONLY_PICTURE);
        picture.setFrame(CGRect::new(
            CGPoint::ZERO,
            CGSize::new(ONLY_PICTURE, ONLY_PICTURE),
        ));
        // The button beside it does the same, so keys skip the picture. VoiceOver still finds it.
        let spoken = format!("{}, {}", item.name, item.standing.word());
        picture.setAccessibilityLabel(Some(&NSString::from_str(&spoken)));
        picture.setRefusesFirstResponder(true);
        // SAFETY: an immutable constant.
        let bold = NSFont::systemFontOfSize_weight(22.0, unsafe { NSFontWeightSemibold });
        let (ink, quiet) = (NSColor::labelColor(), NSColor::secondaryLabelColor());
        let (normal, small) = (
            NSFont::systemFontOfSize(13.0),
            NSFont::systemFontOfSize(11.0),
        );
        let name = label(main, &item.name, &bold, &ink);
        let state = label(main, item.standing.word(), &normal, &ink);
        if item.standing == Standing::Ready {
            let text = NSMutableAttributedString::new();
            text.appendAttributedString(&lamp(&normal));
            let word = NSAttributedString::from_nsstring(&NSString::from_str(" Ready"));
            text.appendAttributedString(&word);
            let all = NSRange::new(0, text.length());
            // SAFETY: a font and a color under their keys, for the whole text.
            unsafe {
                text.addAttribute_value_range(NSFontAttributeName, &normal, all);
                text.addAttribute_value_range(NSForegroundColorAttributeName, &ink, all);
            }
            state.setAttributedStringValue(&text);
            state.setAccessibilityLabel(Some(&NSString::from_str(item.standing.word())));
        }
        let mut lines = vec![(name, 4.0), (state, 2.0)];
        if let Some(real_name) = &item.real_name {
            lines.push((label(main, real_name, &small, &quiet), 2.0));
        }
        let sentence = item.standing.sentence();
        if !sentence.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.1 = 10.0;
            }
            lines.push((label(main, sentence, &normal, &quiet), 2.0));
        }
        let connect = self.button(main, item.standing.action(), sel!(connect:));
        connect.setTag(0);
        // Nobody answers there, so that one is not the usual thing to do.
        if item.standing != Standing::Offline {
            connect.setKeyEquivalent(ns_string!("\r"));
        }
        connect.setEnabled(item.standing != Standing::Connecting);
        connect.sizeToFit();
        let more = self.more(main, 0, item);
        let mut height = 14.0 + connect.frame().size.height;
        for (line, gap) in &lines {
            line.setPreferredMaxLayoutWidth(ONLY_WORDS);
            let high = line.sizeThatFits(CGSize::new(ONLY_WORDS, 1000.0)).height;
            line.setFrameSize(CGSize::new(ONLY_WORDS, high));
            height += high + gap;
        }
        let size = CGSize::new(
            ONLY_PICTURE + ONLY_GAP + ONLY_WORDS,
            ONLY_PICTURE.max(height),
        );
        let block = self.in_the_middle(main, size);
        picture.setFrameOrigin(CGPoint::new(0.0, (size.height - ONLY_PICTURE) / 2.0));
        block.addSubview(&picture);
        let left = ONLY_PICTURE + ONLY_GAP;
        let mut top = (size.height + height) / 2.0;
        for (number, (line, gap)) in lines.iter().enumerate() {
            top -= line.frame().size.height;
            line.setFrameOrigin(CGPoint::new(left, top));
            block.addSubview(line);
            if number == 1 && item.standing == Standing::Connecting {
                let spinner = spinner(main);
                // SAFETY: no attributes, so none has a wrong type.
                let word = line.attributedStringValue().size().width;
                let lift = (line.frame().size.height - spinner.frame().size.height) / 2.0;
                spinner.setFrameOrigin(CGPoint::new(left + word + 10.0, top + lift));
                block.addSubview(&spinner);
            }
            top -= gap;
        }
        let button = connect.frame().size;
        top -= 14.0 + button.height;
        // The bezel of a button is a little inside its frame.
        connect.setFrameOrigin(CGPoint::new(left, top));
        block.addSubview(&connect);
        more.setFrame(CGRect::new(
            CGPoint::new(
                left + button.width + 8.0,
                top + (button.height - MORE) / 2.0,
            ),
            CGSize::new(MORE, MORE),
        ));
        block.addSubview(&more);
        block
    }

    /// What can be done with a Mac: for the button beside its name, and for a right-click.
    fn menu(&self, main: MainThreadMarker, tag: isize, item: &Item) -> Retained<NSMenu> {
        let menu = NSMenu::new(main);
        let add = |title: &str, action| {
            // SAFETY: the controller implements all of these actions for a menu item, and lives as long as the window.
            let entry = unsafe {
                let title = NSString::from_str(title);
                let entry = menu.addItemWithTitle_action_keyEquivalent(
                    &title,
                    Some(action),
                    ns_string!(""),
                );
                entry.setTarget(Some(&self.controller));
                entry
            };
            entry.setTag(tag);
        };
        add(item.standing.action(), sel!(connect:));
        add("Rename…", sel!(rename:));
        if item.known {
            menu.addItem(&NSMenuItem::separatorItem(main));
            add("Restart…", sel!(restart:));
            add("Forget Its Code…", sel!(forget:));
        }
        menu
    }

    /// A button that opens the Mac's menu.
    fn more(&self, main: MainThreadMarker, tag: isize, item: &Item) -> Retained<NSButton> {
        let title = NSString::from_str(&format!("More for {}", item.name));
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            ns_string!("ellipsis.circle"),
            Some(&title),
        );
        let target: &AnyObject = &self.controller;
        // SAFETY: the controller implements `more:` for a button, and lives as long as the window.
        let button = unsafe {
            NSButton::buttonWithImage_target_action(
                &image.unwrap_or_default(),
                Some(target),
                Some(sel!(more:)),
                main,
            )
        };
        button.setBordered(false);
        button.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        button.setToolTip(Some(&title));
        button.setAccessibilityLabel(Some(&title));
        let menu = self.menu(main, tag, item);
        // SAFETY: an ordinary menu, which the button keeps.
        unsafe { button.setMenu(Some(&menu)) };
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
        // SAFETY: only called with actions that the controller implements for a button.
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
        let mut parts: Vec<(Retained<NSView>, f64)> = Vec::new();
        if let Some(open) = porthole {
            let view = if open { View::Sun } else { View::Cover };
            let image = porthole::image(view, false, "message", MESSAGE_PICTURE);
            let view = NSImageView::imageViewWithImage(&image, main);
            view.setFrameSize(CGSize::new(MESSAGE_PICTURE, MESSAGE_PICTURE));
            // The title says it all.
            view.setAccessibilityElement(false);
            parts.push((Retained::into_super(Retained::into_super(view)), 16.0));
        }
        // SAFETY: an immutable constant.
        let heading = NSFont::systemFontOfSize_weight(17.0, unsafe { NSFontWeightSemibold });
        let normal = NSFont::systemFontOfSize(13.0);
        let quiet = NSColor::secondaryLabelColor();
        for (label, gap) in [
            (label(main, title, &heading, &NSColor::labelColor()), 6.0),
            (label(main, text, &normal, &quiet), 20.0),
        ] {
            label.setAlignment(NSTextAlignment::Center);
            label.setPreferredMaxLayoutWidth(MESSAGE_WIDTH);
            let height = label
                .sizeThatFits(CGSize::new(MESSAGE_WIDTH, 1000.0))
                .height;
            label.setFrameSize(CGSize::new(MESSAGE_WIDTH, height));
            parts.push((Retained::into_super(Retained::into_super(label)), gap));
        }
        let mut row = Vec::new();
        if !details.is_empty() {
            self.controller.ivars().details.replace(details.to_owned());
            row.push(self.button(main, "Copy Details", sel!(copyDetails:)));
        }
        for (i, (id, title)) in buttons.iter().enumerate() {
            let button = self.button(main, title, sel!(act:));
            button.setTag(*id);
            if usual && i == 0 {
                button.setKeyEquivalent(ns_string!("\r"));
                button.sizeToFit();
            }
            row.push(button);
        }
        if !row.is_empty() {
            parts.push((side_by_side(main, &row), 0.0));
        }
        let widths = parts.iter().map(|(view, _)| view.frame().size.width);
        let width = widths.fold(0.0, f64::max);
        let height = parts
            .iter()
            .map(|(view, gap)| view.frame().size.height + gap)
            .sum();
        let block = self.in_the_middle(main, CGSize::new(width, height));
        let mut top = height;
        for (view, gap) in &parts {
            let size = view.frame().size;
            top -= size.height;
            view.setFrameOrigin(CGPoint::new((width - size.width) / 2.0, top));
            top -= gap;
            block.addSubview(view);
        }
        block
    }

    /// An empty view of this size that stays in the middle of the window.
    fn in_the_middle(&self, main: MainThreadMarker, size: CGSize) -> Retained<NSView> {
        let window = self.body.bounds().size;
        let corner = CGPoint::new(
            ((window.width - size.width) / 2.0).round(),
            ((window.height - size.height) / 2.0).round(),
        );
        let block = NSView::initWithFrame(NSView::alloc(main), CGRect::new(corner, size));
        block.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinXMargin
                | NSAutoresizingMaskOptions::ViewMaxXMargin
                | NSAutoresizingMaskOptions::ViewMinYMargin
                | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        block
    }
}

/// A view with these buttons in a row.
fn side_by_side(main: MainThreadMarker, buttons: &[Retained<NSButton>]) -> Retained<NSView> {
    let row = NSView::new(main);
    let (mut right, mut height) = (0.0, 0.0_f64);
    for button in buttons {
        let size = button.frame().size;
        button.setFrameOrigin(CGPoint::new(right, 0.0));
        row.addSubview(button);
        right += size.width + 8.0;
        height = height.max(size.height);
    }
    row.setFrameSize(CGSize::new(right - 8.0, height));
    row
}

/// A small one that turns. The words beside it say what goes on.
fn spinner(main: MainThreadMarker) -> Retained<NSProgressIndicator> {
    let spinner = NSProgressIndicator::new(main);
    spinner.setStyle(NSProgressIndicatorStyle::Spinning);
    spinner.setControlSize(NSControlSize::Mini);
    spinner.sizeToFit();
    spinner.setAccessibilityElement(false);
    // SAFETY: the argument is only the sender.
    unsafe { spinner.startAnimation(None) };
    spinner
}

fn both_ways() -> NSAutoresizingMaskOptions {
    NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable
}
