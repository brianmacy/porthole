//! Apple's hardware video encoder and decoder (VideoToolbox).

use std::{
    ptr::{self, NonNull},
    slice,
    sync::mpsc,
    time::{Duration, Instant},
};

use block2::RcBlock;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, ConcreteType,
};
use objc2_core_media::{
    CMSampleBuffer, CMTime, CMVideoFormatDescription, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC,
};
use objc2_core_video as cv;
use objc2_video_toolbox as vt;

use crate::{
    config::{Codec, Settings},
    image::Image,
};

/// Longer than any sensible encode.
const TIMEOUT: Duration = Duration::from_secs(5);
const NO_ERROR: i32 = 0;
/// Over how many seconds the normal rate control may not exceed the limit.
const BURST: f64 = 0.1;

fn check(status: i32, what: &str) -> Result<(), String> {
    (status == NO_ERROR)
        .then_some(())
        .ok_or_else(|| format!("{what} failed: {status}"))
}

/// A created object, or the error of the call that should have made it.
fn created<T: objc2_core_foundation::Type>(
    status: i32,
    object: *mut T,
    what: &str,
) -> Result<CFRetained<T>, String> {
    check(status, what)?;
    let object = NonNull::new(object).ok_or_else(|| format!("{what} returned nothing"))?;
    // SAFETY: the callers pass objects from "Create" functions, so this takes over their reference.
    Ok(unsafe { CFRetained::from_raw(object) })
}

/// Asks for BGRA pixels that the GPU and the media hardware can share.
fn pixel_attributes() -> CFRetained<CFDictionary<CFString, CFType>> {
    // SAFETY: immutable string constants exported by CoreVideo.
    let keys = unsafe {
        [
            cv::kCVPixelBufferPixelFormatTypeKey,
            cv::kCVPixelBufferIOSurfacePropertiesKey,
        ]
    };
    let format = CFNumber::new_i32(cv::kCVPixelFormatType_32BGRA as i32);
    let surface = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    CFDictionary::from_slices(&keys, &[&format, surface.as_opaque()])
}

/// Runs `read` on the locked bytes of `buffer` and its bytes per row.
fn with_bytes<T>(
    buffer: &cv::CVPixelBuffer,
    flags: cv::CVPixelBufferLockFlags,
    size: (usize, usize),
    read: impl FnOnce(&mut [u8], usize) -> T,
) -> Result<T, String> {
    // SAFETY: `buffer` is valid; the matching unlock is below.
    check(
        unsafe { cv::CVPixelBufferLockBaseAddress(buffer, flags) },
        "locking the picture",
    )?;
    let stride = cv::CVPixelBufferGetBytesPerRow(buffer);
    let found = (
        cv::CVPixelBufferGetWidth(buffer),
        cv::CVPixelBufferGetHeight(buffer),
    );
    let result = NonNull::new(cv::CVPixelBufferGetBaseAddress(buffer).cast::<u8>())
        .filter(|_| found == size && stride >= size.0 * 4)
        .ok_or_else(|| format!("expected a {size:?} BGRA picture, got {found:?}"))
        .map(|base| {
            // SAFETY: a locked single-plane buffer spans `stride * height` bytes. Only this thread
            // uses it: it is either new and not yet encoded, or decoded and not shared.
            let bytes = unsafe { slice::from_raw_parts_mut(base.as_ptr(), stride * size.1) };
            read(bytes, stride)
        });
    // SAFETY: pairs with the successful lock above, with the same flags.
    let unlocked = unsafe { cv::CVPixelBufferUnlockBaseAddress(buffer, flags) };
    check(unlocked, "unlocking the picture")?;
    result
}

/// A picture that is ready to be encoded.
pub struct Picture(CFRetained<cv::CVPixelBuffer>);

pub struct Encoded {
    pub seconds: f64,
    pub bytes: usize,
    /// Can be shown without any earlier frame.
    pub complete: bool,
    /// Set if the viewer should confirm this frame, so later ones can build on it.
    pub token: Option<i64>,
    sample: CFRetained<CMSampleBuffer>,
}

#[derive(Default)]
pub struct Request<'a> {
    /// Frames that the viewer confirmed.
    pub confirmed: &'a [i64],
    /// Build on a confirmed frame instead of on the last one.
    pub recover: bool,
    pub complete: bool,
}

pub struct Encoder {
    session: CFRetained<vt::VTCompressionSession>,
    pool: CFRetained<cv::CVPixelBufferPool>,
    size: (usize, usize),
    /// Options this encoder does not support, with the error.
    pub refused: Vec<String>,
}

