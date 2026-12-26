//! A window that shows pictures as soon as they arrive.

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    path::PathBuf,
    ptr::NonNull,
    rc::Rc,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use block2::RcBlock;
use dispatch2::{DispatchQueue, MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSAlert, NSAlertFirstButtonReturn, NSApplication, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBox, NSBoxType, NSButton, NSColor, NSCursor, NSDragOperation,
    NSDraggingDestination, NSDraggingInfo, NSEvent, NSEventMask, NSEventType, NSFont,
    NSFontWeightSemibold, NSImage, NSImageView, NSPasteboardTypeFileURL, NSTextAlignment,
    NSTextField, NSTitlePosition, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics as cg;
use objc2_foundation::{NSArray, NSNotification, NSObject, NSObjectProtocol, NSString, ns_string};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin,
    MTLPixelFormat, MTLRegion, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
};
use objc2_quartz_core::{
    CAAutoresizingMask, CAMetalDrawable, CAMetalLayer, kCAGravityResizeAspect,
};

use tracing::warn;

use crate::{
    app::set_in_dock,
    clipboard::{self, Clipboard},
    cursor::Image,
    drag::{self, Offer, Promise},
    keyboard,
    porthole::{self, Tint, View},
};

/// Blue, green, red, unused: the order in which the host captures.
const FORMAT: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm;

/// What the user does with the window.
#[derive(Clone, PartialEq)]
pub enum Event {
    /// It has another size. Repeated while the user drags an edge.
    Resized,
    /// The user has closed it.
    Closed,
    /// It gets the keyboard from now on.
    Entered,
    /// It no longer gets the keyboard, so nothing is pressed any more.
    Left,
    /// A key with this code went up or down, or repeats.
    Key {
        /// The same numbers on every Mac.
        code: u16,
        /// Pressed.
        down: bool,
        /// Still pressed.
        repeated: bool,
    },
    /// The mouse is here: 0 to 1 from the left and from the top of the contents.
    Pointer(f64, f64),
    /// A mouse button went up or down.
    Button {
        /// 0 is left, 1 right.
        button: u8,
        /// Pressed.
        down: bool,
        /// 2 for a double click.
        clicks: u8,
    },
    /// The user drags these files over the contents, at this point.
    FilesEntered(Vec<PathBuf>, f64, f64),
    /// They have left again.
    FilesLeft,
    /// They were dropped where the mouse is.
    FilesDropped,
    /// What was dragged on the host is now dragged on this Mac, see [`Window::offer_files`].
    DraggedOut,
    /// The button of a [`Message`], or a click anywhere while there is one.
    Pressed,
    /// Two fingers or a wheel moved by this many points.
    Scroll {
        /// Horizontally.
        x: f64,
        /// Vertically.
        y: f64,
        /// `NSEventPhase` of the fingers.
        phase: u8,
        /// `NSEventPhase` of the movement after the fingers left.
        momentum: u8,
    },
}

type Handler = Rc<dyn Fn(Event)>;

/// Says in the middle of the window why there is no picture, or why it stands still.
#[derive(Debug, Clone, Copy)]
pub struct Message<'a> {
    /// Whether something is in the way. Otherwise the picture is about to come.
    pub is_cut_off: bool,
    /// In a few words.
    pub title: &'a str,
    /// What to know about it. May be empty.
    pub text: &'a str,
    /// Porthole is at work on it, which a spinner shows.
    pub working: bool,
    /// What the user can do. Comes back as [`Event::Pressed`].
    pub button: Option<&'a str>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Handler]
    struct Delegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the signatures match NSWindowDelegate.
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidResize:))]
        fn resized(&self, _: &NSNotification) {
            self.ivars()(Event::Resized);
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn moved_to_another_screen(&self, _: &NSNotification) {
            self.ivars()(Event::Resized);
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn entered(&self, _: &NSNotification) {
            let handler = self.ivars().clone();
            handler(Event::Entered);
            let keys = move |event: &NSEvent| {
                if let Some(key) = key_event(event) {
                    handler(key);
                }
            };
            keyboard::take(self.mtm(), Rc::new(keys));
        }

        #[unsafe(method(windowDidResignKey:))]
        fn left(&self, _: &NSNotification) {
            keyboard::give_back(self.mtm());
            self.ivars()(Event::Left);
        }

        #[unsafe(method(windowWillClose:))]
        fn closing(&self, _: &NSNotification) {
            self.ivars()(Event::Closed);
        }
    }
);

