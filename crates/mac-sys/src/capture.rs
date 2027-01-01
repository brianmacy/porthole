//! Pictures of a display, through ScreenCaptureKit.

use std::{
    ffi::c_void,
    ptr::NonNull,
    slice,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use anyhow::{Context, Result, ensure};
use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::{
    AllocAnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_core_foundation::{CFDictionary, CFRetained, CGRect, Type};
use objc2_core_graphics as cg;
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime};
use objc2_core_video as cv;
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString, NSValue,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoDirtyRects, SCStreamFrameInfoDisplayTime,
    SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use tracing::info;

use crate::{REPLY_TIMEOUT, display, failure, raw_failure, wait_for};

/// Pictures that macOS keeps at once. Two of them may be ours for a while: one that is compared or looked at once more, and one
/// that waits.
const PICTURES: isize = 5;

/// Whether this program may record the screen.
pub fn is_allowed() -> bool {
    cg::CGPreflightScreenCaptureAccess()
}

/// The same, but asks the user the first time.
pub fn allowed() -> bool {
    cg::CGRequestScreenCaptureAccess()
}

/// Whose windows are in the picture.
#[derive(Debug, Clone, Copy)]
pub enum Content<'a> {
    /// Everything on the display except what these apps draw. Those are bundle identifiers.
    AllExcept(&'a [String]),
    /// Only the login window's own. The desktop stays hidden even while the lock screen still fades in. Fails unless
    /// the screen is locked.
    LockScreen,
}

const LOGIN_WINDOW: &str = "com.apple.loginwindow";

/// What a running capture reports, on a thread of macOS.
pub enum Event {
    /// The display shows something new.
    Frame(Captured),
    /// There will be no more pictures.
    Stopped(anyhow::Error),
}

/// One picture. Keep only the newest, because macOS has few of them.
pub struct Captured {
    sample: CFRetained<CMSampleBuffer>,
    /// When macOS showed it, on the clock of [`crate::now`].
    pub displayed: f64,
    /// Where macOS says it differs from the picture before, in pixels. `None` if it does not say, and for the first one.
    pub dirty: Option<Vec<Area>>,
}

/// A part of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    /// From the left.
    pub x: usize,
    /// From the top.
    pub y: usize,
    /// Pixels per row.
    pub width: usize,
    /// Rows.
    pub height: usize,
}

impl Area {
    /// All pixels that are at least partly in there.
    fn around(rect: CGRect) -> Self {
        let CGRect { origin, size } = rect.standardize();
        // Casting cuts off at 0.
        let (x, y) = (origin.x.floor() as usize, origin.y.floor() as usize);
        let right = (origin.x + size.width).ceil() as usize;
        let bottom = (origin.y + size.height).ceil() as usize;
        Self {
            x,
            y,
            width: right.saturating_sub(x),
            height: bottom.saturating_sub(y),
        }
    }
}

// SAFETY: reference counting of CoreMedia buffers is thread-safe, and nothing changes a delivered sample.
unsafe impl Send for Captured {}

/// Pixels with 4 bytes each, in the order blue, green, red, unused.
#[derive(Debug, Clone, Copy)]
pub struct Pixels<'a> {
    /// All rows, including `stride` padding.
    pub bytes: &'a [u8],
    /// Bytes from one row to the next.
    pub stride: usize,
    /// Pixels per row.
    pub width: usize,
    /// Rows.
    pub height: usize,
}