impl Encoder {
    pub fn new(
        size: (usize, usize),
        settings: &Settings,
        confirmable: bool,
    ) -> Result<Self, String> {
        // SAFETY: immutable string constants exported by VideoToolbox.
        let (hardware, low_latency) = unsafe {
            (
                vt::kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
                vt::kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
            )
        };
        let specification = CFDictionary::<CFString, CFType>::from_slices(
            &[hardware, low_latency],
            &[CFBoolean::new(true), CFBoolean::new(settings.low_latency)],
        );
        let codec = match settings.codec {
            Codec::Hevc => kCMVideoCodecType_HEVC,
            Codec::H264 => kCMVideoCodecType_H264,
        };
        let mut session = ptr::null_mut();
        // SAFETY: the dictionaries hold the documented types, no callback is passed because each
        // frame brings its own, and `session` outlives the call.
        let status = unsafe {
            vt::VTCompressionSession::create(
                None,
                size.0 as i32,
                size.1 as i32,
                codec,
                Some(specification.as_opaque()),
                Some(pixel_attributes().as_opaque()),
                None,
                None,
                ptr::null_mut(),
                NonNull::from(&mut session),
            )
        };
        let session = created(status, session, "creating the encoder")?;
        let refused = set_options(&session, settings, confirmable)?;
        // SAFETY: the session is valid.
        check(
            unsafe { session.prepare_to_encode_frames() },
            "preparing the encoder",
        )?;
        // SAFETY: as above.
        let pool = unsafe { session.pixel_buffer_pool() }.ok_or("the encoder has no pictures")?;
        Ok(Self {
            session,
            pool,
            size,
            refused,
        })
    }

    pub fn picture(&self, image: &Image) -> Result<Picture, String> {
        let mut buffer = ptr::null_mut();
        // SAFETY: `buffer` outlives the call.
        let status = unsafe {
            cv::CVPixelBufferPool::create_pixel_buffer(None, &self.pool, NonNull::from(&mut buffer))
        };
        let buffer = created(status, buffer, "creating a picture")?;
        let flags = cv::CVPixelBufferLockFlags::empty();
        with_bytes(&buffer, flags, self.size, |bytes, stride| {
            let rows = image.bgra.chunks(image.width * 4);
            for (to, from) in bytes.chunks_mut(stride).zip(rows) {
                to[..from.len()].copy_from_slice(from);
            }
        })?;
        Ok(Picture(buffer))
    }

    /// Encodes one picture and waits for it. `None` means that the encoder dropped it.
    pub fn encode(
        &self,
        picture: &Picture,
        at: f64,
        request: &Request,
    ) -> Result<Option<Encoded>, String> {
        let options = frame_options(request);
        let (sender, receiver) = mpsc::channel();
        let started = Instant::now();
        let done = RcBlock::new(
            move |status: i32, _: vt::VTEncodeInfoFlags, sample: *mut CMSampleBuffer| {
                let seconds = started.elapsed().as_secs_f64();
                // SAFETY: VideoToolbox passes a valid sample or null, and we keep our own reference.
                // Encoded samples are immutable, so they may move to the waiting thread.
                let sample = NonNull::new(sample).map(|s| unsafe { CFRetained::retain(s) });
                // Fails only if the waiting side gave up and already reported it.
                _ = sender.send((status, seconds, sample));
            },
        );
        // SAFETY: the picture is not changed after this call, and the block copies what it needs.
        let status = unsafe {
            self.session.encode_frame_with_output_handler(
                &picture.0,
                CMTime::with_seconds(at, 1_000_000),
                kCMTimeInvalid,
                Some(options.as_opaque()),
                ptr::null_mut(),
                RcBlock::as_ptr(&done),
            )
        };
        check(status, "encoding")?;
        let (status, seconds, sample) = receiver
            .recv_timeout(TIMEOUT)
            .map_err(|e| format!("no encoded frame: {e}"))?;
        check(status, "encoding")?;
        Ok(sample.map(|sample| Encoded {
            seconds,
            // SAFETY: the sample is valid.
            bytes: unsafe { sample.total_sample_size() },
            complete: is_complete(&sample),
            token: token(&sample),
            sample,
        }))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the session is valid and not used again.
        unsafe { self.session.invalidate() };
    }
}