struct State {
    pointer: RefCell<Option<Retained<NSCursor>>>,
    handler: Handler,
    /// Whether a message has a button, so that clicks are for this Mac.
    has_button: Cell<bool>,
    /// Whether files can be dropped.
    takes_files: Cell<bool>,
    /// What the user drags on the host.
    offer: RefCell<Option<Offer>>,
    /// What they have dragged out last.
    promises: RefCell<Vec<Retained<Promise>>>,
}

define_class!(
    /// The contents, which have the host's pointer instead of this Mac's.
    // SAFETY: NSView may be subclassed, and Contents does not implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Contents;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Contents {}

    // SAFETY: the signatures match NSDraggingDestination.
    unsafe impl NSDraggingDestination for Contents {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            let files = self.files(info);
            if files.is_empty() {
                return NSDragOperation::None;
            }
            let (x, y) = self.spot(info.draggingLocation());
            (self.ivars().handler)(Event::FilesEntered(files, x, y));
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if self.files(info).is_empty() {
                return NSDragOperation::None;
            }
            let (x, y) = self.spot(info.draggingLocation());
            (self.ivars().handler)(Event::Pointer(x, y));
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            (self.ivars().handler)(Event::FilesLeft);
        }

        #[unsafe(method(performDragOperation:))]
        fn dropped(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let takes = !self.files(info).is_empty();
            if takes {
                let (x, y) = self.spot(info.draggingLocation());
                (self.ivars().handler)(Event::Pointer(x, y));
                (self.ivars().handler)(Event::FilesDropped);
                // The host may ask something, such as whether to replace a file.
                NSApplication::sharedApplication(self.mtm()).activate();
                if let Some(window) = self.window() {
                    window.makeKeyAndOrderFront(None);
                }
            }
            takes
        }
    }

    impl Contents {
        // SAFETY: the signature matches NSView, which lets subclasses override it.
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if let Some(pointer) = &*self.ivars().pointer.borrow() {
                self.addCursorRect_cursor(self.bounds(), pointer);
            }
        }

        #[unsafe(method(press:))]
        fn press(&self, _: &NSButton) {
            (self.ivars().handler)(Event::Pressed);
        }
    }
);

impl Contents {
    /// 0 to 1 from the left and from the top.
    fn spot(&self, at: CGPoint) -> (f64, f64) {
        let area = self.bounds().size;
        (at.x / area.width, 1.0 - at.y / area.height)
    }

    /// What is dragged over the window, if it can be dropped.
    fn files(&self, info: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<PathBuf> {
        // What comes from the host is not here yet.
        if self.ivars().takes_files.get() && info.draggingSource().is_none() {
            clipboard::files(&info.draggingPasteboard())
        } else {
            Vec::new()
        }
    }

    /// `None` is this Mac's own arrow.
    fn set_pointer(&self, window: &NSWindow, pointer: Option<Retained<NSCursor>>) {
        let at = window.mouseLocationOutsideOfEventStream();
        let size = self.bounds().size;
        let inside = (0.0..size.width).contains(&at.x) && (0.0..size.height).contains(&at.y);
        if inside && window.isKeyWindow() {
            // At once, and while a button is pressed, when macOS does not look at the areas.
            let arrow = NSCursor::arrowCursor;
            pointer.clone().unwrap_or_else(arrow).set();
        }
        self.ivars().pointer.replace(pointer);
        window.invalidateCursorRectsForView(self);
    }
}

/// An open window, usable from any thread except the main one. Dropping it closes it.
pub struct Window(Arc<MainThreadBound<Parts>>);

struct Parts {
    window: Retained<NSWindow>,
    contents: Retained<Contents>,
    /// The window does not keep it.
    _delegate: Retained<Delegate>,
    monitor: Retained<AnyObject>,
    message: RefCell<Option<Retained<NSView>>>,
}

impl Window {
    /// Opens a window with `size` in points. `handler` runs on the main thread.
    pub fn open(
        title: &str,
        size: (f64, f64),
        handler: impl Fn(Event) + Send + 'static,
    ) -> Result<(Self, Painter)> {
        run_on_main(|main| {
            let (parts, painter) = Parts::new(main, title, size, Rc::new(handler))?;
            Ok((Self(Arc::new(MainThreadBound::new(parts, main))), painter))
        })
    }

    /// Does `work` on the main thread, after everything that waits there already. Never waits for it: the main thread may itself
    /// wait for what the caller has to do next, such as text that somebody pastes.
    fn later(&self, work: impl FnOnce(&Parts) + Send + 'static) {
        let parts = self.0.clone();
        DispatchQueue::main().exec_async(move || {
            if let Some(main) = MainThreadMarker::new() {
                work(parts.get(main));
            }
        });
    }

