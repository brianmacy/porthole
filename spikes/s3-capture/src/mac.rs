//! The macOS calls: displays, the test window and the measuring capture stream.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, Bool, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEventMask,
    NSScreen, NSScreenSaverWindowLevel, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{
    CFDictionary, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize, kCFBooleanTrue,
};
use objc2_core_graphics as cg;
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime};
use objc2_core_video as cv;
use objc2_foundation::{
    NSArray, NSDate, NSDefaultRunLoopMode, NSDictionary, NSError, NSNumber, NSObject,
    NSObjectProtocol, NSString, NSValue, ns_string,
};
use objc2_quartz_core::{
    CABasicAnimation, CACurrentMediaTime, CALayer, CAMediaTiming, CATransaction,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamFrameInfoDirtyRects, SCStreamFrameInfoDisplayTime, SCStreamOutput, SCStreamOutputType,
};
use s7_login::mac::{attachment, describe, frame_status, read_pixels, shareable_content, wait_for};

use crate::{
    analysis::{Area, Change, compare_row},
    config::VirtualDisplay,
};

/// Seconds on the clock that frame times use.
pub fn now() -> f64 {
    CACurrentMediaTime()
}

/// Handles app events while waiting. AppKit needs them to draw and to notice new displays.
pub fn wait(seconds: f64) -> Result<(), String> {
    let app = application()?;
    let end = NSDate::dateWithTimeIntervalSinceNow(seconds);
    // SAFETY: an immutable string constant exported by Foundation.
    let mode = unsafe { NSDefaultRunLoopMode };
    while end.timeIntervalSinceNow() > 0.0 {
        let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&end),
            mode,
            true,
        );
        if let Some(event) = event {
            app.sendEvent(&event);
        }
    }
    Ok(())
}

fn application() -> Result<Retained<NSApplication>, String> {
    let main = MainThreadMarker::new().ok_or("AppKit needs the main thread")?;
    Ok(NSApplication::sharedApplication(main))
}

/// Lets the program show windows without a Dock icon.
pub fn start_app() -> Result<(), String> {
    let app = application()?;
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    Ok(())
}

/// Shows the macOS permission prompt if Screen Recording is not allowed yet.
pub fn may_capture() -> bool {
    cg::CGRequestScreenCaptureAccess()
}

// ---------------------------------------------------------------- displays

pub fn displays() -> Result<Vec<u32>, String> {
    let mut ids = [0; 16];
    let mut count = 0;
    // SAFETY: `ids` has room for the 16 displays we ask for, and both pointers are valid.
    let error = unsafe { cg::CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut count) };
    if error != cg::CGError::Success {
        return Err(format!("could not list displays: {error:?}"));
    }
    Ok(ids[..count as usize].to_vec())
}

/// Every mode of a display as `points -> pixels @ Hz`, the current one first.
pub fn modes(display: u32) -> Vec<String> {
    let describe = |mode: &cg::CGDisplayMode| {
        format!(
            "{}x{}->{}x{}@{:.0}",
            cg::CGDisplayMode::width(Some(mode)),
            cg::CGDisplayMode::height(Some(mode)),
            cg::CGDisplayMode::pixel_width(Some(mode)),
            cg::CGDisplayMode::pixel_height(Some(mode)),
            cg::CGDisplayMode::refresh_rate(Some(mode)),
        )
    };
    let mut modes: Vec<String> = cg::CGDisplayCopyDisplayMode(display)
        .iter()
        .map(|mode| describe(mode))
        .collect();
    modes.extend(all_modes(display).iter().map(|mode| describe(mode)));
    modes
}