impl Captured {
    /// Lets `use_pixels` look at the picture without copying it.
    pub fn read<T>(&self, use_pixels: impl FnOnce(Pixels<'_>) -> T) -> Result<T> {
        // SAFETY: `self` keeps the sample alive.
        let buffer = unsafe { self.sample.image_buffer() }.context("a frame without a picture")?;
        read(&buffer, use_pixels)
    }
}

/// Lets `use_pixels` look at `buffer` without copying it. Fails unless it is as [`Pixels`] says: a decoded one may not be.
pub(crate) fn read<T>(
    buffer: &cv::CVPixelBuffer,
    use_pixels: impl FnOnce(Pixels<'_>) -> T,
) -> Result<T> {
    let format = cv::CVPixelBufferGetPixelFormatType(buffer);
    ensure!(
        format == cv::kCVPixelFormatType_32BGRA && cv::CVPixelBufferGetPlaneCount(buffer) == 0,
        "a picture has another format: {format:#x}"
    );
    let flags = cv::CVPixelBufferLockFlags::ReadOnly;
    // SAFETY: `buffer` is a valid pixel buffer; the matching unlock is below.
    let locked = unsafe { cv::CVPixelBufferLockBaseAddress(buffer, flags) };
    ensure!(locked == 0, "could not lock the picture: {locked}");
    let width = cv::CVPixelBufferGetWidth(buffer);
    let height = cv::CVPixelBufferGetHeight(buffer);
    let stride = cv::CVPixelBufferGetBytesPerRow(buffer);
    let base: *mut c_void = cv::CVPixelBufferGetBaseAddress(buffer);
    let result = NonNull::new(base.cast::<u8>())
        .filter(|_| stride >= width * 4)
        .filter(|_| cv::CVPixelBufferGetDataSize(buffer) >= stride * height)
        .context("the picture has no readable pixels")
        .map(|base| {
            // SAFETY: a locked buffer without planes spans its data size, at least `stride * height` readable bytes, and
            // nothing writes to it while we hold the read lock.
            let bytes = unsafe { slice::from_raw_parts(base.as_ptr(), stride * height) };
            use_pixels(Pixels {
                bytes,
                stride,
                width,
                height,
            })
        });
    // SAFETY: pairs with the successful lock above, with the same flags.
    let unlocked = unsafe { cv::CVPixelBufferUnlockBaseAddress(buffer, flags) };
    ensure!(unlocked == 0, "could not unlock the picture: {unlocked}");
    result
}

/// What ScreenCaptureKit says about a frame under one of its `SCStreamFrameInfo` keys.
fn info(sample: &CMSampleBuffer, key: &NSString) -> Option<Retained<AnyObject>> {
    // SAFETY: the sample is alive for the whole call.
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    // SAFETY: CFArray and NSArray are toll-free bridged, and Apple documents this array as holding one dictionary
    // per sample.
    let attachments: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*std::ptr::from_ref(&*attachments).cast() };
    attachments.firstObject()?.objectForKey(key)
}

pub(crate) fn number(sample: &CMSampleBuffer, key: &NSString) -> Option<Retained<NSNumber>> {
    info(sample, key)?.downcast().ok()
}

/// `None` if there is anything we do not understand.
fn dirty(sample: &CMSampleBuffer) -> Option<Vec<Area>> {
    // SAFETY: an immutable string constant exported by ScreenCaptureKit.
    let key = unsafe { SCStreamFrameInfoDirtyRects };
    let rects = info(sample, key)?.downcast::<NSArray>().ok()?;
    areas(&rects)
}

/// Apple documents an `NSValue` for each, but describes other rectangles of a frame with dictionaries.
fn areas(rects: &NSArray) -> Option<Vec<Area>> {
    let area = |rect: Retained<AnyObject>| {
        let rect = match rect.downcast::<NSValue>() {
            Ok(value) => value.get_rect()?,
            Err(other) => {
                let entries = other.downcast::<NSDictionary>().ok()?;
                let mut rect = CGRect::ZERO;
                // SAFETY: NSDictionary and CFDictionary are toll-free bridged, and `rect` can be written to.
                let is_rect = unsafe {
                    let entries = &*Retained::as_ptr(&entries).cast::<CFDictionary>();
                    cg::CGRectMakeWithDictionaryRepresentation(Some(entries), &raw mut rect)
                };
                is_rect.then_some(rect)?
            }
        };
        Some(Area::around(rect))
    };
    rects.iter().map(area).collect()
}

/// `None` if nothing new is shown. `follows` says whether we know the picture before this one.
fn new_picture(sample: &CMSampleBuffer, follows: &AtomicBool) -> Option<Captured> {
    // SAFETY: immutable string constants exported by ScreenCaptureKit.
    let (status, time) = unsafe { (SCStreamFrameInfoStatus, SCStreamFrameInfoDisplayTime) };
    let status = number(sample, status).map(|status| SCFrameStatus(status.as_isize()));
    match status {
        Some(SCFrameStatus::Complete) => {}
        // Nothing has changed.
        Some(SCFrameStatus::Idle) => return None,
        _ => {
            follows.store(false, Ordering::Relaxed);
            return None;
        }
    }
    let follows = follows.swap(true, Ordering::Relaxed);
    let ticks = number(sample, time).map(|time| time.as_u64());
    Some(Captured {
        sample: sample.retain(),
        displayed: ticks.map_or_else(crate::now, |ticks| {
            // SAFETY: both only convert numbers.
            unsafe { CMClock::make_host_time_from_system_units(ticks).seconds() }
        }),
        dirty: dirty(sample).filter(|_| follows),
    })
}

type Handler = Box<dyn Fn(Event) + Send + Sync>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Receiver does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = (Handler, AtomicBool)]
    struct Receiver;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Receiver {}

    // SAFETY: the signature matches SCStreamOutput.
    unsafe impl SCStreamOutput for Receiver {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, _kind: SCStreamOutputType) {
            let (handler, follows) = self.ivars();
            if let Some(picture) = new_picture(sample, follows) {
                handler(Event::Frame(picture));
            }
        }
    }

    // SAFETY: the signature matches SCStreamDelegate.
    unsafe impl SCStreamDelegate for Receiver {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().0(Event::Stopped(failure(error)));
        }
    }
);