fn set_options(
    session: &vt::VTCompressionSession,
    settings: &Settings,
    confirmable: bool,
) -> Result<Vec<String>, String> {
    let yes: &CFType = CFBoolean::new(true);
    let no: &CFType = CFBoolean::new(false);
    let fps = CFNumber::new_f64(f64::from(settings.fps));
    let rate = CFNumber::new_i64((settings.mbit * 1e6) as i64);
    // Complete frames only when we ask for one.
    let never = CFNumber::new_i32(i32::MAX);
    // At most this many bytes in this many seconds.
    let burst = CFNumber::new_f64(settings.mbit * 1e6 / 8.0 * BURST);
    let limits = CFArray::from_objects(&[&*burst, &*CFNumber::new_f64(BURST)]);
    // SAFETY: immutable string constants exported by VideoToolbox and CoreVideo.
    let options: [(&CFString, &CFType); 9] = unsafe {
        [
            // Without low-latency mode, this makes single changes slower: 16 instead of 9 ms.
            (
                vt::kVTCompressionPropertyKey_RealTime,
                if settings.low_latency { yes } else { no },
            ),
            (vt::kVTCompressionPropertyKey_AllowFrameReordering, no),
            (vt::kVTCompressionPropertyKey_ExpectedFrameRate, &fps),
            (vt::kVTCompressionPropertyKey_AverageBitRate, &rate),
            (
                vt::kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                yes,
            ),
            (
                vt::kVTCompressionPropertyKey_ColorPrimaries,
                cv::kCVImageBufferColorPrimaries_ITU_R_709_2,
            ),
            (
                vt::kVTCompressionPropertyKey_TransferFunction,
                cv::kCVImageBufferTransferFunction_ITU_R_709_2,
            ),
            (
                vt::kVTCompressionPropertyKey_YCbCrMatrix,
                cv::kCVImageBufferYCbCrMatrix_ITU_R_709_2,
            ),
            (
                vt::kVTCompressionPropertyKey_EnableLTR,
                if confirmable { yes } else { no },
            ),
        ]
    };
    // SAFETY: as above.
    let limits: [(&CFString, &CFType); 2] = unsafe {
        [
            (vt::kVTCompressionPropertyKey_MaxKeyFrameInterval, &never),
            (
                vt::kVTCompressionPropertyKey_DataRateLimits,
                limits.as_opaque(),
            ),
        ]
    };
    // Low-latency mode has its own limits and never sends complete frames by itself.
    let limits = limits.into_iter().filter(|_| !settings.low_latency);
    let mut refused = Vec::new();
    for (name, value) in options.into_iter().chain(limits) {
        // SAFETY: the session is valid and each value has the type documented for its option.
        let status = unsafe { vt::VTSessionSetProperty(session, name, Some(value)) };
        if status == vt::kVTPropertyNotSupportedErr {
            refused.push(format!("{name}"));
        } else {
            check(status, &format!("setting {name}"))?;
        }
    }
    Ok(refused)
}

fn frame_options(request: &Request) -> CFRetained<CFDictionary<CFString, CFType>> {
    let tokens: Vec<_> = request
        .confirmed
        .iter()
        .map(|t| CFNumber::new_i64(*t))
        .collect();
    let tokens = CFArray::from_retained_objects(&tokens);
    let yes: &CFType = CFBoolean::new(true);
    let mut keys = Vec::new();
    let mut values = Vec::new();
    // SAFETY: immutable string constants exported by VideoToolbox.
    unsafe {
        if !request.confirmed.is_empty() {
            keys.push(vt::kVTEncodeFrameOptionKey_AcknowledgedLTRTokens);
            values.push(tokens.as_opaque() as &CFType);
        }
        if request.recover {
            keys.push(vt::kVTEncodeFrameOptionKey_ForceLTRRefresh);
            values.push(yes);
        }
        if request.complete {
            keys.push(vt::kVTEncodeFrameOptionKey_ForceKeyFrame);
            values.push(yes);
        }
    }
    CFDictionary::from_slices(&keys, &values)
}

fn attachment<T: ConcreteType>(sample: &CMSampleBuffer, key: &CFString) -> Option<CFRetained<T>> {
    // SAFETY: the sample is valid, and Apple documents this array as holding one dictionary with
    // string keys per sample.
    unsafe {
        let attachments = sample.sample_attachments_array(false)?;
        let attachments = attachments.cast_unchecked::<CFDictionary<CFString, CFType>>();
        attachments.get(0)?.get(key)?.downcast().ok()
    }
}

fn is_complete(sample: &CMSampleBuffer) -> bool {
    // SAFETY: an immutable string constant exported by CoreMedia.
    let key = unsafe { kCMSampleAttachmentKey_NotSync };
    !attachment::<CFBoolean>(sample, key).is_some_and(|b| b.as_bool())
}

fn token(sample: &CMSampleBuffer) -> Option<i64> {
    // SAFETY: an immutable string constant exported by VideoToolbox.
    let key = unsafe { vt::kVTSampleAttachmentKey_RequireLTRAcknowledgementToken };
    attachment::<CFNumber>(sample, key)?.as_i64()
}

pub struct Decoder {
    session: CFRetained<vt::VTDecompressionSession>,
    size: (usize, usize),
}