fn all_modes(display: u32) -> Vec<CFRetained<cg::CGDisplayMode>> {
    // SAFETY: immutable constants exported by CoreGraphics and CoreFoundation.
    let (key, yes) = unsafe {
        (
            cg::kCGDisplayShowDuplicateLowResolutionModes,
            kCFBooleanTrue,
        )
    };
    let options: Option<_> =
        yes.map(|yes| CFDictionary::<CFString, CFType>::from_slices(&[key], &[yes.as_ref()]));
    // SAFETY: the options hold the documented key with a boolean.
    let all = unsafe {
        cg::CGDisplayCopyAllDisplayModes(display, options.as_ref().map(|o| o.as_opaque()))
    };
    all.map_or_else(Vec::new, |all| {
        // SAFETY: CoreGraphics documents this array as holding CGDisplayModes.
        let all = unsafe { all.cast_unchecked::<cg::CGDisplayMode>() };
        all.iter().collect()
    })
}

/// A display without hardware. It disappears when dropped.
pub struct Virtual {
    _display: Retained<AnyObject>,
    pub id: u32,
}

impl Virtual {
    /// Switches to the requested size. macOS may start in another mode, above all with HiDPI.
    /// Call this once macOS has listed the display.
    pub fn select_mode(&self, wanted: &VirtualDisplay) -> Result<(), String> {
        let (width, height) = wanted.points();
        let mode = all_modes(self.id)
            .into_iter()
            .find(|mode| {
                let mode = Some(&**mode);
                cg::CGDisplayMode::width(mode) == width as usize
                    && cg::CGDisplayMode::height(mode) == height as usize
                    && cg::CGDisplayMode::pixel_width(mode) == wanted.width as usize
            })
            .ok_or("the display does not offer the requested mode")?;
        // SAFETY: the mode belongs to this display, and no options are passed. The change ends
        // with this process.
        match unsafe { cg::CGDisplaySetDisplayMode(self.id, Some(&mode), None) } {
            cg::CGError::Success => Ok(()),
            error => Err(format!("could not switch modes: {error:?}")),
        }
    }

    /// Makes `displays` show a copy of this one until this process ends.
    pub fn mirror_on(&self, displays: &[u32]) -> Result<(), String> {
        let check = |what: &str, error: cg::CGError| match error {
            cg::CGError::Success => Ok(()),
            error => Err(format!("{what}: {error:?}")),
        };
        let mut change: cg::CGDisplayConfigRef = std::ptr::null_mut();
        // SAFETY: `change` is a valid place for the new configuration.
        check("begin mirroring", unsafe {
            cg::CGBeginDisplayConfiguration(&mut change)
        })?;
        for display in displays {
            // SAFETY: `change` was begun above and not completed or cancelled yet.
            let error = unsafe { cg::CGConfigureDisplayMirrorOfDisplay(change, *display, self.id) };
            if let Err(e) = check("mirror a display", error) {
                // SAFETY: as above. It is not used after this.
                check(&e, unsafe { cg::CGCancelDisplayConfiguration(change) })?;
                return Err(e);
            }
        }
        // SAFETY: as above. Completing ends the use of `change`.
        check("apply mirroring", unsafe {
            cg::CGCompleteDisplayConfiguration(change, cg::CGConfigureOption::ForAppOnly)
        })
    }

    pub fn is_mirrored_on(&self, displays: &[u32]) -> bool {
        displays
            .iter()
            .all(|display| cg::CGDisplayMirrorsDisplay(*display) == self.id)
    }

