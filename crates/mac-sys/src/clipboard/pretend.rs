//! For tests: a Universal Clipboard that we control, in front of macOS's own clipboard service. The service then runs inside
//! this program, so the clipboard of the user stays as it is, and no other device hears of anything.

use std::{
    ffi::{CStr, c_void},
    mem,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, ClassType, DefinedClass, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool},
};
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{NSArray, NSError, NSObject, NSProcessInfo, NSString, ns_string};

use super::{Clipboard, service::find};

const USE: &CStr = c"__CFPasteboardSetRemotePasteboardClass";
const START: &CStr = c"__CFPasteboardStartInProcessServer";
const ANNOUNCE: &CStr = c"_CFPasteboardRemotePasteboardBecameAvailable";

/// The oldest macOS on which Apple's functions for tests were checked. On an older one they may take something else.
const CHECKED_FROM: isize = 27;

/// See [`use_old_way`].
pub(super) static OLD_WAY: AtomicBool = AtomicBool::new(false);

/// Whether each [`Clipboard`] made from now on does without the private functions, as on a macOS that lacks them.
pub fn use_old_way(yes: bool) {
    OLD_WAY.store(yes, Ordering::Relaxed);
}

/// What the other device answers when somebody asks for the kinds of contents.
#[derive(Debug, Clone, Copy)]
pub enum Reply {
    /// An error, after this time.
    Fails(Duration),
    /// That there is text, after this time.
    Text(Duration),
}

static REPLY: Mutex<Reply> = Mutex::new(Reply::Fails(Duration::ZERO));
static ASKED: AtomicUsize = AtomicUsize::new(0);

type Kinds = DynBlock<dyn Fn(*mut NSArray<Item>, *mut NSError)>;
type Data = DynBlock<dyn Fn(*mut AnyObject, *mut NSError)>;

/// A block that another thread calls.
struct Later(RcBlock<dyn Fn(*mut NSArray<Item>, *mut NSError)>);

// SAFETY: macOS lets the answer come on any thread.
unsafe impl Send for Later {}

fn failure() -> Retained<NSError> {
    NSError::new(-120, ns_string!("UAContinuityErrorDomain"))
}

define_class!(
    // One kind of contents, as Universal Clipboard describes it.
    // SAFETY: NSObject has no subclassing requirements, and Kind does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Retained<NSString>]
    struct Kind;

    impl Kind {
        // SAFETY: what the clipboard service calls.
        #[unsafe(method_id(type))]
        fn kind(&self) -> Retained<NSString> {
            self.ivars().clone()
        }
    }
);

define_class!(
    // One thing that was copied.
    // SAFETY: NSObject has no subclassing requirements, and Item does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Retained<NSArray<Kind>>]
    struct Item;

    impl Item {
        // SAFETY: what the clipboard service calls.
        #[unsafe(method_id(types))]
        fn kinds(&self) -> Retained<NSArray<Kind>> {
            self.ivars().clone()
        }
    }
);

impl Item {
    /// Text from another device.
    fn text() -> Retained<Self> {
        let kinds = [super::text_kind(), super::elsewhere_kind()].map(|kind| {
            let kind = Kind::alloc().set_ivars(kind.retain());
            // SAFETY: plain NSObject init.
            let kind: Retained<Kind> = unsafe { msg_send![super(kind), init] };
            kind
        });
        let item = Self::alloc().set_ivars(NSArray::from_retained_slice(&kinds));
        // SAFETY: plain NSObject init.
        unsafe { msg_send![super(item), init] }
    }
}

