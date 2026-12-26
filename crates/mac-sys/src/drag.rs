//! Dragging files from another Mac into this Mac's apps. See ADR 0013.

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result};
use block2::DynBlock;
use dispatch2::{MainThreadBound, run_on_main};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained, runtime::ProtocolObject,
};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSDragOperation, NSDraggingContext, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSEvent, NSFilePromiseProvider,
    NSFilePromiseProviderDelegate, NSImage, NSImageNameFolder, NSImageNameMultipleDocuments,
    NSPanel, NSPasteboardWriting, NSScreen, NSScreenSaverWindowLevel, NSView, NSWindow,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{
    NSArray, NSError, NSFileManager, NSObject, NSObjectProtocol, NSOperationQueue, NSPoint,
    NSString, NSURL, ns_string,
};

use crate::failure;

/// Sides of the window that is under the mouse for a moment, in points.
const HANDLE: f64 = 16.0;
/// Sides of a file's icon that follows the mouse.
const ICON: f64 = 48.0;

#[derive(Default)]
struct Load {
    files: RefCell<Vec<PathBuf>>,
    dragging: Cell<bool>,
}

define_class!(
    /// Starts to drag its files when the mouse is pressed on it.
    // SAFETY: NSView may be subclassed, and Handle does not implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Load]
    struct Handle;

    impl Handle {
        // SAFETY: the signatures match NSView, which lets subclasses override them.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.start(event);
        }
    }

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Handle {}

    // SAFETY: the signatures match NSDraggingSource.
    unsafe impl NSDraggingSource for Handle {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn allowed(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            // The originals stay on the other Mac.
            NSDragOperation::Copy
        }

        /// The user can type while the files are on their way. Otherwise a held Command or Control would refuse the drop.
        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignores_modifiers(&self, _: &NSDraggingSession) -> bool {
            true
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _: &NSDraggingSession, _: NSPoint, _: NSDragOperation) {
            self.ivars().dragging.set(false);
        }
    }
);

impl Handle {
    fn start(&self, event: &NSEvent) {
        let files = self.ivars().files.take();
        if files.is_empty() {
            return;
        }
        let spot = CGRect::new(event.locationInWindow(), CGSize::new(1.0, 1.0));
        let items: Vec<_> = files
            .iter()
            .map(|file| {
                let address = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
                let writer: &ProtocolObject<dyn NSPasteboardWriting> =
                    ProtocolObject::from_ref(&*address);
                let item =
                    NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
                // Without a picture, because the other Mac already shows one at the mouse.
                // SAFETY: nothing is of every type.
                unsafe { item.setDraggingFrame_contents(spot, None) };
                item
            })
            .collect();
        let session = self.beginDraggingSessionWithItems_event_source(
            &NSArray::from_retained_slice(&items),
            event,
            ProtocolObject::from_ref(self),
        );
        session.setAnimatesToStartingPositionsOnCancelOrFail(false);
        self.ivars().dragging.set(true);
    }
}

/// Begins and ends drags on this Mac for somebody on another Mac, whose mouse this program plays back.
#[derive(Default)]
pub struct Carrier(OnceLock<MainThreadBound<(Retained<NSPanel>, Retained<Handle>)>>);

impl Carrier {
    /// The window, which is made the first time that somebody needs it.
    fn parts(&self, main: MainThreadMarker) -> &(Retained<NSPanel>, Retained<Handle>) {
        let parts = self.0.get_or_init(|| {
            let area = CGRect::new(CGPoint::ZERO, CGSize::new(HANDLE, HANDLE));
            let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
                NSPanel::alloc(main),
                area,
                // The app in front stays there.
                NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                NSBackingStoreType::Buffered,
                false,
            );
            let handle = Handle::alloc(main).set_ivars(Load::default());
            // SAFETY: plain NSView init on a freshly allocated object.
            let handle: Retained<Handle> = unsafe { msg_send![super(handle), init] };
            // SAFETY: we keep a reference of our own, so closing must not release it.
            unsafe { panel.setReleasedWhenClosed(false) };
            panel.setContentView(Some(&handle));
            panel.setOpaque(false);
            panel.setBackgroundColor(Some(&NSColor::clearColor()));
            panel.setHasShadow(false);
            panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
            panel.setHidesOnDeactivate(false);
            // Otherwise clicks go through what is transparent.
            panel.setIgnoresMouseEvents(false);
            panel.setLevel(NSScreenSaverWindowLevel);
            panel.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
            MainThreadBound::new((panel, handle), main)
        });
        parts.get(main)
    }

    /// Puts an invisible window over everything at this point, in points on all displays together. A click there starts to
    /// drag `files`. Without any, whatever is dropped there ends its drag.
    pub fn cover(&self, (x, y): (f64, f64), files: &[PathBuf]) -> Result<()> {
        run_on_main(|main| {
            let (panel, handle) = self.parts(main);
            handle.ivars().files.replace(files.to_vec());
            let at = from_top(main, (x, y))?;
            panel.setFrameOrigin(CGPoint::new(at.x - HANDLE / 2.0, at.y - HANDLE / 2.0));
            panel.orderFrontRegardless();
            Ok(())
        })
    }

    /// Whether a click at this point reaches our window. macOS needs a moment.
    pub fn covers(&self, at: (f64, f64)) -> Result<bool> {
        run_on_main(|main| {
            let (panel, _) = self.parts(main);
            let at = from_top(main, at)?;
            let front = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(at, 0, main);
            Ok(front == panel.windowNumber())
        })
    }

    /// Takes the window away. A drag goes on.
    pub fn uncover(&self) {
        run_on_main(|main| {
            let (panel, handle) = self.parts(main);
            handle.ivars().files.take();
            panel.orderOut(None);
        });
    }

    /// Whether our files are being dragged.
    pub fn is_dragging(&self) -> bool {
        run_on_main(|main| self.parts(main).1.ivars().dragging.get())
    }
}