    /// Private CoreGraphics classes. Their method names and types were read from the Objective-C
    /// runtime of macOS itself.
    pub fn create(wanted: &VirtualDisplay) -> Result<Self, String> {
        let class = |name: &std::ffi::CStr| {
            AnyClass::get(name).ok_or_else(|| format!("this macOS has no {name:?}"))
        };
        let descriptor_class = class(c"CGVirtualDisplayDescriptor")?;
        let settings_class = class(c"CGVirtualDisplaySettings")?;
        let mode_class = class(c"CGVirtualDisplayMode")?;
        let display_class = class(c"CGVirtualDisplay")?;
        let (width, height) = wanted.points();
        let queue = DispatchQueue::main();
        let queue: *const DispatchQueue = queue;
        // About 110 pixels per inch at 1x and 220 in HiDPI, like Apple's displays.
        let millimeters =
            |pixels: u32| f64::from(pixels) * 25.4 / (110.0 * f64::from(wanted.scale()));
        let size = CGSize::new(millimeters(wanted.width), millimeters(wanted.height));
        // SAFETY: argument and return types match the encodings that the runtime reports for these
        // methods. Each object comes from alloc and init and is retained by `Retained`.
        unsafe {
            let descriptor: Retained<AnyObject> = msg_send![descriptor_class, new];
            let _: () = msg_send![&descriptor, setName: &*NSString::from_str(&wanted.name)];
            let _: () = msg_send![&descriptor, setMaxPixelsWide: wanted.width];
            let _: () = msg_send![&descriptor, setMaxPixelsHigh: wanted.height];
            let _: () = msg_send![&descriptor, setSizeInMillimeters: size];
            let _: () = msg_send![&descriptor, setVendorID: 0x5244_u32];
            let _: () = msg_send![&descriptor, setProductID: 3_u32];
            let _: () = msg_send![&descriptor, setSerialNum: 1_u32];
            // sRGB, as on an ordinary monitor.
            let _: () = msg_send![&descriptor, setRedPrimary: CGPoint::new(0.64, 0.33)];
            let _: () = msg_send![&descriptor, setGreenPrimary: CGPoint::new(0.30, 0.60)];
            let _: () = msg_send![&descriptor, setBluePrimary: CGPoint::new(0.15, 0.06)];
            let _: () = msg_send![&descriptor, setWhitePoint: CGPoint::new(0.3127, 0.3290)];
            let _: () = msg_send![&descriptor, setDispatchQueue: queue.cast::<AnyObject>()];

            let mode: Allocated<AnyObject> = msg_send![mode_class, alloc];
            let mode: Option<Retained<AnyObject>> =
                msg_send![mode, initWithWidth: width, height: height, refreshRate: wanted.hertz];
            let mode = mode.ok_or("macOS refused the virtual mode")?;
            let settings: Retained<AnyObject> = msg_send![settings_class, new];
            let _: () = msg_send![&settings, setHiDPI: u32::from(wanted.hidpi)];
            let _: () = msg_send![&settings, setModes: &*NSArray::from_retained_slice(&[mode])];

            let display: Allocated<AnyObject> = msg_send![display_class, alloc];
            let display: Option<Retained<AnyObject>> =
                msg_send![display, initWithDescriptor: &*descriptor];
            let display = display.ok_or("macOS refused to create a virtual display")?;
            let applied: Bool = msg_send![&display, applySettings: &*settings];
            if !applied.as_bool() {
                return Err("macOS refused the virtual display's settings".into());
            }
            let id: u32 = msg_send![&display, displayID];
            Ok(Self {
                _display: display,
                id,
            })
        }
    }
}

// ---------------------------------------------------------------- test window

/// A plain window in which nothing changes until asked.
pub struct TestWindow {
    window: Retained<NSWindow>,
    layer: Retained<CALayer>,
}

impl TestWindow {
    /// With `cover` it hides everything on the display. Otherwise it is an ordinary window in the
    /// middle, a quarter of the display's size.
    pub fn show(display: u32, cover: bool) -> Result<Self, String> {
        let main = MainThreadMarker::new().ok_or("the window needs the main thread")?;
        let screen = NSScreen::screens(main)
            .iter()
            .find(|screen| {
                screen
                    .deviceDescription()
                    .objectForKey(ns_string!("NSScreenNumber"))
                    .and_then(|id| Some(id.downcast_ref::<NSNumber>()?.as_u32()))
                    == Some(display)
            })
            .ok_or("AppKit does not list this display")?;
        let mut frame = screen.frame();
        if !cover {
            frame.size.width /= 2.0;
            frame.size.height /= 2.0;
            frame.origin.x += frame.size.width / 2.0;
            frame.origin.y += frame.size.height / 2.0;
        }
        // SAFETY: standard initializer on a fresh allocation, on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we own the window through `Retained`, so AppKit must not release it on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setBackgroundColor(Some(&NSColor::blackColor()));
        if cover {
            // Above the menu bar and its clock, so only our own drawing changes.
            window.setLevel(NSScreenSaverWindowLevel);
        }
        let view = window.contentView().ok_or("the window has no view")?;
        view.setWantsLayer(true);
        let layer = view.layer().ok_or("the window has no layer")?;
        window.orderFrontRegardless();
        Ok(Self { window, layer })
    }