define_class!(
    // Has the methods of UASharedPasteboard that the service calls.
    // SAFETY: NSObject has no subclassing requirements, and OtherDevice does not implement Drop.
    #[unsafe(super(NSObject))]
    struct OtherDevice;

    impl OtherDevice {
        // SAFETY: this and the others have the signatures of UASharedPasteboard.
        #[unsafe(method_id(remotePasteboard))]
        fn remote() -> Retained<Self> {
            // SAFETY: plain NSObject init.
            unsafe { msg_send![Self::alloc(), init] }
        }

        #[unsafe(method(localPasteboardDidAddItems:forGeneration:))]
        fn items(_: &AnyObject, _: usize) {}

        #[unsafe(method(localPasteboardDidAddData:toItemAtIndex:generation:))]
        fn data(_: &AnyObject, _: usize, _: usize) {}

        #[unsafe(method(localPasteboardDidPasteGeneration:))]
        fn pasted(_: usize) {}

        #[unsafe(method(clearLocalPasteboardInformation))]
        fn clear() {}

        #[unsafe(method(requestRemotePasteboardTypesForProcess:withCompletion:))]
        fn kinds(&self, _: i32, answer: &Kinds) {
            ASKED.fetch_add(1, Ordering::Relaxed);
            let reply = *REPLY.lock().unwrap_or_else(PoisonError::into_inner);
            let answer = Later(answer.copy());
            thread::spawn(move || {
                let answer = answer;
                let (Reply::Fails(after) | Reply::Text(after)) = reply;
                thread::sleep(after);
                if let Reply::Text(_) = reply {
                    let items = NSArray::from_retained_slice(&[Item::text()]);
                    answer.0.call((Retained::as_ptr(&items).cast_mut(), std::ptr::null_mut()));
                } else {
                    let error = failure();
                    answer.0.call((std::ptr::null_mut(), Retained::as_ptr(&error).cast_mut()));
                }
            });
        }

        #[unsafe(method(requestRemotePasteboardDataForProcess:withCompletion:))]
        fn contents(&self, _: i32, answer: &Data) {
            let error = failure();
            answer.call((std::ptr::null_mut(), Retained::as_ptr(&error).cast_mut()));
        }
    }
);

/// The other device.
pub struct UniversalClipboard {
    announce: unsafe extern "C" fn(Bool),
}

impl UniversalClipboard {
    /// Whether [`UniversalClipboard::start`] was checked on a macOS as old as this one.
    pub fn is_checked_here() -> bool {
        let version = NSProcessInfo::processInfo().operatingSystemVersion();
        version.majorVersion >= CHECKED_FROM
    }

    /// From now on [`Clipboard::general`] is one that only this program knows. Call it first in `main`, as
    /// a program cannot change to it later.
    /// `None` if this macOS cannot do that.
    pub fn start() -> Result<Option<Self>> {
        let (Some(use_class), Some(start), Some(announce)) =
            (find(USE), find(START), find(ANNOUNCE))
        else {
            return Ok(None);
        };
        // SAFETY: Apple's own functions for tests, with what they take in macOS 27.3.
        let announce = unsafe {
            mem::transmute::<*mut c_void, unsafe extern "C" fn(&AnyClass)>(use_class)(
                OtherDevice::class(),
            );
            mem::transmute::<*mut c_void, unsafe extern "C" fn()>(start)();
            mem::transmute::<*mut c_void, unsafe extern "C" fn(Bool)>(announce)
        };
        let number = Clipboard::general().number().context("no clipboard")?;
        ensure!(
            number < 2,
            "this is the user's own clipboard, with number {number}"
        );
        Ok(Some(Self { announce }))
    }

    /// Something was copied on the other device, which gives this `reply` when asked for more.
    pub fn announce(&self, reply: Reply) {
        *REPLY.lock().unwrap_or_else(PoisonError::into_inner) = reply;
        // SAFETY: takes whether there is something.
        unsafe { (self.announce)(Bool::YES) };
    }

    /// It is gone.
    pub fn withdraw(&self) {
        // SAFETY: as above.
        unsafe { (self.announce)(Bool::NO) };
    }

    /// Asks for the kinds of contents, as another program might, and waits for the reply. Not for the main thread.
    pub fn ask() {
        let board = NSPasteboard::generalPasteboard();
        // Only the waiting matters. Nothing else in the test uses AppKit's clipboard meanwhile.
        drop(board.types());
    }

    /// How often somebody asked for the kinds of contents.
    pub fn asked(&self) -> usize {
        ASKED.load(Ordering::Relaxed)
    }
}