impl Decoder {
    /// `first` must be a complete frame.
    pub fn new(first: &Encoded, size: (usize, usize)) -> Result<Self, String> {
        // SAFETY: the sample is valid.
        let format = unsafe { first.sample.format_description() }.ok_or("no video format")?;
        // SAFETY: the sample came from a video encoder, so this is a video format. Both are the same
        // type in C.
        let format: &CMVideoFormatDescription = &format;
        let mut session = ptr::null_mut();
        // SAFETY: the dictionary holds the documented types, a null callback is allowed because each
        // frame brings its own, and `session` outlives the call.
        let status = unsafe {
            vt::VTDecompressionSession::create(
                None,
                format,
                None,
                Some(pixel_attributes().as_opaque()),
                ptr::null(),
                NonNull::from(&mut session),
            )
        };
        let session = created(status, session, "creating the decoder")?;
        // SAFETY: the session is valid and the option takes a boolean.
        let status = unsafe {
            let name = vt::kVTDecompressionPropertyKey_RealTime;
            vt::VTSessionSetProperty(&session, name, Some(CFBoolean::new(true)))
        };
        check(status, "setting the decoder to real time")?;
        Ok(Self { session, size })
    }

    /// Returns the picture and the seconds it took, without copying it out.
    pub fn decode(&self, frame: &Encoded) -> Result<(Image, f64), String> {
        let (sender, receiver) = mpsc::channel();
        let started = Instant::now();
        let done = RcBlock::new(
            move |status: i32,
                  _: vt::VTDecodeInfoFlags,
                  picture: *mut cv::CVImageBuffer,
                  _: CMTime,
                  _: CMTime| {
                let seconds = started.elapsed().as_secs_f64();
                // SAFETY: VideoToolbox passes a valid picture or null, and we keep our own
                // reference. Only the waiting thread uses it afterwards.
                let picture = NonNull::new(picture).map(|p| unsafe { CFRetained::retain(p) });
                // Fails only if the waiting side gave up and already reported it.
                _ = sender.send((status, seconds, picture));
            },
        );
        // SAFETY: the sample is valid and the block copies what it needs.
        let status = unsafe {
            self.session.decode_frame_with_output_handler(
                &frame.sample,
                vt::VTDecodeFrameFlags::empty(),
                ptr::null_mut(),
                RcBlock::as_ptr(&done),
            )
        };
        check(status, "decoding")?;
        let (status, seconds, picture) = receiver
            .recv_timeout(TIMEOUT)
            .map_err(|e| format!("no decoded frame: {e}"))?;
        check(status, "decoding")?;
        let picture = picture.ok_or("the decoder dropped a frame")?;
        let (width, height) = self.size;
        let flags = cv::CVPixelBufferLockFlags::ReadOnly;
        let bgra = with_bytes(&picture, flags, self.size, |bytes, stride| {
            let rows = bytes.chunks(stride).take(height);
            rows.flat_map(|row| &row[..width * 4]).copied().collect()
        })?;
        Ok((
            Image {
                width,
                height,
                bgra,
            },
            seconds,
        ))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the session is valid and not used again.
        unsafe { self.session.invalidate() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Rect;

    const SIZE: (usize, usize) = (1280, 720);

    fn encoder(codec: Codec) -> Encoder {
        let settings = Settings {
            fps: 60,
            codec,
            low_latency: true,
            mbit: 20.0,
        };
        Encoder::new(SIZE, &settings, false).unwrap()
    }

    #[test]
    fn decoded_picture_looks_like_the_encoded_one() {
        let mut image = Image::new(SIZE.0, SIZE.1);
        let mut area = Rect {
            x: 320,
            y: 160,
            width: 640,
            height: 320,
        };
        image.fill(area, [40, 120, 200, 255]);
        for codec in [Codec::Hevc, Codec::H264] {
            let encoder = encoder(codec);
            let encode = |image: &Image, at| {
                let picture = encoder.picture(image).unwrap();
                let frame = encoder.encode(&picture, at, &Request::default());
                frame.unwrap().expect("dropped")
            };
            let first = encode(&image, 0.0);
            assert!(first.complete);
            let decoder = Decoder::new(&first, SIZE).unwrap();
            let shown = decoder.decode(&first).unwrap().0;
            let quality = image.quality(&shown, &[area]);
            assert!(quality > 35.0, "{codec:?}: {quality} dB");

            let mut next = image.clone();
            area.x += 32;
            next.fill(area, [200, 120, 40, 255]);
            let second = encode(&next, 0.1);
            assert!(!second.complete);
            let shown = decoder.decode(&second).unwrap().0;
            let quality = next.quality(&shown, &[area]);
            assert!(quality > 35.0, "{codec:?}: {quality} dB");
        }
    }
}