/// AppKit counts from the bottom of the first screen, everything else from its top.
fn from_top(main: MainThreadMarker, (x, y): (f64, f64)) -> Result<CGPoint> {
    let first = NSScreen::screens(main).firstObject();
    let height = first.context("there is no screen")?.frame().size.height;
    Ok(CGPoint::new(x, height - y))
}

/// Puts one of the files at a path, and returns once it is there.
pub type Write = Arc<dyn Fn(usize, &Path) -> Result<()> + Send + Sync>;

/// Files on another Mac that the user can drag into this Mac's apps.
pub struct Offer {
    /// The name of each, and whether it is a folder.
    pub items: Vec<(String, bool)>,
    /// Runs on other threads, for several of them at the same time.
    pub write: Write,
}

pub(crate) struct File {
    number: usize,
    name: String,
    write: Write,
    queue: Retained<NSOperationQueue>,
}

define_class!(
    /// Makes one of the files when the app where it was dropped asks for it.
    // SAFETY: NSObject has no subclassing requirements, and Promise does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = File]
    pub(crate) struct Promise;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Promise {}

    // SAFETY: the signatures match NSFilePromiseProviderDelegate.
    unsafe impl NSFilePromiseProviderDelegate for Promise {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn name(&self, _: &NSFilePromiseProvider, _: &NSString) -> Retained<NSString> {
            NSString::from_str(&self.ivars().name)
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write(
            &self,
            _: &NSFilePromiseProvider,
            to: &NSURL,
            done: &DynBlock<dyn Fn(*mut NSError)>,
        ) {
            // The next drag may replace us.
            let _keep = self.retain();
            let File { number, write, .. } = self.ivars();
            let to = to.path().context("not a place for a file");
            match to.and_then(|to| write(*number, Path::new(&to.to_string()))) {
                Ok(()) => done.call((std::ptr::null_mut(),)),
                Err(e) => {
                    tracing::warn!("could not drop a file: {e:#}");
                    // SAFETY: there is no dictionary whose types could be wrong.
                    let error = unsafe {
                        NSError::errorWithDomain_code_userInfo(ns_string!("Porthole"), 1, None)
                    };
                    done.call((Retained::as_ptr(&error).cast_mut(),));
                }
            }
        }

        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn queue(&self, _: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            self.ivars().queue.clone()
        }
    }
);

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Source does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct Source;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Source {}

    // SAFETY: the signature matches NSDraggingSource.
    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn allowed(&self, _: &NSDraggingSession, at: NSDraggingContext) -> NSDragOperation {
            if at == NSDraggingContext::OutsideApplication {
                NSDragOperation::Copy
            } else {
                NSDragOperation::None
            }
        }
    }
);

/// Goes on with a drag that began on the other Mac, from the mouse in `event`. Returns what must live until everything was
/// dropped and written.
pub(crate) fn drag_out(
    main: MainThreadMarker,
    view: &NSView,
    event: &NSEvent,
    offer: Offer,
) -> Vec<Retained<Promise>> {
    let queue = NSOperationQueue::new();
    let at = view.convertPoint_fromView(event.locationInWindow(), None);
    let corner = CGPoint::new(at.x - ICON / 2.0, at.y - ICON / 2.0);
    let frame = CGRect::new(corner, CGSize::new(ICON, ICON));
    // SAFETY: immutable string constants exported by AppKit.
    let pictures = unsafe { [NSImageNameMultipleDocuments, NSImageNameFolder] };
    let [file, folder] = pictures.map(NSImage::imageNamed);
    let mut promises = Vec::new();
    let mut items = Vec::new();
    for (number, (name, is_folder)) in offer.items.into_iter().enumerate() {
        let promise = Promise::alloc().set_ivars(File {
            number,
            name,
            write: offer.write.clone(),
            queue: queue.clone(),
        });
        // SAFETY: plain NSObject init on a freshly allocated object.
        let promise: Retained<Promise> = unsafe { msg_send![super(promise), init] };
        let kind = if is_folder {
            ns_string!("public.folder")
        } else {
            ns_string!("public.data")
        };
        let provider = NSFilePromiseProvider::initWithFileType_delegate(
            NSFilePromiseProvider::alloc(),
            kind,
            ProtocolObject::from_ref(&*promise),
        );
        let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*provider);
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
        let picture = if is_folder { &folder } else { &file };
        // SAFETY: an image is one of the types that it can be.
        unsafe { item.setDraggingFrame_contents(frame, picture.as_deref().map(|it| it.as_ref())) };
        promises.push(promise);
        items.push(item);
    }
    let source = Source::alloc(main).set_ivars(());
    // SAFETY: plain NSObject init on a freshly allocated object.
    let source: Retained<Source> = unsafe { msg_send![super(source), init] };
    view.beginDraggingSessionWithItems_event_source(
        &NSArray::from_retained_slice(&items),
        event,
        ProtocolObject::from_ref(&*source),
    );
    promises
}

/// Moves a file or folder, also to another disk. Fails if there is something already.
pub fn move_file(from: &Path, to: &Path) -> Result<()> {
    let [from, to] = [from, to].map(|path| NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .moveItemAtPath_toPath_error(&from, &to)
        .map_err(|e| failure(&e))
}