    /// Size of the contents in pixels.
    pub fn pixels(&self) -> (f64, f64) {
        run_on_main(|main| {
            let Some(view) = self.0.get(main).window.contentView() else {
                return (0.0, 0.0);
            };
            let size = view.convertRectToBacking(view.bounds()).size;
            (size.width, size.height)
        })
    }

    /// Changes the title.
    pub fn set_title(&self, title: &str) {
        let title = title.to_owned();
        self.later(move |parts| parts.window.setTitle(&NSString::from_str(&title)));
    }

    /// Makes the mouse pointer look like the host's while it is in the window, until there is a message.
    pub fn set_pointer(&self, pointer: Image) {
        self.later(move |parts| match pointer.cursor() {
            Ok(cursor) => parts.contents.set_pointer(&parts.window, Some(cursor)),
            Err(e) => tracing::warn!("no pointer: {e:#}"),
        });
    }

    /// `None` takes the message away.
    pub fn set_message(&self, message: Option<Message<'_>>) {
        run_on_main(|main| {
            let Parts {
                window,
                contents,
                message: old,
                ..
            } = self.0.get(main);
            contents.set_pointer(window, None);
            if let Some(old) = old.take() {
                old.removeFromSuperview();
            }
            let button = message.and_then(|message| message.button);
            contents.ivars().has_button.set(button.is_some());
            if let (Some(message), Some(all)) = (message, window.contentView()) {
                let new = message_box(main, &message, contents, all.bounds().size);
                all.addSubview(&new);
                old.replace(Some(new));
            }
        });
    }

    /// Asks for one line of text, which is `value` at first. `answer` gets it only if the user chose the first button.
    pub fn ask_text(
        &self,
        question: Question<'_>,
        value: &str,
        answer: impl FnOnce(String) + Send + 'static,
    ) {
        run_on_main(|main| ask_text(main, &self.0.get(main).window, &question, value, answer));
    }

    /// Whether files can be dropped into the window.
    pub fn take_files(&self, takes: bool) {
        self.later(move |parts| parts.contents.ivars().takes_files.set(takes));
    }

    /// What the user drags on the host, with the left mouse button, and can drag out of the window until they let go.
    pub fn offer_files(&self, offer: Option<Offer>) {
        self.later(move |parts| {
            let pressed = NSEvent::pressedMouseButtons() & 1 != 0 && parts.window.isKeyWindow();
            let offer = offer.filter(|_| pressed);
            parts.contents.ivars().offer.replace(offer);
        });
    }

    /// What the window looks like without the host's screen, as a PNG. Needs no permission.
    pub fn picture(&self) -> Result<Vec<u8>> {
        run_on_main(|main| picture(&self.0.get(main).window))
    }

