//! HEVC in hardware, for what changes faster than the connection can take exactly. See ADR 0006.
//!
//! What the encoder returns begins with how many parameter sets follow, each with its length in 2 bytes (little-endian). Only a
//! picture that stands alone has any. The rest is the picture as VideoToolbox gives and takes it.

use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    ptr,
    ptr::NonNull,
    slice,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use block2::RcBlock;
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, kCFBooleanFalse,
    kCFBooleanTrue,
};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, CMVideoFormatDescriptionGetDimensions,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMBlockBufferAssureMemoryNowFlag,
    kCMTimeInvalid, kCMVideoCodecType_HEVC,
};
use objc2_core_video as cv;
use objc2_video_toolbox::{
    VTCompressionSession, VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionSession,
    VTEncodeInfoFlags, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_ConstantBitRate, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
    kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_YCbCrMatrix,
    kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};

use tracing::{debug, warn};

use crate::capture::Pixels;

/// How long a picture may take, which is a few milliseconds otherwise.
const PATIENCE: Duration = Duration::from_secs(2);
/// The highest speed of a video, in bits per second for each of its pixels: 0.4 bits at 60 pictures per second, so 98 Mbit/s for
/// 2560x1600. More hardly improves the picture. [`Encoder`] keeps to it whatever it is asked for, because the speed comes from what
/// the viewer says.
const MOST_EACH: u64 = 24;
/// The lowest speed, in bits per second. macOS refuses 0.
const LEAST: u64 = 100_000;
/// An encoder has not answered. This program makes no other one after that.
static SILENT: AtomicBool = AtomicBool::new(false);
/// VideoToolbox needs 3. More would not be from our encoder.
const MOST_SETS: usize = 8;
/// Bytes that say how long each part of a picture is, as VideoToolbox writes it.
const LENGTH: i32 = 4;
/// Times are in millionths of a second.
const TIMESCALE: i32 = 1_000_000;

fn check(status: i32, what: &'static str) -> Result<()> {
    ensure!(status == 0, "{what}: macOS answers {status}");
    Ok(())
}

/// Takes over what a `create` function returned.
///
/// # Safety
/// `created` is null or an object that the caller owns.
unsafe fn owned<T: objc2_core_foundation::Type>(created: *mut T) -> Result<CFRetained<T>> {
    let created = NonNull::new(created).context("macOS returned nothing")?;
    // SAFETY: as the caller promises.
    Ok(unsafe { CFRetained::from_raw(created) })
}

fn dictionary(entries: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary> {
    let (keys, values): (Vec<_>, Vec<_>) = entries.iter().copied().unzip();
    let dictionary: CFRetained<CFDictionary<CFString, CFType>> =
        CFDictionary::from_slices(&keys, &values);
    // SAFETY: only forgets what is in it.
    unsafe { CFRetained::cast_unchecked(dictionary) }
}

fn yes() -> &'static CFBoolean {
    // SAFETY: an immutable constant.
    unsafe { kCFBooleanTrue }.expect("macOS has it")
}

/// The steps between two pictures that the encoder hears of, in seconds. It pads the time between them to keep its speed, so that a
/// long pause would become a huge picture, or never end. No picture gets more room than at 60 a second. Otherwise one that comes late
/// would be larger, take longer to send, and make the next one late too.
const STEPS: (f64, f64) = (1.0 / 120.0, 1.0 / 60.0);
/// The kind of unit that is only there to keep the speed, "filler data" in HEVC.
const PADDING: u8 = 38;

/// Compresses an area of the screen, one picture after the other.
pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    pool: CFRetained<cv::CVPixelBufferPool>,
    width: usize,
    height: usize,
    /// The next picture has to stand alone.
    first: bool,
    /// When the last picture was on the screen, and when it was for the encoder, in seconds.
    times: Option<(f64, f64)>,
    /// It has a picture and has not answered yet.
    busy: bool,
}