    /// Blocks of many sizes that keep moving. The window server animates them by itself.
    pub fn start_motion(&self) {
        const BLOCKS: u32 = 24;
        let size = self.layer.bounds().size;
        let lane = size.height / f64::from(BLOCKS);
        for i in 0..BLOCKS {
            let n = f64::from(i);
            let side = 3.0 + n * lane / f64::from(BLOCKS);
            let y = (n + 0.5) * lane;
            let block = CALayer::new();
            block.setFrame(CGRect::new(
                CGPoint::new(0.0, y - side / 2.0),
                CGSize::new(side, side),
            ));
            let hue = n / f64::from(BLOCKS);
            let color = NSColor::colorWithHue_saturation_brightness_alpha(hue, 0.8, 1.0, 1.0);
            block.setBackgroundColor(Some(&color.CGColor()));
            let animation = CABasicAnimation::animationWithKeyPath(Some(ns_string!("position.x")));
            let (from, to) = (side / 2.0, size.width - side / 2.0);
            // SAFETY: `position.x` takes numbers.
            unsafe {
                animation.setFromValue(Some(&NSNumber::new_f64(from)));
                animation.setToValue(Some(&NSNumber::new_f64(to)));
            }
            animation.setDuration(1.5 + n * 0.13);
            animation.setAutoreverses(true);
            animation.setRepeatCount(f32::INFINITY);
            block.addAnimation_forKey(&animation, None);
            self.layer.addSublayer(&block);
        }
        CATransaction::flush();
    }

    /// Small squares in up to two opposite corners, like a blinking cursor and a clock.
    pub fn corner_squares(&self, count: usize) -> Vec<Retained<CALayer>> {
        const SIDE: f64 = 16.0;
        let size = self.layer.bounds().size;
        let corners = [
            CGPoint::new(100.0, 100.0),
            CGPoint::new(size.width - 100.0 - SIDE, size.height - 100.0 - SIDE),
        ];
        corners[..count]
            .iter()
            .map(|corner| {
                let square = CALayer::new();
                square.setFrame(CGRect::new(*corner, CGSize::new(SIDE, SIDE)));
                self.layer.addSublayer(&square);
                square
            })
            .collect()
    }

    /// Paints the whole window at once and returns when that was handed to the window server.
    pub fn paint(&self, light: bool) -> f64 {
        paint(std::slice::from_ref(&self.layer), light)
    }
}

/// Paints layers without animation.
pub fn paint(layers: &[Retained<CALayer>], light: bool) -> f64 {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    let color = if light {
        NSColor::whiteColor()
    } else {
        NSColor::blackColor()
    };
    for layer in layers {
        layer.setBackgroundColor(Some(&color.CGColor()));
    }
    let at = now();
    CATransaction::commit();
    CATransaction::flush();
    at
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        self.window.close();
    }
}

// ---------------------------------------------------------------- capture

/// One frame that contained a new picture.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    /// When the window server showed it, and when we got it.
    pub displayed: f64,
    pub arrived: f64,
    /// Whether the middle of the screen was light.
    pub light: bool,
    pub change: Change,
    pub areas: usize,
    /// Deliveries without a new picture since the previous one: idle, then any other status.
    pub skipped: (u64, u64),
}

#[derive(Default)]
pub struct Delivered {
    pub frames: Vec<Seen>,
    pub idle: u64,
    pub other: u64,
    pub problem: Option<String>,
    skipped: (u64, u64),
    /// The last frame's pixels, kept only while comparing.
    last: Vec<u8>,
}

