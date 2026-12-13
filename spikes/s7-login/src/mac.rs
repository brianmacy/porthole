//! Every macOS call the spike makes. The only module with `unsafe`.

use std::{
    ffi::{CStr, c_void},
    ptr::NonNull,
    slice,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    time::{Duration, Instant},
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::{
    AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor,
    NSFloatingWindowLevel, NSScreen, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CFDictionary, CGPoint};
use objc2_core_graphics as cg;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video as cv;
use objc2_foundation::{
    NSArray, NSDate, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSRunLoop, NSSize, NSString,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};

use serde::Deserialize;

use crate::{config::Spot, image::Frame, lock_test::Sighting};

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- session

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    LoginPage,
    Locked,
    Unlocked,
    /// No window server session, or it did not say.
    Unknown,
}

pub fn screen_state() -> Screen {
    let Some(session) = cg::CGSessionCopyCurrentDictionary() else {
        // User agents never run as root, so root without a session can only be the login page.
        return if effective_uid() == 0 {
            Screen::LoginPage
        } else {
            Screen::Unknown
        };
    };
    let session = as_ns_dictionary(&session);
    if flag(session, "kCGSessionLoginDoneKey") != Some(true) {
        return Screen::LoginPage;
    }
    // Undocumented key: present and true only while the screen is locked.
    match flag(session, "CGSSessionScreenIsLocked") {
        Some(true) => Screen::Locked,
        _ => Screen::Unlocked,
    }
}

pub fn effective_uid() -> u32 {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// Session facts for the log. Leaves out the user's name.
pub fn describe_session() -> String {
    let Some(session) = cg::CGSessionCopyCurrentDictionary() else {
        return "none".into();
    };
    let session = as_ns_dictionary(&session);
    let user = session
        .objectForKey(&NSString::from_str("kCGSSessionUserIDKey"))
        .and_then(|v| Some(v.downcast_ref::<NSNumber>()?.as_i64()));
    format!(
        "uid={user:?} on_console={:?} login_done={:?} locked={:?}",
        flag(session, "kCGSSessionOnConsoleKey"),
        flag(session, "kCGSessionLoginDoneKey"),
        flag(session, "CGSSessionScreenIsLocked"),
    )
}

fn as_ns_dictionary(dictionary: &CFDictionary) -> &NSDictionary<NSString, AnyObject> {
    // SAFETY: CFDictionary and NSDictionary are toll-free bridged, and both callers pass
    // dictionaries that Apple documents as having string keys.
    unsafe { &*std::ptr::from_ref(dictionary).cast() }
}

fn flag(dictionary: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<bool> {
    let value = dictionary.objectForKey(&NSString::from_str(key))?;
    Some(value.downcast_ref::<NSNumber>()?.as_bool())
}

// ---------------------------------------------------------------- permissions

pub struct Permissions {
    pub screen: bool,
    pub input: bool,
}

pub fn permissions() -> Permissions {
    Permissions {
        screen: cg::CGPreflightScreenCaptureAccess(),
        input: cg::CGPreflightPostEventAccess(),
    }
}

/// Shows the macOS permission prompts for anything not yet granted.
pub fn request_permissions() -> Permissions {
    Permissions {
        screen: cg::CGRequestScreenCaptureAccess(),
        input: cg::CGRequestPostEventAccess(),
    }
}

// ---------------------------------------------------------------- input

pub fn press_key(code: u16) -> Result<(), String> {
    for down in [true, false] {
        let event = cg::CGEvent::new_keyboard_event(None, code, down)
            .ok_or("could not create a keyboard event")?;
        cg::CGEvent::post(cg::CGEventTapLocation::HIDEventTap, Some(&event));
    }
    Ok(())
}

pub fn move_pointer(spot: Spot) -> Result<(), String> {
    post_mouse(cg::CGEventType::MouseMoved, to_point(spot))
}

pub fn click(spot: Spot) -> Result<(), String> {
    let point = to_point(spot);
    post_mouse(cg::CGEventType::MouseMoved, point)?;
    post_mouse(cg::CGEventType::LeftMouseDown, point)?;
    post_mouse(cg::CGEventType::LeftMouseUp, point)
}

/// Distance in points between the pointer and `spot`.
pub fn pointer_error(spot: Spot) -> Result<f64, String> {
    let event = cg::CGEvent::new(None).ok_or("could not read the pointer position")?;
    let (at, want) = (cg::CGEvent::location(Some(&event)), to_point(spot));
    Ok((at.x - want.x).hypot(at.y - want.y))
}

fn to_point(spot: Spot) -> CGPoint {
    let bounds = cg::CGDisplayBounds(cg::CGMainDisplayID());
    CGPoint {
        x: bounds.origin.x + bounds.size.width * spot.x,
        y: bounds.origin.y + bounds.size.height * spot.y,
    }
}

fn post_mouse(kind: cg::CGEventType, point: CGPoint) -> Result<(), String> {
    let event = cg::CGEvent::new_mouse_event(None, kind, point, cg::CGMouseButton::Left)
        .ok_or("could not create a mouse event")?;
    cg::CGEvent::post(cg::CGEventTapLocation::HIDEventTap, Some(&event));
    Ok(())
}

// ---------------------------------------------------------------- lock

const KEY_Q: u16 = 12;

/// Control-Command-Q, the standard Lock Screen shortcut.
pub fn press_lock_shortcut() -> Result<(), String> {
    for down in [true, false] {
        let event = cg::CGEvent::new_keyboard_event(None, KEY_Q, down)
            .ok_or("could not create a keyboard event")?;
        let flags = cg::CGEventFlags::MaskControl | cg::CGEventFlags::MaskCommand;
        cg::CGEvent::set_flags(Some(&event), flags);
        cg::CGEvent::post(cg::CGEventTapLocation::HIDEventTap, Some(&event));
    }
    Ok(())
}

/// Locks through an undocumented function, to compare with the shortcut.
pub fn private_lock() -> Result<(), String> {
    const LIBRARY: &CStr = c"/System/Library/PrivateFrameworks/login.framework/login";
    // SAFETY: both strings are NUL-terminated; the library stays loaded for the process lifetime.
    let function = unsafe {
        let library = libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_LAZY);
        if library.is_null() {
            return Err("login.framework did not load".into());
        }
        libc::dlsym(library, c"SACLockScreenImmediate".as_ptr())
    };
    if function.is_null() {
        return Err("SACLockScreenImmediate not found".into());
    }
    // SAFETY: undocumented, so this signature is an assumption: no arguments, returns a status.
    let status = unsafe {
        let call: extern "C" fn() -> i32 = std::mem::transmute(function);
        call()
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("SACLockScreenImmediate returned {status}"))
    }
}