    /// Puts it in front of the others.
    pub fn show(&self) {
        run_on_main(|main| to_front(main, &self.0.get(main).window));
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        run_on_main(|main| {
            let Parts {
                window, monitor, ..
            } = self.0.get(main);
            if window.isKeyWindow() {
                keyboard::give_back(main);
            }
            // SAFETY: this is the monitor that AppKit returned, and nobody else removes it.
            unsafe { NSEvent::removeMonitor(monitor) };
            window.setDelegate(None);
            window.close();
        });
    }
}

impl Parts {
    fn new(
        main: MainThreadMarker,
        title: &str,
        size: (f64, f64),
        handler: Handler,
    ) -> Result<(Self, Painter)> {
        let delegate = Delegate::alloc(main).set_ivars(handler.clone());
        // SAFETY: plain NSObject init on a freshly allocated object.
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        let window = new_window(main, title, size);
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        let painter = Painter::new()?;
        let view = Contents::alloc(main).set_ivars(State {
            pointer: RefCell::default(),
            handler: handler.clone(),
            has_button: Cell::new(false),
            takes_files: Cell::new(false),
            offer: RefCell::default(),
            promises: RefCell::default(),
        });
        // SAFETY: plain NSView init on a freshly allocated object.
        let view: Retained<Contents> = unsafe { msg_send![super(view), init] };
        // SAFETY: an immutable string constant exported by AppKit.
        let files = unsafe { NSPasteboardTypeFileURL };
        view.registerForDraggedTypes(&NSArray::from_slice(&[files]));
        window.setContentView(Some(&view));
        painter.layer.setFrame(view.bounds());
        painter.layer.setContentsScale(window.backingScaleFactor());
        painter.layer.setAutoresizingMask(
            CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable,
        );
        view.setWantsLayer(true);
        view.layer()
            .context("the window has no layer")?
            .addSublayer(&painter.layer);
        window.setAcceptsMouseMovedEvents(true);
        window.setContentMinSize(CGSize::new(320.0, 200.0));
        let monitor = watch_input(main, &window, &view, handler)?;
        window.center();
        to_front(main, &window);
        let parts = Self {
            window,
            contents: view,
            _delegate: delegate,
            monitor,
            message: RefCell::default(),
        };
        Ok((parts, painter))
    }
}

/// A box with the message in the middle of an `area`. It covers the last picture behind it.
fn message_box(
    main: MainThreadMarker,
    message: &Message<'_>,
    contents: &Contents,
    area: CGSize,
) -> Retained<NSView> {
    const MARGIN: f64 = 24.0;
    const PICTURE: f64 = 72.0;
    let width = (area.width - 4.0 * MARGIN).clamp(100.0, 336.0);
    let view = if message.is_cut_off {
        View::Cover
    } else {
        View::Sea
    };
    let picture =
        NSImageView::imageViewWithImage(&porthole::image(view, false, "session", PICTURE), main);
    picture.setFrameSize(CGSize::new(PICTURE, PICTURE));
    // The title says it all.
    picture.setAccessibilityElement(false);
    let mut parts: Vec<(Retained<NSView>, f64)> =
        vec![(Retained::into_super(Retained::into_super(picture)), 12.0)];
    // SAFETY: an immutable constant.
    let heading = NSFont::systemFontOfSize_weight(17.0, unsafe { NSFontWeightSemibold });
    let normal = NSFont::systemFontOfSize(13.0);
    for (text, font, color) in [
        (message.title, &heading, NSColor::labelColor()),
        (message.text, &normal, NSColor::secondaryLabelColor()),
    ] {
        if !text.is_empty() {
            let label = label(main, text, font, &color);
            label.setAlignment(NSTextAlignment::Center);
            let height = label.sizeThatFits(CGSize::new(width, 1000.0)).height;
            label.setFrameSize(CGSize::new(width, height));
            parts.push((Retained::into_super(Retained::into_super(label)), 5.0));
        }
    }
    if message.working {
        let spinner = crate::devices::spinner(main, objc2_app_kit::NSControlSize::Small);
        if let Some(last) = parts.last_mut() {
            last.1 = 12.0;
        }
        parts.push((Retained::into_super(spinner), 0.0));
    }
    if let Some(title) = message.button {
        // SAFETY: the contents implement `press:` for a button, and live as long as the window.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(contents),
                Some(sel!(press:)),
                main,
            )
        };
        // Only for its color: no key gets this far, see `watch_input`.
        button.setKeyEquivalent(ns_string!("\r"));
        button.sizeToFit();
        if let Some(last) = parts.last_mut() {
            last.1 = 16.0;
        }
        parts.push((Retained::into_super(Retained::into_super(button)), 0.0));
    }
    if let Some(last) = parts.last_mut() {
        last.1 = 0.0;
    }
    let heights = parts
        .iter()
        .map(|(view, gap)| view.frame().size.height + gap);
    let size = CGSize::new(width + 2.0 * MARGIN, heights.sum::<f64>() + 2.0 * MARGIN);
    let corner = CGPoint::new(
        ((area.width - size.width) / 2.0).round(),
        ((area.height - size.height) / 2.0).round(),
    );
    let box_ = filled(main, &NSColor::windowBackgroundColor(), 16.0);
    box_.setFrame(CGRect::new(corner, size));
    box_.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinXMargin
            | NSAutoresizingMaskOptions::ViewMaxXMargin
            | NSAutoresizingMaskOptions::ViewMinYMargin
            | NSAutoresizingMaskOptions::ViewMaxYMargin,
    );
    let mut top = size.height - MARGIN;
    for (view, gap) in &parts {
        let part = view.frame().size;
        top -= part.height;
        view.setFrameOrigin(CGPoint::new((size.width - part.width) / 2.0, top));
        top -= gap;
        box_.addSubview(view);
    }
    Retained::into_super(box_)
}

/// A plain area.
pub(crate) fn filled(main: MainThreadMarker, color: &NSColor, corner: f64) -> Retained<NSBox> {
    let area = NSBox::new(main);
    area.setBoxType(NSBoxType::Custom);
    area.setTitlePosition(NSTitlePosition::NoTitle);
    area.setBorderWidth(0.0);
    area.setCornerRadius(corner);
    area.setFillColor(color);
    area
}

/// A window with a title bar, not on the screen yet.
pub(crate) fn new_window(
    main: MainThreadMarker,
    title: &str,
    size: (f64, f64),
) -> Retained<NSWindow> {
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let area = CGRect::new(CGPoint::ZERO, CGSize::new(size.0, size.1));
    // SAFETY: plain init on a freshly allocated window.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(main),
            area,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: we keep a reference of our own, so closing must not release it.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(title));
    window
}