// SAFETY: VideoToolbox accepts calls from any thread, and `&mut self` allows only one at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    /// For pictures of this size. The first one of a process takes about 100 ms. Fails on a Mac without a hardware encoder, and for good
    /// once an encoder has not answered. The speed is limited as in [`Encoder::set_speed`].
    pub fn new(width: usize, height: usize, bits_per_second: u64) -> Result<Self> {
        ensure!(
            !SILENT.load(Ordering::Relaxed),
            "a video encoder has not answered before"
        );
        let mut session = ptr::null_mut();
        // SAFETY: immutable constants, and arguments of the declared types. The encoder has no callback, as each picture has its own.
        let session = unsafe {
            let hardware = kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder;
            let wanted = dictionary(&[(hardware, yes())]);
            let bgra = CFNumber::new_i64(cv::kCVPixelFormatType_32BGRA.into());
            let surface = dictionary(&[]);
            let pixels = dictionary(&[
                (cv::kCVPixelBufferPixelFormatTypeKey, &bgra),
                (cv::kCVPixelBufferIOSurfacePropertiesKey, &surface),
            ]);
            let status = VTCompressionSession::create(
                None,
                width.try_into()?,
                height.try_into()?,
                kCMVideoCodecType_HEVC,
                Some(&wanted),
                Some(&pixels),
                None,
                None,
                ptr::null_mut(),
                NonNull::from(&mut session),
            );
            check(status, "make a video encoder")?;
            owned(session)?
        };
        let set = |key: &CFString, value: &CFType| {
            // SAFETY: a live session, and values of the types that Apple documents.
            let status = unsafe { VTSessionSetProperty(session.as_ref(), key, Some(value)) };
            check(status, "set up the video encoder").with_context(|| key.to_string())
        };
        // SAFETY: immutable constants.
        unsafe {
            let no = kCFBooleanFalse.context("macOS has it")?;
            // It means more delay here, see ADR 0006.
            set(kVTCompressionPropertyKey_RealTime, no)?;
            set(kVTCompressionPropertyKey_AllowFrameReordering, no)?;
            set(
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                yes(),
            )?;
            set(
                kVTCompressionPropertyKey_ExpectedFrameRate,
                &CFNumber::new_i32(30),
            )?;
            // The video says which one it uses. Otherwise the decoder takes another one, and colors change.
            set(
                kVTCompressionPropertyKey_YCbCrMatrix,
                cv::kCVImageBufferYCbCrMatrix_ITU_R_709_2,
            )?;
            // Nothing gets lost on the way.
            set(
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                &CFNumber::new_i32(i32::MAX),
            )?;
        }
        // SAFETY: a live session.
        let (status, pool) = unsafe {
            (
                session.prepare_to_encode_frames(),
                session.pixel_buffer_pool(),
            )
        };
        check(status, "prepare the video encoder")?;
        let pool = pool.context("the video encoder has no buffers")?;
        let mut encoder = Self {
            session,
            pool,
            width,
            height,
            first: true,
            times: None,
            busy: false,
        };
        encoder.set_speed(bits_per_second)?;
        // The first picture takes much longer than any other.
        let black = vec![0; width * height * 4];
        let black = Pixels {
            bytes: &black,
            stride: width * 4,
            width,
            height,
        };
        encoder.encode(black, 0.0)?;
        encoder.first = true;
        Ok(encoder)
    }

    /// Changes the size of the next pictures. Takes the nearest speed that a video of this size may have.
    pub fn set_speed(&mut self, bits_per_second: u64) -> Result<()> {
        let speed = limited(bits_per_second, self.width, self.height);
        debug!(
            self.width,
            self.height, speed, "the speed of a video, in bits per second"
        );
        let speed = CFNumber::new_i64(speed.try_into()?);
        // SAFETY: a live session, an immutable constant, and a number as Apple documents.
        let status = unsafe {
            VTSessionSetProperty(
                self.session.as_ref(),
                kVTCompressionPropertyKey_ConstantBitRate,
                Some(&speed),
            )
        };
        check(status, "set the speed of the video")
    }

    /// Compresses the upper left of `pixels`, which was on the screen at `time` in seconds. `None` if the encoder left it out.
    pub fn encode(&mut self, pixels: Pixels<'_>, time: f64) -> Result<Option<Vec<u8>>> {
        ensure!(!self.busy, "the video encoder has not answered");
        let buffer = self.fill(pixels)?;
        let (send, reply) = mpsc::channel();
        let done = RcBlock::new(
            move |status: i32, _: VTEncodeInfoFlags, sample: *mut CMSampleBuffer| {
                // SAFETY: VideoToolbox passes null or a valid sample that lives for the call.
                let sample = unsafe { sample.as_ref() };
                let result = check(status, "compress a picture")
                    .and_then(|()| sample.map(packed).transpose());
                // The receiver is gone only after a timeout, which is already reported.
                let _ = send.send(result);
            },
        );
        let clock = self.times.map_or(0.0, |(last, clock)| {
            clock + (time - last).clamp(STEPS.0, STEPS.1)
        });
        self.times = Some((time, clock));
        let time = CMTime {
            value: (clock * f64::from(TIMESCALE)) as i64,
            timescale: TIMESCALE,
            // SAFETY: an immutable constant.
            ..unsafe { objc2_core_media::kCMTimeZero }
        };
        // SAFETY: an immutable constant.
        let alone = unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame };
        let alone = self.first.then(|| dictionary(&[(alone, yes())]));
        // SAFETY: live objects. VideoToolbox copies the block and retains the buffer, which nobody writes to again.
        let status = unsafe {
            self.session.encode_frame_with_output_handler(
                &buffer,
                time,
                kCMTimeInvalid,
                alone.as_deref(),
                ptr::null_mut(),
                RcBlock::as_ptr(&done),
            )
        };
        check(status, "begin to compress a picture")?;
        self.busy = true;
        let answer = reply.recv_timeout(PATIENCE);
        if answer.is_err() {
            SILENT.store(true, Ordering::Relaxed);
        }
        let answer = answer.context("the video encoder does not answer")?;
        self.busy = false;
        let packed = answer?;
        self.first &= packed.is_none();
        Ok(packed)
    }

    /// Copies the pixels to where the hardware can read them. Otherwise VideoToolbox does that, and takes twice as long.
    fn fill(&self, pixels: Pixels<'_>) -> Result<CFRetained<cv::CVPixelBuffer>> {
        ensure!(
            pixels.width >= self.width && pixels.height >= self.height,
            "the picture is smaller than the video"
        );
        let mut buffer = ptr::null_mut();
        // SAFETY: a live pool. It never hands out a buffer that is in use.
        let buffer = unsafe {
            let status = cv::CVPixelBufferPool::create_pixel_buffer(
                None,
                &self.pool,
                NonNull::from(&mut buffer),
            );
            check(status, "get a buffer for a picture")?;
            owned(buffer)?
        };
        let flags = cv::CVPixelBufferLockFlags(0);
        // SAFETY: a live buffer; the matching unlock is below.
        let status = unsafe { cv::CVPixelBufferLockBaseAddress(&buffer, flags) };
        check(status, "lock a buffer")?;
        let stride = cv::CVPixelBufferGetBytesPerRow(&buffer);
        let base = cv::CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
        let row = self.width * 4;
        let fits =
            !base.is_null() && stride >= row && cv::CVPixelBufferGetHeight(&buffer) >= self.height;
        if fits {
            // SAFETY: a locked buffer with one plane spans `stride` bytes for each row, and it is only ours.
            let to = unsafe { slice::from_raw_parts_mut(base, stride * self.height) };
            let rows = to
                .chunks_mut(stride)
                .zip(pixels.bytes.chunks(pixels.stride));
            for (to, from) in rows {
                to[..row].copy_from_slice(&from[..row]);
            }
        }
        // SAFETY: pairs with the lock above.
        let status = unsafe { cv::CVPixelBufferUnlockBaseAddress(&buffer, flags) };
        check(status, "unlock a buffer")?;
        ensure!(fits, "a buffer of the video encoder is too small");
        Ok(buffer)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.busy {
            // SAFETY: a live session that is not used again.
            unsafe { self.session.invalidate() };
            return;
        }
        let rest = Rest(ManuallyDrop::new(self.session.clone()));
        let finish = thread::Builder::new().name("last picture".to_owned());
        if let Err(e) = finish.spawn(move || rest.finish()) {
            warn!("the video encoder stays as it is: {e}");
        }
    }
}

