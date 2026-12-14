//! Takes the keyboard from macOS while one of our windows has it, so that shortcuts such as Command-Space and Command-Tab
//! reach the host.

use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::c_void,
    ptr::NonNull,
    rc::Rc,
};

use dispatch2::run_on_main;
use objc2::MainThreadMarker;
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{self as cg, CGEventType as Type};

type Handler = Rc<dyn Fn(&NSEvent)>;

thread_local! {
    /// Used only on the main thread. Stays until the program ends.
    static TAP: OnceCell<CFRetained<CFMachPort>> = const { OnceCell::new() };
    /// Whether the user wants that.
    static WANTED: Cell<bool> = const { Cell::new(false) };
    /// Who has the keyboard.
    static OWNER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// Whether macOS's own shortcuts go to our windows too, from the next time that one gets the keyboard. At first they do
/// not. This needs the Accessibility permission.
pub fn take_shortcuts(take: bool) {
    run_on_main(|_| WANTED.set(take));
}

/// `handler` gets every key from now on, if the user wants that and macOS allows it. Otherwise macOS keeps its own
/// shortcuts, and the window gets all other keys as usual.
pub(crate) fn take(_: MainThreadMarker, handler: Handler) {
    if !WANTED.get() {
        return;
    }
    OWNER.set(Some(handler));
    TAP.with(|cell| {
        if cell.get().is_none()
            && let Some(tap) = new_tap()
        {
            // It was empty just now, and only this thread comes here.
            let _ = cell.set(tap);
        }
    });
    enable(true);
}

pub(crate) fn give_back(_: MainThreadMarker) {
    enable(false);
    OWNER.set(None);
}

fn enable(enable: bool) {
    TAP.with(|cell| {
        if let Some(tap) = cell.get() {
            cg::CGEvent::tap_enable(tap, enable);
        }
    });
}

/// `None` without the permission.
fn new_tap() -> Option<CFRetained<CFMachPort>> {
    let kinds = [Type::KeyDown, Type::KeyUp, Type::FlagsChanged];
    let mask = kinds.iter().fold(0, |mask, kind| mask | 1_u64 << kind.0);
    // SAFETY: the callback has the declared signature and ignores its context.
    let tap = unsafe {
        cg::CGEvent::tap_create(
            cg::CGEventTapLocation::SessionEventTap,
            cg::CGEventTapPlacement::HeadInsertEventTap,
            cg::CGEventTapOptions::Default,
            mask,
            Some(on_key),
            std::ptr::null_mut(),
        )
    }?;
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
    // SAFETY: an immutable constant.
    let modes = unsafe { kCFRunLoopCommonModes };
    // So the callback runs on the main thread.
    CFRunLoop::main()?.add_source(Some(&source), modes);
    Some(tap)
}

/// Returns null for events that nobody else on this Mac may see.
unsafe extern "C-unwind" fn on_key(
    _: cg::CGEventTapProxy,
    kind: Type,
    event: NonNull<cg::CGEvent>,
    _: *mut c_void,
) -> *mut cg::CGEvent {
    let Some(owner) = OWNER.with_borrow(Clone::clone) else {
        return event.as_ptr();
    };
    if kind == Type::TapDisabledByTimeout {
        // This program was busy for too long. macOS passed the keys on meanwhile.
        enable(true);
        return event.as_ptr();
    }
    if ![Type::KeyDown, Type::KeyUp, Type::FlagsChanged].contains(&kind) {
        return event.as_ptr();
    }
    // SAFETY: macOS passes a valid event that lives for the call.
    let Some(event) = NSEvent::eventWithCGEvent(unsafe { event.as_ref() }) else {
        return event.as_ptr();
    };
    owner(&event);
    std::ptr::null_mut()
}