/// The contents of a window as a PNG.
pub(crate) fn picture(window: &NSWindow) -> Result<Vec<u8>> {
    let view = window.contentView().context("the window has no contents")?;
    let bitmap = view.bitmapImageRepForCachingDisplayInRect(view.bounds());
    let bitmap = bitmap.context("no memory for the picture")?;
    view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &bitmap);
    porthole::png(&bitmap)
}

/// Text that the user cannot change.
pub(crate) fn label(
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

/// Width and height of [`warning`].
pub(crate) const SIGN: f64 = 15.0;

/// The sign that something is wrong, beside words that say what.
pub(crate) fn warning(main: MainThreadMarker) -> Retained<NSImageView> {
    let sign = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        ns_string!("exclamationmark.triangle"),
        Some(ns_string!("Problem")),
    );
    let view = NSImageView::imageViewWithImage(&sign.unwrap_or_default(), main);
    view.setContentTintColor(Some(&Tint::Alert.adaptive()));
    view
}

/// What the user can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answers<'a> {
    /// There is nothing to decide.
    Ok,
    /// Return chooses the first one, and Escape the second.
    Usual(&'a str, &'a str),
    /// The same, but the first one could be a mistake, so Return does nothing.
    Careful(&'a str, &'a str),
    /// The same, and the first one takes something away, so it is red.
    Delete(&'a str, &'a str),
}

/// A question or a message.
#[derive(Debug, Clone, Copy)]
pub struct Question<'a> {
    /// In a few words.
    pub title: &'a str,
    /// What to know before answering. An empty line between two paragraphs.
    pub text: &'a str,
    /// A code to compare, big in a box below the text, and what to know after that.
    pub code: Option<(&'a str, &'a str)>,
    /// What went wrong in technical words, for a button that copies it.
    pub details: Option<&'a str>,
    /// Whether something is wrong that should not be.
    pub wrong: bool,
    /// What the user can answer.
    pub answers: Answers<'a>,
}

impl<'a> Question<'a> {
    /// The usual one.
    pub fn new(title: &'a str, text: &'a str, answers: Answers<'a>) -> Self {
        Self {
            title,
            text,
            code: None,
            details: None,
            wrong: false,
            answers,
        }
    }

    /// Tells the user what went wrong. They can copy the `details`.
    pub fn problem(title: &'a str, text: &'a str, details: &'a str) -> Self {
        Self {
            details: Some(details),
            wrong: true,
            ..Self::new(title, text, Answers::Ok)
        }
    }
}

pub(crate) fn alert(main: MainThreadMarker, question: &Question<'_>) -> Retained<NSAlert> {
    let alert = NSAlert::new(main);
    alert.setMessageText(&NSString::from_str(question.title));
    alert.setInformativeText(&NSString::from_str(question.text));
    if question.wrong {
        // Not macOS's own critical style, whose yellow sign would look like a light that is on.
        if let Some(icon) = NSApplication::sharedApplication(main).applicationIconImage() {
            // SAFETY: an image may be set at any time.
            unsafe { alert.setIcon(Some(&porthole::with_warning(icon))) };
        }
    }
    if let Some((code, after)) = question.code {
        alert.setAccessoryView(Some(&code_box(main, code, after)));
    }
    let (first, second) = match question.answers {
        Answers::Ok => ("OK", None),
        Answers::Usual(first, second)
        | Answers::Careful(first, second)
        | Answers::Delete(first, second) => (first, Some(second)),
    };
    let first = alert.addButtonWithTitle(&NSString::from_str(first));
    match question.answers {
        Answers::Careful(..) => first.setKeyEquivalent(ns_string!("")),
        Answers::Delete(..) => {
            first.setKeyEquivalent(ns_string!(""));
            first.setHasDestructiveAction(true);
        }
        Answers::Ok | Answers::Usual(..) => {}
    }
    if let Some(second) = second {
        let second = alert.addButtonWithTitle(&NSString::from_str(second));
        second.setKeyEquivalent(ns_string!("\u{1b}"));
    } else if question.details.is_some() {
        alert.addButtonWithTitle(ns_string!("Copy Details"));
    }
    alert
}