/// The session of an encoder that still has a picture. macOS ends a session with its last reference, so this one is not given back
/// before the picture is finished, and never if that does not happen: the session and its buffers then stay until the program ends.
struct Rest(ManuallyDrop<CFRetained<VTCompressionSession>>);

// SAFETY: as for the encoder.
unsafe impl Send for Rest {}

impl Rest {
    /// Waits as long as it takes.
    fn finish(self) {
        // SAFETY: a live session and an immutable constant, which means all pictures.
        let status = unsafe { self.0.complete_frames(kCMTimeInvalid) };
        if let Err(e) = check(status, "finish the last picture") {
            warn!("the video encoder stays as it is: {e:#}");
            return;
        }
        // SAFETY: a live session that is not used again.
        unsafe { self.0.invalidate() };
        drop(ManuallyDrop::into_inner(self.0));
    }
}

/// The nearest speed that a video of this size may have, in bits per second.
fn limited(bits_per_second: u64, width: usize, height: usize) -> u64 {
    // The lowest one gives way for a tiny video.
    bits_per_second.max(LEAST).min(most(width, height)).max(1)
}

/// The highest speed of a video of this size, in bits per second. More hardly improves it.
pub fn most(width: usize, height: usize) -> u64 {
    (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(MOST_EACH)
}

/// A picture with what a decoder needs to begin with it.
fn packed(sample: &CMSampleBuffer) -> Result<Vec<u8>> {
    // SAFETY: a live sample.
    let (data, format) = unsafe { (sample.data_buffer(), sample.format_description()) };
    let data = data.context("a picture without data")?;
    let sets = if stands_alone(sample) {
        parameter_sets(&*format.context("a picture without a format")?)?
    } else {
        Vec::new()
    };
    // SAFETY: a live buffer.
    let length = unsafe { data.data_length() };
    ensure!(length > 0, "an empty picture");
    let start = 1 + sets.iter().map(|set| 2 + set.len()).sum::<usize>();
    let mut packed = Vec::with_capacity(start + length);
    packed.push(sets.len().try_into()?);
    for set in sets {
        packed.extend(u16::try_from(set.len())?.to_le_bytes());
        packed.extend(set);
    }
    packed.resize(start + length, 0);
    let to = NonNull::from(&mut packed[start..]).cast::<c_void>();
    // SAFETY: `to` has room for `length` bytes.
    let status = unsafe { data.copy_data_bytes(0, length, to) };
    check(status, "read a compressed picture")?;
    leave_out_padding(&mut packed, start)?;
    Ok(packed)
}

/// Removes the padding from the units that begin at `start`. Each begins with its length.
fn leave_out_padding(packed: &mut Vec<u8>, start: usize) -> Result<()> {
    let (mut from, mut to) = (start, start);
    while from < packed.len() {
        let rest = &packed[from..];
        let (length, rest) = rest.split_first_chunk().context("a cut picture")?;
        let length = usize::try_from(u32::from_be_bytes(*length))?;
        ensure!((1..=rest.len()).contains(&length), "a cut picture");
        let padding = rest[0] >> 1 & 63 == PADDING;
        let end = from + size_of::<u32>() + length;
        if !padding {
            packed.copy_within(from..end, to);
            to += end - from;
        }
        from = end;
    }
    packed.truncate(to);
    Ok(())
}

/// Whether it needs no picture before it.
fn stands_alone(sample: &CMSampleBuffer) -> bool {
    // SAFETY: an immutable constant that Apple documents as a string, and strings of both kinds are toll-free bridged.
    let key = unsafe { &*ptr::from_ref(objc2_core_media::kCMSampleAttachmentKey_NotSync).cast() };
    crate::capture::number(sample, key).is_none_or(|it| !it.as_bool())
}

fn parameter_sets(format: &CMFormatDescription) -> Result<Vec<Vec<u8>>> {
    let get = |index| {
        let (mut set, mut length, mut count, mut prefix) = (ptr::null(), 0, 0, 0);
        // SAFETY: a live format, and all four can be written to.
        let status = unsafe {
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                format,
                index,
                &raw mut set,
                &raw mut length,
                &raw mut count,
                &raw mut prefix,
            )
        };
        check(status, "read the format of a video")?;
        ensure!(
            prefix == LENGTH && !set.is_null(),
            "an unknown format of a video"
        );
        // SAFETY: `set` belongs to `format` and has this length.
        let set = unsafe { slice::from_raw_parts(set, length) }.to_vec();
        anyhow::Ok((set, count))
    };
    let (_, count) = get(0)?;
    ensure!(count <= MOST_SETS, "too many parameter sets");
    (0..count)
        .map(|index| get(index).map(|(set, _)| set))
        .collect()
}

