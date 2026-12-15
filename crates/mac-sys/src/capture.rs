//! Pictures of a display, through ScreenCaptureKit.

use std::{ffi::c_void, ptr::NonNull, slice, sync::mpsc};

use anyhow::{Context, Result, ensure};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::{
    AllocAnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_core_foundation::{CFRetained, Type};
use objc2_core_graphics as cg;
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime};
use objc2_core_video as cv;
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoDisplayTime, SCStreamFrameInfoStatus, SCStreamOutput,
    SCStreamOutputType, SCWindow,
};

use crate::{REPLY_TIMEOUT, display, failure, raw_failure, wait_for};

/// Pictures that macOS keeps at once. Two of them may be ours for a while: one being compared, one waiting.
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
        let flags = cv::CVPixelBufferLockFlags::ReadOnly;
        // SAFETY: `buffer` is a valid pixel buffer; the matching unlock is below.
        let locked = unsafe { cv::CVPixelBufferLockBaseAddress(&buffer, flags) };
        ensure!(locked == 0, "could not lock the picture: {locked}");
        let width = cv::CVPixelBufferGetWidth(&buffer);
        let height = cv::CVPixelBufferGetHeight(&buffer);
        let stride = cv::CVPixelBufferGetBytesPerRow(&buffer);
        let base: *mut c_void = cv::CVPixelBufferGetBaseAddress(&buffer);
        let result = NonNull::new(base.cast::<u8>())
            .filter(|_| stride >= width * 4)
            .context("the picture has no readable pixels")
            .map(|base| {
                // SAFETY: a locked, single-plane buffer spans `stride * height` readable bytes, and nothing
                // writes to it while we hold the read lock.
                let bytes = unsafe { slice::from_raw_parts(base.as_ptr(), stride * height) };
                use_pixels(Pixels {
                    bytes,
                    stride,
                    width,
                    height,
                })
            });
        // SAFETY: pairs with the successful lock above, with the same flags.
        let unlocked = unsafe { cv::CVPixelBufferUnlockBaseAddress(&buffer, flags) };
        ensure!(unlocked == 0, "could not unlock the picture: {unlocked}");
        result
    }
}

/// What ScreenCaptureKit says about a frame under one of its `SCStreamFrameInfo` keys.
fn number(sample: &CMSampleBuffer, key: &NSString) -> Option<Retained<NSNumber>> {
    // SAFETY: the sample is alive for the whole call.
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    // SAFETY: CFArray and NSArray are toll-free bridged, and Apple documents this array as holding one dictionary
    // per sample.
    let attachments: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*std::ptr::from_ref(&*attachments).cast() };
    let value = attachments.firstObject()?.objectForKey(key)?;
    value.downcast().ok()
}

/// `None` if nothing new is shown.
fn new_picture(sample: &CMSampleBuffer) -> Option<Captured> {
    // SAFETY: immutable string constants exported by ScreenCaptureKit.
    let (status, time) = unsafe { (SCStreamFrameInfoStatus, SCStreamFrameInfoDisplayTime) };
    if SCFrameStatus(number(sample, status)?.as_isize()) != SCFrameStatus::Complete {
        return None;
    }
    let ticks = number(sample, time).map(|time| time.as_u64());
    Some(Captured {
        sample: sample.retain(),
        displayed: ticks.map_or_else(crate::now, |ticks| {
            // SAFETY: both only convert numbers.
            unsafe { CMClock::make_host_time_from_system_units(ticks).seconds() }
        }),
    })
}

type Handler = Box<dyn Fn(Event) + Send + Sync>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Receiver does not implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Handler]
    struct Receiver;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Receiver {}

    // SAFETY: the signature matches SCStreamOutput.
    unsafe impl SCStreamOutput for Receiver {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn output(&self, _stream: &SCStream, sample: &CMSampleBuffer, _kind: SCStreamOutputType) {
            if let Some(picture) = new_picture(sample) {
                self.ivars()(Event::Frame(picture));
            }
        }
    }

    // SAFETY: the signature matches SCStreamDelegate.
    unsafe impl SCStreamDelegate for Receiver {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _stream: &SCStream, error: &NSError) {
            self.ivars()(Event::Stopped(failure(error)));
        }
    }
);

/// A running capture. Dropping it stops the capture.
pub struct Capture {
    stream: Retained<SCStream>,
    // SCStream does not retain these.
    _receiver: Retained<Receiver>,
    _queue: DispatchRetained<DispatchQueue>,
}

// SAFETY: ScreenCaptureKit accepts calls from any thread, the handler is Send and Sync, and the queue is only released.
unsafe impl Send for Capture {}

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
        let receiver = Receiver::alloc().set_ivars(Box::new(handler) as Handler);
        // SAFETY: plain NSObject init on a freshly allocated object.
        let receiver: Retained<Receiver> = unsafe { msg_send![super(receiver), init] };
        let queue = DispatchQueue::new("remote-desktop.capture", DispatchQueueAttr::SERIAL);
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
        Ok(Self {
            stream,
            _receiver: receiver,
            _queue: queue,
        })
    }

    /// Returns once there are no more pictures.
    pub fn stop(self) -> Result<()> {
        wait_for("stop capture", |done| {
            // SAFETY: as for start.
            unsafe { self.stream.stopCaptureWithCompletionHandler(Some(done)) }
        })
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