struct Shared {
    compare: bool,
    delivered: Mutex<Delivered>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Delivered> {
        // A panic in a callback cannot leave these plain values half-written.
        self.delivered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn receive(&self, sample: &CMSampleBuffer) {
        let arrived = now();
        let status = frame_status(sample);
        let mut delivered = self.lock();
        match status {
            Some(SCFrameStatus::Complete) => match self.examine(sample, arrived, &mut delivered) {
                Ok(seen) => delivered.frames.push(seen),
                Err(problem) => delivered.problem = Some(problem),
            },
            Some(SCFrameStatus::Idle) => {
                delivered.idle += 1;
                delivered.skipped.0 += 1;
            }
            _ => {
                delivered.other += 1;
                delivered.skipped.1 += 1;
            }
        }
    }

    fn examine(
        &self,
        sample: &CMSampleBuffer,
        arrived: f64,
        delivered: &mut Delivered,
    ) -> Result<Seen, String> {
        let areas = dirty_areas(sample)?;
        let mut change = Change::default();
        let last = &mut delivered.last;
        let light = read_pixels(sample, |pixels| {
            let row_bytes = pixels.width * 4;
            let first = last.len() != row_bytes * pixels.height;
            if self.compare && first {
                *last = pixels.rows().flatten().copied().collect();
            } else if self.compare {
                for (y, (before, now)) in last.chunks_mut(row_bytes).zip(pixels.rows()).enumerate()
                {
                    compare_row(y, before, now, &areas, &mut change);
                }
            }
            pixels
                .rows()
                .nth(pixels.height / 2)
                .is_some_and(|row| row[row_bytes / 8 * 4] > 127)
        })?;
        Ok(Seen {
            displayed: display_time(sample)?,
            arrived,
            light,
            change,
            areas: areas.len(),
            skipped: std::mem::take(&mut delivered.skipped),
        })
    }
}

fn display_time(sample: &CMSampleBuffer) -> Result<f64, String> {
    // SAFETY: an immutable string constant exported by ScreenCaptureKit.
    let value = attachment(sample, unsafe { SCStreamFrameInfoDisplayTime })
        .ok_or("a frame without a display time")?;
    let ticks = value
        .downcast_ref::<NSNumber>()
        .ok_or("the display time is not a number")?
        .as_u64();
    // SAFETY: both only convert numbers.
    Ok(unsafe { CMClock::make_host_time_from_system_units(ticks).seconds() })
}

/// Apple's header promises an NSValue, but macOS 26 delivers dictionaries.
fn rectangle(value: &AnyObject) -> Option<CGRect> {
    if let Some(value) = value.downcast_ref::<NSValue>() {
        return value.get_rect();
    }
    let dictionary = value.downcast_ref::<NSDictionary>()?;
    // SAFETY: NSDictionary and CFDictionary are the same type to macOS (toll-free bridged).
    let dictionary: &CFDictionary = unsafe { &*std::ptr::from_ref(dictionary).cast() };
    let mut rect = CGRect::default();
    // SAFETY: the output pointer is valid, and the call checks the dictionary's contents.
    unsafe { cg::CGRectMakeWithDictionaryRepresentation(Some(dictionary), &mut rect) }
        .then_some(rect)
}

fn dirty_areas(sample: &CMSampleBuffer) -> Result<Vec<Area>, String> {
    // SAFETY: an immutable string constant exported by ScreenCaptureKit.
    let value = attachment(sample, unsafe { SCStreamFrameInfoDirtyRects })
        .ok_or("a frame without dirty rectangles")?;
    let values = value
        .downcast_ref::<NSArray>()
        .ok_or("the dirty rectangles are not an array")?;
    values
        .iter()
        .map(|value| {
            let rect = rectangle(&value)
                .ok_or_else(|| format!("a dirty rectangle has an unexpected type: {value:?}"))?;
            Ok(Area {
                left: rect.origin.x.floor().max(0.0) as usize,
                top: rect.origin.y.floor().max(0.0) as usize,
                right: (rect.origin.x + rect.size.width).ceil().max(0.0) as usize,
                bottom: (rect.origin.y + rect.size.height).ceil().max(0.0) as usize,
            })
        })
        .collect()
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Receiver does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Arc<Shared>]
    struct Receiver;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Receiver {}