/// Splits what [`Encoder::encode`] returned into parameter sets and picture.
fn split(mut from: &[u8]) -> Option<(Vec<&[u8]>, &[u8])> {
    let count = usize::from(*from.split_off_first()?);
    if count > MOST_SETS {
        return None;
    }
    let mut sets = Vec::with_capacity(count);
    for _ in 0..count {
        let (length, rest) = from.split_first_chunk()?;
        let (set, rest) = rest.split_at_checked(u16::from_le_bytes(*length).into())?;
        sets.push(set);
        from = rest;
    }
    (!from.is_empty() && sets.iter().all(|set| !set.is_empty())).then_some((sets, from))
}

/// A picture from a [`Decoder`].
pub struct Decoded(CFRetained<cv::CVPixelBuffer>);

// SAFETY: reference counting is thread-safe, and nothing changes a decoded picture.
unsafe impl Send for Decoded {}

impl Decoded {
    /// Lets `use_pixels` look at the picture without copying it.
    pub fn read<T>(&self, use_pixels: impl FnOnce(Pixels<'_>) -> T) -> Result<T> {
        crate::capture::read(&self.0, use_pixels)
    }
}

/// Makes pictures again of what an [`Encoder`] returned.
#[derive(Default)]
pub struct Decoder(
    Option<(
        CFRetained<CMFormatDescription>,
        CFRetained<VTDecompressionSession>,
    )>,
);

// SAFETY: as for the encoder.
unsafe impl Send for Decoder {}

impl Decoder {
    /// `from` has to be the next one of the same encoder, or begin a new video. It may come from anybody, but has to be this big.
    pub fn decode(&mut self, from: &[u8], (width, height): (usize, usize)) -> Result<Decoded> {
        let (sets, data) = split(from).context("not a picture of a video")?;
        if !sets.is_empty() {
            self.stop();
            self.0 = Some(start(&sets, (width, height))?);
        }
        let Some((format, session)) = &self.0 else {
            bail!("the video has no beginning");
        };
        let sample = sample(data, format)?;
        let (send, reply) = mpsc::channel();
        let done = RcBlock::new(
            move |status: i32,
                  _: VTDecodeInfoFlags,
                  image: *mut cv::CVImageBuffer,
                  _: CMTime,
                  _: CMTime| {
                // SAFETY: VideoToolbox passes null or a valid picture, which it doesn't change as long as somebody has it.
                let image =
                    NonNull::new(image).map(|image| Decoded(unsafe { CFRetained::retain(image) }));
                // The receiver is gone only after a timeout, which is already reported.
                let _ = send.send(check(status, "decode a picture").map(|()| image));
            },
        );
        // SAFETY: live objects, and VideoToolbox copies the block.
        let status = unsafe {
            session.decode_frame_with_output_handler(
                &sample,
                VTDecodeFrameFlags(0),
                ptr::null_mut(),
                RcBlock::as_ptr(&done),
            )
        };
        check(status, "begin to decode a picture")?;
        let image = reply
            .recv_timeout(PATIENCE)
            .context("the video decoder does not answer")??;
        let image = image.context("the video decoder left out a picture")?;
        let size = (
            cv::CVPixelBufferGetWidth(&image.0),
            cv::CVPixelBufferGetHeight(&image.0),
        );
        ensure!(
            size == (width, height),
            "a picture of a video has another size"
        );
        Ok(image)
    }

