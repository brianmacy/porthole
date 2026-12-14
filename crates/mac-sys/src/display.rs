//! Displays, and a virtual one for Macs without a screen. See ADR 0005.

use std::{
    ffi::CStr,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use dispatch2::{DispatchQueue, MainThreadBound, run_on_main};
use objc2::{
    MainThreadMarker, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, Bool},
};
use objc2_core_foundation::{
    CFDictionary, CFRetained, CFString, CFType, CGPoint, CGSize, kCFBooleanTrue,
};
use objc2_core_graphics as cg;
use objc2_foundation::{NSArray, NSString};

/// How long macOS may take to notice a display or a new size.
const SETTLE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
const MAX_DISPLAYS: u32 = 32;
/// Every new display starts with this many pixels, which macOS remembers as a Retina display. Any other first size would
/// have twice as many points for a moment, and apps would save window positions that are off the real screen.
const FIRST_SIZE: (usize, usize) = (2560, 1600);

/// Displays that show something now.
pub fn active() -> Result<Vec<u32>> {
    let mut ids = [0; MAX_DISPLAYS as usize];
    let mut count = 0;
    // SAFETY: `ids` has room for the displays we ask for, and both pointers are valid.
    let error = unsafe { cg::CGGetActiveDisplayList(MAX_DISPLAYS, ids.as_mut_ptr(), &mut count) };
    check("list displays", error)?;
    Ok(ids[..count as usize].to_vec())
}

/// Pixels of a display's current mode.
pub fn pixels(display: u32) -> Option<(usize, usize)> {
    let mode = cg::CGDisplayCopyDisplayMode(display)?;
    Some((
        cg::CGDisplayMode::pixel_width(Some(&mode)),
        cg::CGDisplayMode::pixel_height(Some(&mode)),
    ))
}

/// Top left corner of a display, in points on all displays together.
pub fn origin(display: u32) -> (f64, f64) {
    let origin = cg::CGDisplayBounds(display).origin;
    (origin.x, origin.y)
}

/// Makes `copies` show what `original` shows, until this program ends or `original` is gone.
pub fn mirror(original: u32, copies: &[u32]) -> Result<()> {
    configure(cg::CGConfigureOption::ForAppOnly, |change| {
        for copy in copies {
            // SAFETY: `configure` passes a configuration that was begun.
            let error = unsafe { cg::CGConfigureDisplayMirrorOfDisplay(change, *copy, original) };
            check("mirror a display", error)?;
        }
        Ok(())
    })
}

/// Applies all changes of `prepare` at once, or none of them.
fn configure(
    option: cg::CGConfigureOption,
    prepare: impl FnOnce(cg::CGDisplayConfigRef) -> Result<()>,
) -> Result<()> {
    let mut change: cg::CGDisplayConfigRef = std::ptr::null_mut();
    // SAFETY: `change` is a valid place for the new configuration.
    check("begin a display change", unsafe {
        cg::CGBeginDisplayConfiguration(&mut change)
    })?;
    if let Err(e) = prepare(change) {
        // SAFETY: `change` was begun above and not completed or cancelled yet. It is not used after this.
        check("cancel a display change", unsafe {
            cg::CGCancelDisplayConfiguration(change)
        })?;
        return Err(e);
    }
    // SAFETY: as above. Completing ends the use of `change`.
    check("apply a display change", unsafe {
        cg::CGCompleteDisplayConfiguration(change, option)
    })
}

fn check(what: &str, error: cg::CGError) -> Result<()> {
    match error {
        cg::CGError::Success => Ok(()),
        error => Err(anyhow!("{what}: {error:?}")),
    }
}

fn until(what: &str, mut ready: impl FnMut() -> Result<bool>) -> Result<()> {
    let started = Instant::now();
    while !ready()? {
        ensure!(started.elapsed() < SETTLE, "macOS did not {what}");
        thread::sleep(POLL);
    }
    Ok(())
}

/// A display without hardware. It disappears when dropped. Needs [`crate::app`] to handle events, and must not be
/// used on the main thread, because it waits for that one.
pub struct Virtual {
    display: MainThreadBound<Retained<AnyObject>>,
    /// For the other functions here.
    pub id: u32,
    hertz: f64,
}

impl Virtual {
    /// Creates a display that can have up to `max` pixels and shows `hertz` pictures per second, and waits until macOS uses
    /// it. [`Virtual::resize`] gives it the right size.
    ///
    /// Uses private CoreGraphics classes. Their method names and types were read from the Objective-C runtime of
    /// macOS itself.
    pub fn create(name: &str, max: (usize, usize), hertz: f64) -> Result<Self> {
        let max = (u32::try_from(max.0)?, u32::try_from(max.1)?);
        let display = run_on_main(|main| Self::create_on(main, name, max, hertz))?;
        display.change(FIRST_SIZE, cg::CGConfigureOption::Permanently)?;
        Ok(display)
    }