/// Whether an opaque loginwindow window covers the whole main display.
pub fn lock_window_covers_display() -> bool {
    let options = cg::CGWindowListOption::OptionOnScreenOnly;
    let Some(list) = cg::CGWindowListCopyWindowInfo(options, cg::kCGNullWindowID) else {
        return false;
    };
    // SAFETY: CFArray and NSArray are toll-free bridged, and Apple documents this array as holding
    // one string-keyed dictionary per window.
    let list: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*std::ptr::from_ref(&*list).cast() };
    let display = cg::CGDisplayBounds(cg::CGMainDisplayID());
    list.iter().any(|window| {
        let get = |key: &str| window.objectForKey(&NSString::from_str(key));
        let owner = get("kCGWindowOwnerName").and_then(|v| v.downcast::<NSString>().ok());
        let alpha =
            get("kCGWindowAlpha").and_then(|v| Some(v.downcast_ref::<NSNumber>()?.as_f64()));
        let bounds = get("kCGWindowBounds").and_then(|v| v.downcast::<NSDictionary>().ok());
        let side = |key: &str| {
            let value = bounds.as_ref()?.objectForKey(&NSString::from_str(key))?;
            Some(value.downcast_ref::<NSNumber>()?.as_f64())
        };
        owner.is_some_and(|o| o.to_string() == "loginwindow")
            && alpha == Some(1.0)
            && side("Width") >= Some(display.size.width)
            && side("Height") >= Some(display.size.height)
    })
}

/// A magenta window in the middle of the screen.
pub struct Marker(Retained<NSWindow>);

impl Marker {
    /// `size` is the window's width and height as a share of the screen.
    pub fn show(size: f64) -> Result<Self, String> {
        let main = MainThreadMarker::new().ok_or("the marker needs the main thread")?;
        let app = NSApplication::sharedApplication(main);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let screen = NSScreen::mainScreen(main).ok_or("no screen")?.frame();
        let (width, height) = (screen.size.width * size, screen.size.height * size);
        let origin = NSPoint::new(
            screen.origin.x + (screen.size.width - width) / 2.0,
            screen.origin.y + (screen.size.height - height) / 2.0,
        );
        // SAFETY: standard initializer on a fresh allocation, on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main),
                NSRect::new(origin, NSSize::new(width, height)),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we own the window through `Retained`, so AppKit must not release it on close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setBackgroundColor(Some(&NSColor::magentaColor()));
        window.setLevel(NSFloatingWindowLevel);
        window.orderFrontRegardless();
        Ok(Self(window))
    }