    fn stop(&mut self) {
        if let Some((_, session)) = self.0.take() {
            // SAFETY: a live session that is not used again.
            unsafe { session.invalidate() };
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop();
    }
}

fn start(
    sets: &[&[u8]],
    (width, height): (usize, usize),
) -> Result<(
    CFRetained<CMFormatDescription>,
    CFRetained<VTDecompressionSession>,
)> {
    let mut pointers: Vec<_> = sets
        .iter()
        .map(|set| NonNull::from(*set).cast::<u8>())
        .collect();
    let mut lengths: Vec<_> = sets.iter().map(|set| set.len()).collect();
    let (mut format, mut session) = (ptr::null(), ptr::null_mut());
    // SAFETY: both lists have `sets.len()` entries, at least one, which describe live bytes. macOS copies them.
    let format = unsafe {
        let status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            None,
            sets.len(),
            NonNull::from(&mut pointers[..]).cast(),
            NonNull::from(&mut lengths[..]).cast(),
            LENGTH,
            None,
            NonNull::from(&mut format),
        );
        check(status, "understand the format of a video")?;
        owned(format.cast_mut())?
    };
    // SAFETY: a live format of a video.
    let size = unsafe { CMVideoFormatDescriptionGetDimensions(&format) };
    ensure!(
        (usize::try_from(size.width)?, usize::try_from(size.height)?) == (width, height),
        "a video has another size"
    );
    // SAFETY: immutable constants and arguments of the declared types. There is no callback, as each picture has its own.
    let session = unsafe {
        let bgra = CFNumber::new_i64(cv::kCVPixelFormatType_32BGRA.into());
        let pixels = dictionary(&[
            (cv::kCVPixelBufferPixelFormatTypeKey, &bgra),
            (cv::kCVPixelBufferMetalCompatibilityKey, yes()),
        ]);
        let status = VTDecompressionSession::create(
            None,
            &format,
            None,
            Some(&pixels),
            ptr::null(),
            NonNull::from(&mut session),
        );
        check(status, "make a video decoder")?;
        owned(session)?
    };
    Ok((format, session))
}

/// Copies `data` to where the decoder can keep it.
fn sample(data: &[u8], format: &CMFormatDescription) -> Result<CFRetained<CMSampleBuffer>> {
    let (mut block, mut sample) = (ptr::null_mut(), ptr::null_mut());
    let length = data.len();
    // SAFETY: macOS allocates `length` bytes itself and copies as many out of `data`, and the sample describes just these.
    unsafe {
        let status = CMBlockBuffer::create_with_memory_block(
            None,
            ptr::null_mut(),
            length,
            None,
            ptr::null(),
            0,
            length,
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        );
        check(status, "make room for a picture")?;
        let block = owned(block)?;
        let status =
            CMBlockBuffer::replace_data_bytes(NonNull::from(data).cast(), &block, 0, length);
        check(status, "copy a compressed picture")?;
        let status = CMSampleBuffer::create_ready(
            None,
            Some(&block),
            Some(format),
            1,
            0,
            ptr::null(),
            1,
            &raw const length,
            NonNull::from(&mut sample),
        );
        check(status, "describe a compressed picture")?;
        owned(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (usize, usize) = (640, 360);

    /// Something smooth that moves.
    fn film(number: usize) -> Vec<u8> {
        let (width, height) = SIZE;
        let pixel = |i: usize| {
            let wave = |speed| {
                let angle = (i % width + i / width + number * speed) as f64 / 40.0;
                (angle.sin() * 100.0 + 128.0) as u8
            };
            [wave(2), wave(3), wave(5), 255]
        };
        (0..width * height).flat_map(pixel).collect()
    }

    fn pixels(bytes: &[u8]) -> Pixels<'_> {
        Pixels {
            bytes,
            stride: SIZE.0 * 4,
            width: SIZE.0,
            height: SIZE.1,
        }
    }

    /// The mean difference of the colors.
    fn difference(sent: &[u8], shown: &Decoded) -> f64 {
        let sum = shown.read(|shown| {
            let rows = shown
                .bytes
                .chunks(shown.stride)
                .zip(sent.chunks(SIZE.0 * 4));
            rows.flat_map(|(a, b)| a.iter().zip(b))
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum::<u64>()
        });
        sum.unwrap() as f64 / sent.len() as f64
    }

    /// An empty picture, made as the decoder makes its own.
    fn empty(format: u32, (width, height): (usize, usize)) -> Decoded {
        let mut buffer = ptr::null_mut();
        // SAFETY: an immutable constant and arguments of the declared types.
        unsafe {
            let attributes = dictionary(&[(cv::kCVPixelBufferMetalCompatibilityKey, yes())]);
            let status = cv::CVPixelBufferCreate(
                None,
                width,
                height,
                format,
                Some(&attributes),
                NonNull::from(&mut buffer),
            );
            assert_eq!(status, 0, "make a picture");
            Decoded(owned(buffer).unwrap())
        }
    }

    /// The format follows from what the other side sends, so it may be wrong although we have asked for this one.
    #[test]
    fn only_pictures_in_our_format_are_read() {
        for size in [SIZE, (642, 402), (1280, 768), (2560, 1600), (5120, 2880)] {
            let picture = empty(cv::kCVPixelFormatType_32BGRA, size);
            let read = picture.read(|it| (it.width, it.height, it.bytes.len() / it.stride));
            assert_eq!(read.unwrap(), (size.0, size.1, size.1));
        }
        for format in [
            cv::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            // These have at least as many bytes for each pixel as ours.
            cv::kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange,
            cv::kCVPixelFormatType_64ARGB,
            cv::kCVPixelFormatType_32ARGB,
        ] {
            let read = empty(format, SIZE).read(|_| ());
            assert!(read.is_err(), "{format:#x} was read");
        }
    }

    /// Not every Mac that tests has the hardware.
    fn encoder(speed: u64) -> Option<Encoder> {
        Encoder::new(SIZE.0, SIZE.1, speed)
            .inspect_err(|e| eprintln!("skipped: {e:#}"))
            .ok()
    }

    #[test]
    fn a_video_looks_the_same_afterwards() {
        let Some(mut encoder) = encoder(8_000_000) else {
            return;
        };
        let mut decoder = Decoder::default();
        for number in 0..20 {
            // The first ones are nearly gray, so that a change of the colors would not show.
            let sent = film(number + 50);
            let packed = encoder
                .encode(pixels(&sent), number as f64 / 30.0)
                .unwrap()
                .unwrap();
            assert_eq!(packed[0] > 0, number == 0, "only the first stands alone");
            let shown = decoder.decode(&packed, SIZE).unwrap();
            let difference = difference(&sent, &shown);
            assert!(difference < 2.0, "{difference} in picture {number}");
        }
    }

    /// Encoder and decoder have to agree on what the colors of a video mean. Gray would look right either way.
    #[test]
    fn colors_stay_the_same() {
        let Some(mut encoder) = encoder(8_000_000) else {
            return;
        };
        let mut decoder = Decoder::default();
        let colors = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [40, 120, 200]];
        for (number, [blue, green, red]) in colors.into_iter().enumerate() {
            let sent = [blue, green, red, 255].repeat(SIZE.0 * SIZE.1);
            // The next picture of the same color is as good as it gets.
            let mut show = |time| {
                let packed = encoder.encode(pixels(&sent), time).unwrap().unwrap();
                decoder.decode(&packed, SIZE).unwrap()
            };
            show(number as f64);
            let difference = difference(&sent, &show(number as f64 + 0.03));
            assert!(difference < 1.5, "{difference} for {:?}", &sent[..3]);
        }
    }

    /// Faint noise, which takes all the room there is, but can also do with little.
    fn noise() -> impl FnMut() -> Vec<u8> {
        let mut state = 1_u32;
        move || {
            let next = |_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                112 + (state >> 27) as u8
            };
            (0..SIZE.0 * SIZE.1 * 4).map(next).collect()
        }
    }

