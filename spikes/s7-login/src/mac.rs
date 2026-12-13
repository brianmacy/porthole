//! Every macOS call the spike makes. The only module with `unsafe`.

use std::{
    ffi::c_void,
    ptr::NonNull,
    slice,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    time::Duration,
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::{
    AllocAnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_core_foundation::{CFDictionary, CGPoint};
use objc2_core_graphics as cg;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video as cv;
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};

use crate::{config::Spot, image::Frame};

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

// ---------------------------------------------------------------- capture

/// What the stream has delivered so far.
#[derive(Default)]
pub struct Delivered {
    pub latest: Option<Frame>,
    pub complete: u64,
    pub idle: u64,
    pub other: u64,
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
            let mut delivered = lock(self.ivars());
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
    pub fn start(capture_width: usize, fps: i32) -> Result<Self, String> {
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
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            );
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