    /// Lets AppKit draw while waiting.
    pub fn keep_visible(&self, time: Duration) {
        let until = NSDate::dateWithTimeIntervalSinceNow(time.as_secs_f64());
        NSRunLoop::currentRunLoop().runUntilDate(&until);
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        self.0.close();
    }
}

// ---------------------------------------------------------------- capture

/// What the stream has delivered so far.
#[derive(Default)]
pub struct Delivered {
    pub latest: Option<Frame>,
    pub complete: u64,
    pub idle: u64,
    pub other: u64,
    /// Every complete frame's arrival time and marker share, for the lock test.
    pub sightings: Vec<Sighting>,
    /// Set once the stream ends by itself.
    pub stopped: Option<String>,
    /// Set if a frame could not be read.
    pub bad_frame: Option<String>,
}

type Shared = Arc<Mutex<Delivered>>;

fn lock(shared: &Mutex<Delivered>) -> MutexGuard<'_, Delivered> {
    // A panic in a callback cannot leave these plain counters half-written.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Receiver does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Shared]
    struct Receiver;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Receiver {}

    // SAFETY: the signature matches SCStreamOutput.
    unsafe impl SCStreamOutput for Receiver {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, _kind: SCStreamOutputType) {
            let status = frame_status(sample);
            let frame = (status == Some(SCFrameStatus::Complete)).then(|| copy_frame(sample));
            let sighting = match &frame {
                Some(Ok(frame)) => Some((Instant::now(), frame.magenta_ratio())),
                _ => None,
            };
            let mut delivered = lock(self.ivars());
            delivered.sightings.extend(sighting);
            match frame {
                Some(Ok(frame)) => {
                    delivered.complete += 1;
                    delivered.latest = Some(frame);
                }
                Some(Err(error)) => delivered.bad_frame = Some(error),
                None if status == Some(SCFrameStatus::Idle) => delivered.idle += 1,
                None => delivered.other += 1,
            }
        }
    }

    // SAFETY: the signature matches SCStreamDelegate.
    unsafe impl SCStreamDelegate for Receiver {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            lock(self.ivars()).stopped = Some(describe(error));
        }
    }
);

impl Receiver {
    fn new(shared: Shared) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: plain NSObject init on a freshly allocated object.
        unsafe { msg_send![super(this), init] }
    }
}

fn frame_status(sample: &CMSampleBuffer) -> Option<SCFrameStatus> {
    // SAFETY: the sample is alive for the whole callback.
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    // SAFETY: CFArray and NSArray are toll-free bridged, and Apple documents this array as holding
    // one dictionary per sample.
    let attachments: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*std::ptr::from_ref(&*attachments).cast() };
    // SAFETY: an immutable string constant exported by ScreenCaptureKit.
    let key = unsafe { SCStreamFrameInfoStatus };
    let value = attachments.firstObject()?.objectForKey(key)?;
    Some(SCFrameStatus(value.downcast_ref::<NSNumber>()?.as_isize()))
}

fn copy_frame(sample: &CMSampleBuffer) -> Result<Frame, String> {
    // SAFETY: the sample is alive for the whole callback.
    let buffer = unsafe { sample.image_buffer() }.ok_or("complete frame without an image")?;
    let flags = cv::CVPixelBufferLockFlags::ReadOnly;
    // SAFETY: `buffer` is a valid pixel buffer; the matching unlock is below.
    let locked = unsafe { cv::CVPixelBufferLockBaseAddress(&buffer, flags) };
    if locked != 0 {
        return Err(format!("could not lock the pixel buffer: {locked}"));
    }
    let width = cv::CVPixelBufferGetWidth(&buffer);
    let height = cv::CVPixelBufferGetHeight(&buffer);
    let stride = cv::CVPixelBufferGetBytesPerRow(&buffer);
    let base: *mut c_void = cv::CVPixelBufferGetBaseAddress(&buffer);
    let frame = NonNull::new(base.cast::<u8>())
        .filter(|_| width > 0 && stride >= width * 4)
        .ok_or_else(|| "pixel buffer has no readable BGRA data".to_string())
        .map(|base| {
            // SAFETY: a locked, single-plane buffer spans `stride * height` readable bytes, and
            // nothing writes to it while we hold the read lock.
            let bytes = unsafe { slice::from_raw_parts(base.as_ptr(), stride * height) };
            let bgra = bytes
                .chunks(stride)
                .flat_map(|row| &row[..width * 4])
                .copied()
                .collect();
            Frame {
                width,
                height,
                bgra,
            }
        });
    // SAFETY: pairs with the successful lock above, with the same flags.
    let unlocked = unsafe { cv::CVPixelBufferUnlockBaseAddress(&buffer, flags) };
    if unlocked != 0 {
        return Err(format!("could not unlock the pixel buffer: {unlocked}"));
    }
    frame
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Everything on the main display.
    Display,
    /// Only windows that belong to the login page and lock screen.
    LoginWindow,
}