/// A `code` to compare in a box of its own, and what to know after that.
fn code_box(main: MainThreadMarker, code: &str, after: &str) -> Retained<NSView> {
    const WIDTH: f64 = 260.0;
    const HEIGHT: f64 = 44.0;
    const GAP: f64 = 12.0;
    let ink = NSColor::labelColor();
    // SAFETY: an immutable constant.
    let font = NSFont::monospacedSystemFontOfSize_weight(17.0, unsafe { NSFontWeightSemibold });
    let code = label(main, code, &font, &ink);
    code.setAlignment(NSTextAlignment::Center);
    let after = label(main, after, &NSFont::systemFontOfSize(11.0), &ink);
    after.setPreferredMaxLayoutWidth(WIDTH);
    let below = after.sizeThatFits(CGSize::new(WIDTH, 1000.0)).height;
    let all = CGSize::new(WIDTH, HEIGHT + GAP + below);
    let view = NSView::initWithFrame(NSView::alloc(main), CGRect::new(CGPoint::ZERO, all));
    let area = filled(main, &NSColor::quaternarySystemFillColor(), 8.0);
    let place = |view: &NSView, bottom, height| {
        view.setFrame(CGRect::new(
            CGPoint::new(0.0, bottom),
            CGSize::new(WIDTH, height),
        ));
    };
    place(&area, below + GAP, HEIGHT);
    let high = code.sizeThatFits(CGSize::new(WIDTH, HEIGHT)).height;
    place(&code, below + GAP + (HEIGHT - high) / 2.0, high);
    place(&after, 0.0, below);
    view.addSubview(&area);
    view.addSubview(&code);
    view.addSubview(&after);
    view
}

/// Opens `window` in front of every other app's, or puts it there, and gives it the keyboard.
pub(crate) fn to_front(main: MainThreadMarker, window: &NSWindow) {
    // In this order. An app that gets its Dock icon after its window is in front goes behind the others again, and macOS
    // refuses to bring an app to the front that has a Dock icon and no window on the screen.
    set_in_dock(true);
    if window.isMiniaturized() {
        window.deminiaturize(None);
    }
    window.orderFrontRegardless();
    window.makeKeyWindow();
    NSApplication::sharedApplication(main).activate();
}

/// Shows it on `window`. `answer` gets whether the user chose the first of two answers.
pub(crate) fn ask(
    main: MainThreadMarker,
    window: &NSWindow,
    question: &Question<'_>,
    answer: impl FnOnce(bool) + 'static,
) {
    let is_question = question.answers != Answers::Ok;
    let details = question.details.map(str::to_owned);
    show_alert(&alert(main, question), window, move |first| {
        if let Some(details) = details.filter(|_| !first) {
            copy_text(&details);
        }
        answer(is_question && first);
    });
}

/// How wide the field of [`ask_text`] is.
const FIELD: f64 = 230.0;

/// Asks for one line of text, which is `value` at first. `answer` gets it only if the user chose the first button.
pub(crate) fn ask_text(
    main: MainThreadMarker,
    window: &NSWindow,
    question: &Question<'_>,
    value: &str,
    answer: impl FnOnce(String) + 'static,
) {
    let alert = alert(main, question);
    let field = NSTextField::textFieldWithString(&NSString::from_str(value), main);
    field.setFrameSize(CGSize::new(FIELD, field.fittingSize().height));
    alert.setAccessoryView(Some(&field));
    alert.window().setInitialFirstResponder(Some(&field));
    show_alert(&alert, window, move |first| {
        if first {
            answer(field.stringValue().to_string());
        }
    });
}

/// Copies text for the user, such as for a report.
pub(crate) fn copy_text(text: &str) {
    if let Err(e) = Clipboard::general().copy(text, false) {
        warn!("the details could not be copied: {e:#}");
    }
}

/// `answer` gets whether the user chose the first button.
pub(crate) fn show_alert(alert: &NSAlert, window: &NSWindow, answer: impl FnOnce(bool) + 'static) {
    // It may be about a Mac chosen in the menu bar, while the app is behind others.
    to_front(alert.mtm(), window);
    let answer = Cell::new(Some(answer));
    let done = RcBlock::new(move |button| {
        if let Some(answer) = answer.take() {
            answer(button == NSAlertFirstButtonReturn);
        }
    });
    alert.beginSheetModalForWindow_completionHandler(window, Some(&done));
}