/// A running capture. Dropping it stops the capture, a moment later.
pub struct Capture(Option<Running>);

struct Running {
    stream: Retained<SCStream>,
    // SCStream does not retain these.
    _receiver: Retained<Receiver>,
    queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: ScreenCaptureKit accepts calls from any thread, the handler is Send and Sync, and the queue is only released.
unsafe impl Send for Running {}

impl Running {
    /// Returns once there are no more pictures, so that nothing calls the receiver any more when it goes.
    fn stop(self) -> Result<()> {
        let stopped = wait_for("stop capture", |done| {
            // SAFETY: as for start.
            unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) }
        });
        // One may still be on its way.
        self.queue.exec_sync(|| ());
        stopped
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let Some(running) = self.0.take() else {
            return;
        };
        // Whoever drops it may not wait.
        thread::spawn(move || {
            if let Err(e) = running.stop() {
                // As when macOS has stopped it already.
                info!("{e:#}");
            }
        });
    }
}

impl Capture {
    /// Captures a whole display at its own size and rate, without the mouse pointer.
    pub fn start(
        id: u32,
        shown: Content<'_>,
        handler: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self> {
        let content = shareable_content()?;
        // SAFETY: plain getters on live objects.
        let target = unsafe { content.displays() }
            .iter()
            .find(|d| unsafe { d.displayID() } == id)
            .context("ScreenCaptureKit does not list the display")?;
        // SAFETY: as above.
        let apps: Vec<_> = unsafe { content.applications() }
            .iter()
            .filter(|app| {
                // SAFETY: as above.
                let name = unsafe { app.bundleIdentifier() }.to_string();
                match shown {
                    Content::AllExcept(hidden) => hidden.contains(&name),
                    Content::LockScreen => name == LOGIN_WINDOW,
                }
            })
            .collect();
        let apps = NSArray::from_retained_slice(&apps);
        let (width, height) = display::pixels(id).context("the display has no size")?;
        let receiver =
            Receiver::alloc().set_ivars((Box::new(handler) as Handler, AtomicBool::new(false)));
        // SAFETY: plain NSObject init on a freshly allocated object.
        let receiver: Retained<Receiver> = unsafe { msg_send![super(receiver), init] };
        let urgent = DispatchQueueAttr::with_qos_class(
            DispatchQueueAttr::SERIAL,
            DispatchQoS::UserInteractive,
            0,
        );
        let queue = DispatchQueue::new("remote-desktop.capture", Some(&urgent));
        // SAFETY: all arguments are live objects of the declared types, and the color space name is an immutable
        // constant. `receiver` and `queue` are kept in `Self`, so they outlive the stream.
        let stream = unsafe {
            let filter = SCContentFilter::alloc();
            let no_windows = NSArray::new();
            let filter = match shown {
                Content::AllExcept(_) => {
                    SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                        filter,
                        &target,
                        &apps,
                        &no_windows,
                    )
                }
                Content::LockScreen => {
                    ensure!(!apps.is_empty(), "macOS does not list the lock screen");
                    SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                        filter,
                        &target,
                        &apps,
                        &no_windows,
                    )
                }
            };
            let config = SCStreamConfiguration::new();
            config.setWidth(width);
            config.setHeight(height);
            config.setPixelFormat(cv::kCVPixelFormatType_32BGRA);
            config.setColorSpaceName(cg::kCGColorSpaceSRGB);
            // As often as the display changes.
            config.setMinimumFrameInterval(CMTime::new(0, 1));
            config.setQueueDepth(PICTURES);
            // The viewer draws the pointer.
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
                .map_err(|e| failure(&e))?;
            stream
        };
        wait_for("start capture", |done| {
            // SAFETY: the block matches the declared signature and is copied by the callee.
            unsafe { stream.startCaptureWithCompletionHandler(Some(done)) }
        })?;
        Ok(Self(Some(Running {
            stream,
            _receiver: receiver,
            queue,
        })))
    }

    /// Returns once there are no more pictures.
    pub fn stop(mut self) -> Result<()> {
        self.0.take().map_or(Ok(()), Running::stop)
    }
}