    fn create_on(
        main: MainThreadMarker,
        name: &str,
        (width, height): (u32, u32),
        hertz: f64,
    ) -> Result<Self> {
        let descriptor_class = class(c"CGVirtualDisplayDescriptor")?;
        let display_class = class(c"CGVirtualDisplay")?;
        let queue: *const DispatchQueue = DispatchQueue::main();
        // 220 pixels per inch, like Apple's displays.
        let millimeters = |pixels: u32| f64::from(pixels) * 25.4 / 220.0;
        let size = CGSize::new(millimeters(width), millimeters(height));
        // SAFETY: argument and return types match the encodings that the runtime reports for these methods. Each
        // object comes from alloc and init and is retained by `Retained`.
        unsafe {
            let descriptor: Retained<AnyObject> = msg_send![descriptor_class, new];
            let _: () = msg_send![&descriptor, setName: &*NSString::from_str(name)];
            let _: () = msg_send![&descriptor, setMaxPixelsWide: width];
            let _: () = msg_send![&descriptor, setMaxPixelsHigh: height];
            let _: () = msg_send![&descriptor, setSizeInMillimeters: size];
            let _: () = msg_send![&descriptor, setVendorID: 0x5244_u32];
            let _: () = msg_send![&descriptor, setProductID: 1_u32];
            // Always the same, so that macOS recognizes the display and puts windows back.
            let _: () = msg_send![&descriptor, setSerialNum: 1_u32];
            // sRGB, as on an ordinary monitor.
            let _: () = msg_send![&descriptor, setRedPrimary: CGPoint::new(0.64, 0.33)];
            let _: () = msg_send![&descriptor, setGreenPrimary: CGPoint::new(0.30, 0.60)];
            let _: () = msg_send![&descriptor, setBluePrimary: CGPoint::new(0.15, 0.06)];
            let _: () = msg_send![&descriptor, setWhitePoint: CGPoint::new(0.3127, 0.3290)];
            let _: () = msg_send![&descriptor, setDispatchQueue: queue.cast::<AnyObject>()];
            let display: Allocated<AnyObject> = msg_send![display_class, alloc];
            let display: Option<Retained<AnyObject>> =
                msg_send![display, initWithDescriptor: &*descriptor];
            let display = display.context("macOS refused to create a virtual display")?;
            let id: u32 = msg_send![&display, displayID];
            Ok(Self {
                display: MainThreadBound::new(display, main),
                id,
                hertz,
            })
        }
    }

    /// Switches to a size in pixels, if necessary, and waits until macOS uses it. Everything is drawn at twice the size, as on a
    /// Retina display.
    pub fn resize(&self, width: usize, height: usize) -> Result<()> {
        self.change((width, height), cg::CGConfigureOption::ForAppOnly)
    }

    fn change(&self, (width, height): (usize, usize), option: cg::CGConfigureOption) -> Result<()> {
        if pixels(self.id) != Some((width, height)) {
            let points = (u32::try_from(width / 2)?, u32::try_from(height / 2)?);
            run_on_main(|main| self.offer(main, points))?;
        }
        until("list the virtual display", || {
            Ok(active()?.contains(&self.id))
        })?;
        // macOS may start in another mode.
        let mut refused = None;
        let switched = until("offer the size", || {
            let Some(mode) = find_mode(self.id, width, height) else {
                return Ok(false);
            };
            // For a moment, macOS may still list a size that it no longer has.
            refused = configure(option, |change| {
                // SAFETY: `configure` passes a configuration that was begun, the mode belongs to this display, and no
                // options are passed.
                let error = unsafe {
                    cg::CGConfigureDisplayWithDisplayMode(change, self.id, Some(&mode), None)
                };
                check("switch the virtual display's size", error)
            })
            .err();
            Ok(refused.is_none())
        });
        switched.map_err(|e| refused.unwrap_or(e))?;
        until("switch to the size", || {
            Ok(pixels(self.id) == Some((width, height)))
        })
    }

    /// Replaces the sizes that the display offers.
    fn offer(&self, main: MainThreadMarker, (width, height): (u32, u32)) -> Result<()> {
        let settings_class = class(c"CGVirtualDisplaySettings")?;
        let mode_class = class(c"CGVirtualDisplayMode")?;
        // SAFETY: as in `create_on`.
        let applied: Bool = unsafe {
            let mode: Allocated<AnyObject> = msg_send![mode_class, alloc];
            let mode: Option<Retained<AnyObject>> =
                msg_send![mode, initWithWidth: width, height: height, refreshRate: self.hertz];
            let mode = mode.context("macOS refused the virtual display's size")?;
            let settings: Retained<AnyObject> = msg_send![settings_class, new];
            let _: () = msg_send![&settings, setHiDPI: 1_u32];
            let _: () = msg_send![&settings, setModes: &*NSArray::from_retained_slice(&[mode])];
            msg_send![self.display.get(main), applySettings: &*settings]
        };
        if !applied.as_bool() {
            bail!("macOS refused the virtual display's settings");
        }
        Ok(())
    }
}

fn class(name: &CStr) -> Result<&'static AnyClass> {
    AnyClass::get(name).with_context(|| format!("this macOS has no {name:?}"))
}

/// The HiDPI mode with this many pixels.
fn find_mode(display: u32, width: usize, height: usize) -> Option<CFRetained<cg::CGDisplayMode>> {
    // SAFETY: immutable constants exported by CoreGraphics and CoreFoundation.
    let (key, yes) = unsafe {
        (
            cg::kCGDisplayShowDuplicateLowResolutionModes,
            kCFBooleanTrue,
        )
    };
    let options = CFDictionary::<CFString, CFType>::from_slices(&[key], &[yes?.as_ref()]);
    // SAFETY: the options hold the documented key with a boolean.
    let all = unsafe { cg::CGDisplayCopyAllDisplayModes(display, Some(options.as_opaque())) }?;
    // SAFETY: CoreGraphics documents this array as holding CGDisplayModes.
    let all = unsafe { all.cast_unchecked::<cg::CGDisplayMode>() };
    all.iter().find(|mode| {
        let mode = Some(&**mode);
        cg::CGDisplayMode::pixel_width(mode) == width
            && cg::CGDisplayMode::pixel_height(mode) == height
            && cg::CGDisplayMode::width(mode) == width / 2
            && cg::CGDisplayMode::height(mode) == height / 2
    })
}