/// Passes on what the user types and clicks in the window, while it has the keyboard.
fn watch_input(
    main: MainThreadMarker,
    window: &Retained<NSWindow>,
    view: &Retained<Contents>,
    handler: Handler,
) -> Result<Retained<AnyObject>> {
    let (window, view) = (window.clone(), view.clone());
    // Buttons that went down in the contents. Others belong to the title bar, or only brought the window to the front.
    let pressed = Cell::new(0_u32);
    let watch = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        let pass_on = event.as_ptr();
        // SAFETY: AppKit passes a valid event that lives for the call.
        let event = unsafe { event.as_ref() };
        if !window.isKeyWindow() {
            return pass_on;
        }
        if let Some(key) = key_event(event) {
            handler(key);
            // Nothing on this Mac reacts to it.
            return std::ptr::null_mut();
        }
        let ours = event.window(main).is_some_and(|w| w == window);
        if !ours {
            return pass_on;
        }
        let (at, area) = (event.locationInWindow(), view.bounds().size);
        let spot = view.spot(at);
        let inside = [spot.0, spot.1].iter().all(|v| (0.0..1.0).contains(v));
        let kind = event.r#type();
        if view.ivars().has_button.get() && inside && kind == NSEventType::LeftMouseDown {
            // Anywhere, not only on the button. Keys never count: they may have been meant for the host.
            pressed.set(0);
            handler(Event::Pressed);
            return std::ptr::null_mut();
        }
        // Only clicks have a button.
        let button = || u8::try_from(event.buttonNumber()).unwrap_or(0).min(31);
        let click = |down| Event::Button {
            button: button(),
            down,
            clicks: u8::try_from(event.clickCount()).unwrap_or(1),
        };
        match kind {
            NSEventType::LeftMouseDown
            | NSEventType::RightMouseDown
            | NSEventType::OtherMouseDown
                if inside =>
            {
                pressed.set(pressed.get() | 1 << button());
                handler(Event::Pointer(spot.0, spot.1));
                handler(click(true));
            }
            NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp
                if pressed.get() & 1 << button() != 0 =>
            {
                pressed.set(pressed.get() & !(1 << button()));
                view.ivars().offer.take();
                handler(Event::Pointer(spot.0, spot.1));
                handler(click(false));
            }
            NSEventType::LeftMouseDragged
                if pressed.get() & 1 != 0
                    && is_away(at, area)
                    && view.ivars().offer.borrow().is_some() =>
            {
                // From here on macOS follows the mouse.
                pressed.set(pressed.get() & !1);
                if let Some(offer) = view.ivars().offer.take() {
                    let promises = drag::drag_out(main, &view, event, offer);
                    view.ivars().promises.replace(promises);
                    handler(Event::DraggedOut);
                }
            }
            NSEventType::ScrollWheel if inside => {
                // A wheel counts lines.
                let points = if event.hasPreciseScrollingDeltas() {
                    1.0
                } else {
                    10.0
                };
                handler(Event::Scroll {
                    x: event.scrollingDeltaX() * points,
                    y: event.scrollingDeltaY() * points,
                    phase: event.phase().0 as u8,
                    momentum: event.momentumPhase().0 as u8,
                });
            }
            NSEventType::MouseMoved if inside => handler(Event::Pointer(spot.0, spot.1)),
            // A drag goes on outside.
            _ if pressed.get() != 0 => handler(Event::Pointer(spot.0, spot.1)),
            _ => {}
        }
        pass_on
    });
    let kinds = NSEventMask::KeyDown
        | NSEventMask::KeyUp
        | NSEventMask::FlagsChanged
        | NSEventMask::MouseMoved
        | NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseUp
        | NSEventMask::LeftMouseDragged
        | NSEventMask::RightMouseDown
        | NSEventMask::RightMouseUp
        | NSEventMask::RightMouseDragged
        | NSEventMask::OtherMouseDown
        | NSEventMask::OtherMouseUp
        | NSEventMask::OtherMouseDragged
        | NSEventMask::ScrollWheel;
    // SAFETY: the block returns the event it got or null, and is copied by the callee.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(kinds, &watch) }
        .context("macOS does not report input")
}

/// Whether the mouse has clearly left an `area`. Whoever drags something to its edge may be a little outside for a moment.
fn is_away(at: CGPoint, area: CGSize) -> bool {
    const MARGIN: f64 = 24.0;
    let near = |at: f64, length: f64| (-MARGIN..length + MARGIN).contains(&at);
    !near(at.x, area.width) || !near(at.y, area.height)
}

fn key_event(event: &NSEvent) -> Option<Event> {
    let kind = event.r#type();
    let (down, repeated) = match kind {
        NSEventType::KeyDown => (true, event.isARepeat()),
        NSEventType::KeyUp => (false, false),
        NSEventType::FlagsChanged => {
            let flags = event.modifierFlags().0 as u64;
            (flags & modifier(event.keyCode())? != 0, false)
        }
        _ => return None,
    };
    let code = event.keyCode();
    Some(Event::Key {
        code,
        down,
        repeated,
    })
}

