//! A window that shows pictures as soon as they arrive.

use std::{ffi::c_void, ptr::NonNull};

use anyhow::{Context, Result, ensure};
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::ProtocolObject,
    sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSMenu, NSMenuItem, NSWindow,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics as cg;
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSString, ns_string};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin,
    MTLPixelFormat, MTLRegion, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
};
use objc2_quartz_core::{
    CAAutoresizingMask, CAMetalDrawable, CAMetalLayer, kCAGravityResizeAspect,
};

/// Blue, green, red, unused: the order in which the host captures.
const FORMAT: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm;

/// What the user does with the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// It has another size. Repeated while the user drags an edge.
    Resized,
    /// The user wants to quit. The program has to end itself.
    Closed,
}

type Handler = Box<dyn Fn(Event)>;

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

        #[unsafe(method(windowWillClose:))]
        fn closing(&self, _: &NSNotification) {
            self.ivars()(Event::Closed);
        }
    }

    // SAFETY: the signature matches NSApplicationDelegate.
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationShouldTerminate:))]
        fn quitting(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            self.ivars()(Event::Closed);
            NSApplicationTerminateReply::TerminateCancel
        }
    }
);

/// The window, usable from any thread except the main one.
pub struct Window(MainThreadBound<Retained<NSWindow>>);

impl Window {
    /// Size of the contents in pixels.
    pub fn pixels(&self) -> (f64, f64) {
        run_on_main(|main| {
            let Some(view) = self.0.get(main).contentView() else {
                return (0.0, 0.0);
            };
            let size = view.convertRectToBacking(view.bounds()).size;
            (size.width, size.height)
        })
    }

    /// Changes the title.
    pub fn set_title(&self, title: &str) {
        run_on_main(|main| self.0.get(main).setTitle(&NSString::from_str(title)));
    }
}

/// Opens a window with `size` in points, hands it to `ready`, and handles events until the program ends.
pub fn run(
    title: &str,
    size: (f64, f64),
    handler: impl Fn(Event) + 'static,
    ready: impl FnOnce(Window, Painter),
) -> Result<()> {
    let main = MainThreadMarker::new().context("windows belong to the main thread")?;
    let app = NSApplication::sharedApplication(main);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.setMainMenu(Some(&menu(main)));

    let delegate = Delegate::alloc(main).set_ivars(Box::new(handler) as Handler);
    // SAFETY: plain NSObject init on a freshly allocated object.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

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
    // SAFETY: `window` keeps a reference of its own, so closing must not release it.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(title));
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
    window.center();
    window.makeKeyAndOrderFront(None);
    app.activate();

    ready(Window(MainThreadBound::new(window, main)), painter);
    app.run();
    Ok(())
}

/// Only what every app must have.
fn menu(main: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(main);
    let item = NSMenuItem::new(main);
    let app = NSMenu::new(main);
    // SAFETY: NSApplication implements `terminate:`.
    unsafe {
        app.addItemWithTitle_action_keyEquivalent(
            ns_string!("Quit"),
            Some(sel!(terminate:)),
            ns_string!("q"),
        );
    }
    item.setSubmenu(Some(&app));
    bar.addItem(&item);
    bar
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