    #[test]
    fn pictures_follow_the_speed() {
        // Below the limit for this size, which is 5.5 Mbit/s.
        let Some(mut encoder) = encoder(5_000_000) else {
            return;
        };
        let mut noise = noise();
        let mut size = |encoder: &mut Encoder, from: usize| {
            let sizes = (from..from + 30).map(|number| {
                let packed = encoder
                    .encode(pixels(&noise()), number as f64 / 30.0)
                    .unwrap();
                packed.map_or(0, |it| it.len())
            });
            sizes.skip(10).sum::<usize>() as f64 / 20.0
        };
        let fast = size(&mut encoder, 0);
        encoder.set_speed(1_000_000).unwrap();
        let slow = size(&mut encoder, 30);
        assert!(slow < fast / 2.0, "{fast} and then {slow} bytes");
    }

    /// Or each would take longer to send, and make the next one later still.
    #[test]
    fn late_pictures_are_not_larger() {
        let size = |step: f64| {
            let mut encoder = encoder(2_000_000)?;
            let mut noise = noise();
            let sizes = (0..30).map(|number| {
                let packed = encoder.encode(pixels(&noise()), f64::from(number) * step);
                packed.unwrap().map_or(0, |it| it.len())
            });
            Some(sizes.skip(10).sum::<usize>() as f64 / 20.0)
        };
        let (Some(quick), Some(late)) = (size(1.0 / 60.0), size(1.0 / 20.0)) else {
            return;
        };
        assert!(late < quick * 1.3, "{quick} and {late} bytes");
    }

