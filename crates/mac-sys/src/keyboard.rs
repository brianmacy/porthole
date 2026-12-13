//! Takes the keyboard from macOS while our window has it, so that shortcuts such as Command-Space and Command-Tab reach
//! the host.

use std::{cell::OnceCell, ffi::c_void, ptr::NonNull};

use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{self as cg, CGEventType as Type};

type Handler = Box<dyn Fn(&NSEvent)>;

/// Needs the Accessibility permission. Without it, macOS keeps its own shortcuts and the window gets all other keys as
/// usual.
pub(crate) struct Keyboard(&'static Grab);

struct Grab {
    handler: Handler,
    tap: OnceCell<CFRetained<CFMachPort>>,
}

impl Keyboard {
    /// `handler` gets every key while the keyboard is taken. Make only one, because it stays until the program ends.
    pub(crate) fn new(handler: impl Fn(&NSEvent) + 'static) -> Self {
        Self(Box::leak(Box::new(Grab {
            handler: Box::new(handler),
            tap: OnceCell::new(),
        })))
    }

    /// Call on the main thread.
    pub(crate) fn take(&self) {
        if self.0.tap.get().is_none()
            && let Some(tap) = self.tap()
        {
            // It was empty just now, and only the main thread comes here.
            let _ = self.0.tap.set(tap);
        }
        self.enable(true);
    }

    pub(crate) fn give_back(&self) {
        self.enable(false);
    }

    fn enable(&self, enable: bool) {
        if let Some(tap) = self.0.tap.get() {
            cg::CGEvent::tap_enable(tap, enable);
        }
    }

    /// `None` without the permission.
    fn tap(&self) -> Option<CFRetained<CFMachPort>> {
        let kinds = [Type::KeyDown, Type::KeyUp, Type::FlagsChanged];
        let mask = kinds.iter().fold(0, |mask, kind| mask | 1_u64 << kind.0);
        // SAFETY: the callback has the declared signature, and the context is never freed or changed except through its
        // cell, on the main thread, where the callback runs too.
        let tap = unsafe {
            cg::CGEvent::tap_create(
                cg::CGEventTapLocation::SessionEventTap,
                cg::CGEventTapPlacement::HeadInsertEventTap,
                cg::CGEventTapOptions::Default,
                mask,
                Some(on_key),
                std::ptr::from_ref(self.0).cast_mut().cast(),
            )
        }?;
        let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
        // SAFETY: an immutable constant.
        let modes = unsafe { kCFRunLoopCommonModes };
        CFRunLoop::main()?.add_source(Some(&source), modes);
        Some(tap)
    }
}

/// Returns null for events that nobody else on this Mac may see.
unsafe extern "C-unwind" fn on_key(
    _: cg::CGEventTapProxy,
    kind: Type,
    event: NonNull<cg::CGEvent>,
    grab: *mut c_void,
) -> *mut cg::CGEvent {
    // SAFETY: this is the context from `tap`, which lives as long as the program.
    let grab = unsafe { &*grab.cast::<Grab>() };
    if kind == Type::TapDisabledByTimeout {
        // This program was busy for too long. macOS passed the keys on meanwhile.
        if let Some(tap) = grab.tap.get() {
            cg::CGEvent::tap_enable(tap, true);
        }
        return event.as_ptr();
    }
    if ![Type::KeyDown, Type::KeyUp, Type::FlagsChanged].contains(&kind) {
        return event.as_ptr();
    }
    // SAFETY: macOS passes a valid event that lives for the call.
    let Some(event) = NSEvent::eventWithCGEvent(unsafe { event.as_ref() }) else {
        return event.as_ptr();
    };
    (grab.handler)(&event);
    std::ptr::null_mut()
}