const LOGIN_WINDOW_ID: &str = "com.apple.loginwindow";

pub struct Capture {
    stream: Retained<SCStream>,
    shared: Shared,
    pub width: usize,
    pub height: usize,
    // SCStream does not retain these.
    _receiver: Retained<Receiver>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Capture {
    pub fn start(capture_width: usize, fps: i32, scope: Scope) -> Result<Self, String> {
        let content = shareable_content()?;
        // SAFETY: plain getters on a live object.
        let displays = unsafe { content.displays() };
        let main = cg::CGMainDisplayID();
        let display = displays
            .iter()
            // SAFETY: as above.
            .find(|d| unsafe { d.displayID() } == main)
            .or_else(|| displays.firstObject())
            .ok_or("ScreenCaptureKit reports no displays")?;
        // SAFETY: as above.
        let (w, h) = unsafe { (display.width(), display.height()) };
        let (w, h) = (w.unsigned_abs().max(1), h.unsigned_abs());
        let (width, height) = (capture_width, capture_width * h / w);

        let shared = Shared::default();
        let receiver = Receiver::new(shared.clone());
        let queue = DispatchQueue::new("s7.frames", DispatchQueueAttr::SERIAL);
        // SAFETY: all arguments are live objects of the declared types. `receiver` and `queue` are
        // kept in `Self`, so they outlive the stream.
        let stream = unsafe {
            let filter = match scope {
                Scope::Display => SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &NSArray::new(),
                ),
                Scope::LoginWindow => {
                    let app = content
                        .applications()
                        .iter()
                        .find(|app| app.bundleIdentifier().to_string() == LOGIN_WINDOW_ID)
                        .ok_or("ScreenCaptureKit does not list loginwindow")?;
                    SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                        SCContentFilter::alloc(),
                        &display,
                        &NSArray::from_retained_slice(&[app]),
                        &NSArray::new(),
                    )
                }
            };
            let config = SCStreamConfiguration::new();
            config.setWidth(width);
            config.setHeight(height);
            config.setPixelFormat(cv::kCVPixelFormatType_32BGRA);
            config.setMinimumFrameInterval(CMTime::new(1, fps));
            config.setShowsCursor(true);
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
            width,
            height,
            _receiver: receiver,
            _queue: queue,
        })
    }

    pub fn delivered(&self) -> MutexGuard<'_, Delivered> {
        lock(&self.shared)
    }

    pub fn stop(self) -> Result<(), String> {
        if self.delivered().stopped.is_some() {
            return Ok(());
        }
        wait_for("stop capture", |done| {
            // SAFETY: as for start.
            unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) }
        })
    }
}

fn shareable_content() -> Result<Retained<SCShareableContent>, String> {
    let (send, reply) = mpsc::channel();
    let done = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes nil or a valid object for each argument. The content is
            // immutable, so handing the retained reference to the waiting thread is fine.
            let result = unsafe { Retained::retain(content) }.ok_or_else(|| describe_raw(error));
            // The receiver is gone only after a timeout, which is already reported.
            let _ = send.send(result);
        },
    );
    // SAFETY: the block matches the declared signature and is copied by the callee.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&done) };
    reply
        .recv_timeout(REPLY_TIMEOUT)
        .map_err(|_| "ScreenCaptureKit did not answer when asked for displays".to_string())?
}

fn wait_for(
    what: &str,
    begin: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>),
) -> Result<(), String> {
    let (send, reply) = mpsc::channel();
    let done = RcBlock::new(move |error: *mut NSError| {
        let result = if error.is_null() {
            Ok(())
        } else {
            Err(describe_raw(error))
        };
        // The receiver is gone only after a timeout, which is already reported.
        let _ = send.send(result);
    });
    begin(&done);
    reply
        .recv_timeout(REPLY_TIMEOUT)
        .map_err(|_| format!("{what}: no answer"))?
        .map_err(|e| format!("{what}: {e}"))
}

fn describe_raw(error: *mut NSError) -> String {
    // SAFETY: completion handlers receive nil or a valid NSError that lives for the call.
    unsafe { error.as_ref() }.map_or_else(|| "no reason given".into(), describe)
}

fn describe(error: &NSError) -> String {
    format!(
        "{} {}: {}",
        error.domain(),
        error.code(),
        error.localizedDescription()
    )
}