/// The bit of `NSEventModifierFlags` that says whether exactly this modifier key is down.
fn modifier(code: u16) -> Option<u64> {
    Some(match code {
        54 => 0x10,    // right command
        55 => 0x08,    // left command
        56 => 0x02,    // left shift
        57 => 1 << 16, // caps lock
        58 => 0x20,    // left option
        59 => 0x01,    // left control
        60 => 0x04,    // right shift
        61 => 0x40,    // right option
        62 => 0x2000,  // right control
        63 => 1 << 23, // fn
        _ => return None,
    })
}

/// Puts pictures into the window, without waiting for the main thread.
pub struct Painter {
    layer: Retained<CAMetalLayer>,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    picture: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
    /// The last copy to the window. It still reads the picture until it is done.
    copying: Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
}

// SAFETY: Metal objects may be used from any thread, as long as only one uses the textures and command buffers at a time,
// which `&mut self` guarantees. CAMetalLayer documents nextDrawable and drawableSize for use on a rendering thread.
unsafe impl Send for Painter {}

impl Painter {
    /// Without a window until something shows its layer.
    pub fn new() -> Result<Self> {
        let device = MTLCreateSystemDefaultDevice().context("this Mac has no Metal device")?;
        let queue = device.newCommandQueue().context("no Metal queue")?;
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(FORMAT);
        // SAFETY: immutable string constants exported by CoreGraphics and QuartzCore.
        let (srgb, aspect) = unsafe { (cg::kCGColorSpaceSRGB, kCAGravityResizeAspect) };
        layer.setColorspace(cg::CGColorSpace::with_name(Some(srgb)).as_deref());
        layer.setContentsGravity(aspect);
        // We copy into it.
        layer.setFramebufferOnly(false);
        layer.setOpaque(true);
        // Show each picture at once.
        layer.setDisplaySyncEnabled(false);
        Ok(Self {
            layer,
            device,
            queue,
            picture: None,
            copying: None,
        })
    }

    /// Starts a new picture. The window keeps showing the old one until [`Painter::present`].
    pub fn start(&mut self, width: usize, height: usize) -> Result<()> {
        // SAFETY: plain constructor; Metal checks the size when it creates the texture.
        let description = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                FORMAT, width, height, false,
            )
        };
        description.setStorageMode(MTLStorageMode::Shared);
        let picture = self.device.newTextureWithDescriptor(&description);
        self.picture = Some(picture.context("no memory for the picture")?);
        self.layer
            .setDrawableSize(CGSize::new(width as f64, height as f64));
        Ok(())
    }

    /// Replaces an area of the picture. `bytes` starts with the area's first pixel, and each row starts `stride`
    /// bytes after the one before.
    pub fn upload(
        &mut self,
        (x, y): (usize, usize),
        (width, height): (usize, usize),
        bytes: &[u8],
        stride: usize,
    ) -> Result<()> {
        let picture = self.picture.as_ref().context("no picture was started")?;
        let inside = x + width <= picture.width() && y + height <= picture.height();
        ensure!(inside && width > 0 && height > 0, "outside the picture");
        ensure!(
            stride >= width * 4 && bytes.len() >= stride * (height - 1) + width * 4,
            "not enough pixels"
        );
        // Never change a picture that is being copied to the window.
        if let Some(copying) = self.copying.take() {
            copying.waitUntilCompleted();
            ensure!(
                copying.status() == MTLCommandBufferStatus::Completed,
                "copying to the window failed"
            );
        }
        let region = MTLRegion {
            origin: MTLOrigin { x, y, z: 0 },
            size: MTLSize {
                width,
                height,
                depth: 1,
            },
        };
        let bytes = NonNull::from(bytes).cast::<c_void>();
        // SAFETY: checked above: the region is inside the texture, and `bytes` holds all of its rows. The copy ends
        // before the call returns.
        unsafe {
            picture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, bytes, stride)
        };
        Ok(())
    }

    /// Shows the picture. Returns whether the window could take it, which an invisible one may not.
    pub fn present(&mut self) -> Result<bool> {
        let picture = self.picture.as_ref().context("no picture was started")?;
        autoreleasepool(|_| {
            let Some(drawable) = self.layer.nextDrawable() else {
                return Ok(false);
            };
            let target = drawable.texture();
            let same = target.width() == picture.width() && target.height() == picture.height();
            ensure!(same, "the window's picture has the wrong size");
            let commands = self.queue.commandBuffer().context("no Metal commands")?;
            let copy = commands.blitCommandEncoder().context("no Metal encoder")?;
            // SAFETY: both textures have the same size and format, and Metal keeps them alive until the copy is done.
            unsafe { copy.copyFromTexture_toTexture(picture, &target) };
            copy.endEncoding();
            let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
            commands.presentDrawable(drawable);
            commands.commit();
            self.copying = Some(commands);
            Ok(true)
        })
    }
}
