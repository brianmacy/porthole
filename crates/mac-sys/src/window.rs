//! A window that shows pictures as soon as they arrive.

use std::{cell::Cell, ffi::c_void, ptr::NonNull, rc::Rc};

use anyhow::{Context, Result, ensure};
use block2::RcBlock;
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSBackingStoreType, NSColor, NSEvent,
    NSEventMask, NSEventType, NSFont, NSTextField, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics as cg;
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin,
    MTLPixelFormat, MTLRegion, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
};
use objc2_quartz_core::{
    CAAutoresizingMask, CAMetalDrawable, CAMetalLayer, kCAGravityResizeAspect,
};

use crate::{keyboard, porthole};

/// Blue, green, red, unused: the order in which the host captures.
const FORMAT: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm;

/// What the user does with the window.
#[derive(Clone, Copy, PartialEq)]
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

/// An open window, usable from any thread except the main one. Dropping it closes it.
pub struct Window(MainThreadBound<Parts>);

struct Parts {
    window: Retained<NSWindow>,
    /// The window does not keep it.
    _delegate: Retained<Delegate>,
    monitor: Retained<AnyObject>,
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
            Ok((Self(MainThreadBound::new(parts, main)), painter))
        })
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
        run_on_main(|main| {
            let window = &self.0.get(main).window;
            window.setTitle(&NSString::from_str(title));
        });
    }

    /// Puts it in front of the others.
    pub fn show(&self) {
        run_on_main(|main| self.0.get(main).window.makeKeyAndOrderFront(None));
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
        let view = window.contentView().context("the window has no contents")?;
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
        let monitor = watch_input(main, &window, handler)?;
        window.center();
        window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(main).activate();
        let parts = Self {
            window,
            _delegate: delegate,
            monitor,
        };
        Ok((parts, painter))
    }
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

/// A question with the first button as the usual answer, or a message.
pub(crate) fn alert(
    main: MainThreadMarker,
    title: &str,
    text: &str,
    buttons: Option<(&str, &str)>,
) -> Retained<NSAlert> {
    let alert = NSAlert::new(main);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    let (first, second) = buttons.unzip();
    for button in [Some(first.unwrap_or("OK")), second].into_iter().flatten() {
        alert.addButtonWithTitle(&NSString::from_str(button));
    }
    alert
}

/// `answer` gets whether the user chose the first button.
pub(crate) fn show_alert(alert: &NSAlert, window: &NSWindow, answer: impl FnOnce(bool) + 'static) {
    window.makeKeyAndOrderFront(None);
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
    handler: Handler,
) -> Result<Retained<AnyObject>> {
    let window = window.clone();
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
        let Some(view) = window.contentView().filter(|_| ours) else {
            return pass_on;
        };
        let (at, area) = (event.locationInWindow(), view.bounds().size);
        let spot = (at.x / area.width, 1.0 - at.y / area.height);
        let inside = [spot.0, spot.1].iter().all(|v| (0.0..1.0).contains(v));
        let kind = event.r#type();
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
                handler(Event::Pointer(spot.0, spot.1));
                handler(click(false));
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
    fn new() -> Result<Self> {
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