    /// The speed comes from what the viewer says, which may be anything. Only numbers, without an encoder.
    #[test]
    fn a_video_has_no_more_speed_than_it_needs() {
        let anything = [
            0,
            1,
            LEAST,
            8_000_000,
            (1 << 31) - 1,
            1 << 31,
            1 << 32,
            (1 << 32) + 5_000_000,
            i64::MAX as u64,
            u64::MAX - 1,
            u64::MAX,
        ];
        for (width, height, most) in [
            (0, 0, 1),
            (1, 1, 24),
            (2, 2, 96),
            (256, 256, 1_572_864),
            (1280, 720, 22_118_400),
            (2560, 1600, 98_304_000),
            (5120, 2880, 353_894_400),
        ] {
            for speed in anything {
                let limited = limited(speed, width, height);
                assert!((1..=most).contains(&limited), "{limited} for {speed}");
                if (LEAST..=most).contains(&speed) {
                    assert_eq!(limited, speed);
                }
            }
            assert_eq!(limited(u64::MAX, width, height), most);
            assert_eq!(limited(0, width, height), LEAST.min(most));
        }
        // Too large for any screen, but not for this.
        assert_eq!(limited(7_000_000, usize::MAX, usize::MAX), 7_000_000);
    }

    #[test]
    fn refuses_what_is_no_video() {
        let mut decoder = Decoder::default();
        for wrong in [
            &[][..],
            &[0],
            &[0, 1, 2, 3],
            &[1, 0, 0, 7],
            &[1, 9, 0, 1],
            &[255; 40],
            &[3; 4000],
        ] {
            assert!(decoder.decode(wrong, SIZE).is_err(), "{wrong:?}");
        }
        let Some(mut encoder) = encoder(8_000_000) else {
            return;
        };
        let packed = encoder.encode(pixels(&film(0)), 0.0).unwrap().unwrap();
        // For another area than it says.
        assert!(decoder.decode(&packed, (SIZE.0, SIZE.1 - 2)).is_err());
        assert!(decoder.decode(&packed, SIZE).is_ok());
        // A changed byte may decode to something else, but never does harm.
        for at in (0..packed.len()).step_by(97) {
            let mut changed = packed.clone();
            changed[at] ^= 0x55;
            let _ = decoder.decode(&changed, SIZE);
            let _ = decoder.decode(&packed[..at], SIZE);
        }
    }