/// Who draws something on the screen: bundle identifier, layer and size of each window. Never its title, which may be
/// private.
pub fn windows() -> Result<Vec<(String, isize, f64, f64)>> {
    let content = shareable_content()?;
    // SAFETY: plain getters on live objects.
    let windows = unsafe { content.windows() };
    // SAFETY: as above.
    let describe = |window: &SCWindow| unsafe {
        let app = window.owningApplication()?;
        let size = window.frame().size;
        let visible = window.isOnScreen();
        let name = app.bundleIdentifier().to_string();
        visible.then(|| (name, window.windowLayer(), size.width, size.height))
    };
    Ok(windows.iter().filter_map(|w| describe(&w)).collect())
}

fn shareable_content() -> Result<Retained<SCShareableContent>> {
    let (send, reply) = mpsc::channel();
    let done = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes nil or a valid object for each argument. The content is immutable, so
            // handing the retained reference to the waiting thread is fine.
            let result = unsafe { Retained::retain(content) }.ok_or_else(|| raw_failure(error));
            // The receiver is gone only after a timeout, which is already reported.
            let _ = send.send(result);
        },
    );
    // SAFETY: the block matches the declared signature and is copied by the callee.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&done) };
    reply
        .recv_timeout(REPLY_TIMEOUT)
        .context("ScreenCaptureKit did not answer")?
        .context("the agent may not record the screen")
}

#[cfg(test)]
mod tests {
    use objc2_core_foundation::{CGPoint, CGSize};

    use super::*;

    #[test]
    fn understands_both_ways_to_describe_an_area() {
        let rect = CGRect::new(CGPoint::new(10.5, 20.0), CGSize::new(30.0, 40.2));
        let expected = Area {
            x: 10,
            y: 20,
            width: 31,
            height: 41,
        };
        let value: Retained<AnyObject> = NSValue::new(rect).into();
        let entries = cg::CGRectCreateDictionaryRepresentation(rect);
        // SAFETY: CFDictionary and NSDictionary are toll-free bridged.
        let entries: Retained<AnyObject> =
            unsafe { Retained::retain(CFRetained::as_ptr(&entries).as_ptr().cast()).unwrap() };
        let both = NSArray::from_retained_slice(&[value, entries]);
        assert_eq!(areas(&both), Some(vec![expected; 2]));
        // Something else means that we know nothing.
        let other: Retained<AnyObject> = NSString::from_str("all of it").into();
        assert_eq!(areas(&NSArray::from_retained_slice(&[other])), None);
        assert_eq!(areas(&NSArray::new()), Some(Vec::new()));
    }
}