    // SAFETY: the signature matches SCStreamOutput.
    unsafe impl SCStreamOutput for Receiver {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, _kind: SCStreamOutputType) {
            self.ivars().receive(sample);
        }
    }

    // SAFETY: the signature matches SCStreamDelegate.
    unsafe impl SCStreamDelegate for Receiver {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().lock().problem = Some(describe(error));
        }
    }
);

pub struct Capture {
    stream: Retained<SCStream>,
    shared: Arc<Shared>,
    // SCStream does not retain these.
    _receiver: Retained<Receiver>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Capture {
    /// Captures a whole display at its own pixel size. `compare` also checks the dirty rectangles
    /// against the pixels, which costs time for every frame. `fps` 0 is the display's own rate.
    pub fn start(display: u32, fps: i32, compare: bool) -> Result<Self, String> {
        let content = shareable_content()?;
        // SAFETY: plain getters on live objects.
        let target = unsafe { content.displays() }
            .iter()
            .find(|d| unsafe { d.displayID() } == display)
            .ok_or("ScreenCaptureKit does not list this display")?;
        let mode = cg::CGDisplayCopyDisplayMode(display).ok_or("the display has no mode")?;
        let shared = Arc::new(Shared {
            compare,
            delivered: Mutex::default(),
        });
        let receiver = Receiver::alloc().set_ivars(shared.clone());
        // SAFETY: plain NSObject init on a freshly allocated object.
        let receiver: Retained<Receiver> = unsafe { msg_send![super(receiver), init] };
        let queue = DispatchQueue::new("s3.frames", DispatchQueueAttr::SERIAL);
        // SAFETY: all arguments are live objects of the declared types. `receiver` and `queue` are
        // kept in `Self`, so they outlive the stream.
        let stream = unsafe {
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &target,
                &NSArray::new(),
            );
            let config = SCStreamConfiguration::new();
            config.setWidth(cg::CGDisplayMode::pixel_width(Some(&mode)));
            config.setHeight(cg::CGDisplayMode::pixel_height(Some(&mode)));
            config.setPixelFormat(cv::kCVPixelFormatType_32BGRA);
            let interval = if fps == 0 {
                CMTime::new(0, 1)
            } else {
                CMTime::new(1, fps)
            };
            config.setMinimumFrameInterval(interval);
            config.setShowsCursor(false);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*receiver)),
            );
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*receiver),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|e| describe(&e))?;
            stream
        };
        wait_for("start capture", |done| {
            // SAFETY: the block matches the declared signature and is copied by the callee.
            unsafe { stream.startCaptureWithCompletionHandler(Some(done)) }
        })?;
        Ok(Self {
            stream,
            shared,
            _receiver: receiver,
            _queue: queue,
        })
    }

    /// Forgets everything delivered so far, except the picture to compare with.
    pub fn restart_counting(&self) {
        let mut delivered = self.shared.lock();
        let last = std::mem::take(&mut delivered.last);
        *delivered = Delivered {
            last,
            ..Delivered::default()
        };
    }

    pub fn stop(self) -> Result<Delivered, String> {
        let delivered = std::mem::take(&mut *self.shared.lock());
        if let Some(problem) = delivered.problem {
            return Err(problem);
        }
        wait_for("stop capture", |done| {
            // SAFETY: as for start.
            unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) }
        })?;
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rectangles_in_both_forms() {
        let rect = CGRect::new(CGPoint::new(1.0, 2.0), CGSize::new(3.5, 4.0));
        let dictionary = cg::CGRectCreateDictionaryRepresentation(rect);
        // SAFETY: NSDictionary and CFDictionary are the same type to macOS (toll-free bridged).
        let dictionary: &NSDictionary = unsafe { &*std::ptr::from_ref(&*dictionary).cast() };
        assert_eq!(rectangle(dictionary), Some(rect));
        assert_eq!(rectangle(&NSValue::new(rect)), Some(rect));
        assert_eq!(rectangle(&NSNumber::new_i32(1)), None);
        assert_eq!(
            rectangle(&NSDictionary::<AnyObject, AnyObject>::new()),
            None
        );
    }
}