    /// The encoder pads what it sends so that the speed stays the same, and after a pause that is a lot.
    #[test]
    fn a_pause_costs_nothing() {
        let Some(mut encoder) = encoder(8_000_000) else {
            return;
        };
        let mut decoder = Decoder::default();
        let sent = film(0);
        for time in [5.0, 5.03, 5.03, 9.0, 500_000.0, 500_000.03] {
            let packed = encoder.encode(pixels(&sent), time).unwrap().unwrap();
            // As much as in a tenth of a second.
            assert!(packed.len() < 100_000, "{} bytes at {time}", packed.len());
            let shown = decoder.decode(&packed, SIZE).unwrap();
            assert!(difference(&sent, &shown) < 3.0);
        }
    }

    #[test]
    fn padding_is_left_out() {
        let unit = |kind: u8, length: u8| {
            let mut unit = vec![0, 0, 0, length, kind << 1];
            unit.resize(4 + usize::from(length), 9);
            unit
        };
        let picture = [unit(1, 7), unit(1, 3)].concat();
        let mut packed = [
            vec![0],
            unit(1, 7),
            unit(PADDING, 50),
            unit(1, 3),
            unit(PADDING, 2),
        ]
        .concat();
        leave_out_padding(&mut packed, 1).unwrap();
        assert_eq!(packed[1..], picture);
        // It claims more than there is.
        let mut packed = vec![0, 0, 0, 0, 9, 1];
        assert!(leave_out_padding(&mut packed, 1).is_err());
    }
}
