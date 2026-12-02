//! H.264 decoding with the decoder that ships with macOS (VideoToolbox).
//!
//! The counterpart of the Windows program's `src/mf.rs`, with the same interface, so the
//! shared `video.rs` drives either one. Like Media Foundation there, this is the decoder
//! the system's own players use, and it runs on the graphics hardware where it can.
//!
//! The frameworks are called directly; the handful of functions needed did not justify
//! another dependency.

use std::ffi::c_void;
use std::ptr;

/// One decoded picture: a full-resolution brightness plane, and a half-resolution plane
/// holding the two colour components side by side.
pub struct Nv12<'a> {
    pub width: usize,
    pub height: usize,
    /// Bytes from one row to the next, in both planes.
    pub stride: usize,
    pub y: &'a [u8],
    pub uv: &'a [u8],
}

// ---------------------------------------------------------------------------------------
// The system frameworks
// ---------------------------------------------------------------------------------------

type Status = i32;
/// Any reference-counted system object.
type Ref = *const c_void;

/// A time stamp, as the frameworks pass it by value.
#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

/// A structure of the system's that is only ever pointed at.
#[repr(C)]
struct Opaque {
    _private: [u8; 0],
}

type OutputCallback = extern "C" fn(
    session_context: *mut c_void,
    frame_context: *mut c_void,
    status: Status,
    info: u32,
    image: Ref,
    time: CMTime,
    duration: CMTime,
);

#[repr(C)]
struct OutputCallbackRecord {
    callback: OutputCallback,
    context: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorNull: Ref;
    static kCFBooleanTrue: Ref;
    static kCFTypeDictionaryKeyCallBacks: Opaque;
    static kCFTypeDictionaryValueCallBacks: Opaque;
    fn CFRetain(object: Ref) -> Ref;
    fn CFRelease(object: Ref);
    fn CFNumberCreate(allocator: Ref, kind: isize, value: *const c_void) -> Ref;
    fn CFDictionaryCreate(
        allocator: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: *const Opaque,
        value_callbacks: *const Opaque,
    ) -> Ref;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        allocator: Ref,
        count: usize,
        pointers: *const *const u8,
        sizes: *const usize,
        length_bytes: i32,
        format: *mut Ref,
    ) -> Status;
    fn CMBlockBufferCreateWithMemoryBlock(
        allocator: Ref,
        memory: *mut c_void,
        length: usize,
        memory_allocator: Ref,
        custom_source: *const c_void,
        offset: usize,
        data_length: usize,
        flags: u32,
        block: *mut Ref,
    ) -> Status;
    fn CMSampleBufferCreateReady(
        allocator: Ref,
        data: Ref,
        format: Ref,
        samples: isize,
        timing_entries: isize,
        timing: *const c_void,
        size_entries: isize,
        sizes: *const usize,
        sample: *mut Ref,
    ) -> Status;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: Ref;
    fn CVPixelBufferGetPixelFormatType(buffer: Ref) -> u32;
    fn CVPixelBufferLockBaseAddress(buffer: Ref, flags: u64) -> Status;
    fn CVPixelBufferUnlockBaseAddress(buffer: Ref, flags: u64) -> Status;
    fn CVPixelBufferGetWidth(buffer: Ref) -> usize;
    fn CVPixelBufferGetHeight(buffer: Ref) -> usize;
    fn CVPixelBufferGetPlaneCount(buffer: Ref) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: Ref, plane: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: Ref, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(buffer: Ref, plane: usize) -> usize;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTDecompressionPropertyKey_RealTime: Ref;
    fn VTDecompressionSessionCreate(
        allocator: Ref,
        format: Ref,
        decoder_specification: Ref,
        image_attributes: Ref,
        callback: *const OutputCallbackRecord,
        session: *mut Ref,
    ) -> Status;
    fn VTDecompressionSessionDecodeFrame(
        session: Ref,
        sample: Ref,
        flags: u32,
        frame_context: *mut c_void,
        info: *mut u32,
    ) -> Status;
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: Ref) -> Status;
    fn VTDecompressionSessionInvalidate(session: Ref);
    fn VTSessionSetProperty(session: Ref, key: Ref, value: Ref) -> Status;
}

const NUMBER_SINT32: isize = 3;
const LOCK_READ_ONLY: u64 = 1;
/// The session died under us; the system does this across sleep and display changes.
const INVALID_SESSION: Status = -12903;

/// Two planes, brightness then paired colour: the layout `Nv12` describes. `420v` holds
/// the usual limited range of values, `420f` the full range.
const FORMAT_VIDEO_RANGE: u32 = u32::from_be_bytes(*b"420v");
const FORMAT_FULL_RANGE: u32 = u32::from_be_bytes(*b"420f");

fn fourcc(code: u32) -> String {
    code.to_be_bytes()
        .iter()
        .map(|&byte| if byte.is_ascii_graphic() { byte as char } else { '?' })
        .collect()
}

// ---------------------------------------------------------------------------------------
// The decoder
// ---------------------------------------------------------------------------------------

/// A decoded picture that is released when dropped.
struct Image(Ref);

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: the reference was retained in `output`.
        unsafe { CFRelease(self.0) }
    }
}

/// Where the callback leaves the result of one frame.
struct Output {
    status: Status,
    image: Ref,
}

extern "C" fn output(
    _session_context: *mut c_void,
    frame_context: *mut c_void,
    status: Status,
    _info: u32,
    image: Ref,
    _time: CMTime,
    _duration: CMTime,
) {
    if frame_context.is_null() {
        return;
    }
    // SAFETY: `frame_context` is the `Output` that `Session::decode` passed in and keeps
    // alive until every callback for its frame has returned.
    unsafe {
        let out = &mut *frame_context.cast::<Output>();
        out.status = status;
        if status == 0 && !image.is_null() && out.image.is_null() {
            out.image = CFRetain(image);
        }
    }
}

/// A decoder set up for one pair of parameter sets.
struct Session {
    format: Ref,
    session: Ref,
}

impl Session {
    fn new(sps: &[u8], pps: &[u8], force_video_range: bool) -> Result<Self, String> {
        // SAFETY: every pointer handed over is valid for the call it is handed to, and
        // each object created here is released here or in `drop`.
        unsafe {
            let pointers = [sps.as_ptr(), pps.as_ptr()];
            let sizes = [sps.len(), pps.len()];
            let mut format = ptr::null();
            let status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
                ptr::null(),
                2,
                pointers.as_ptr(),
                sizes.as_ptr(),
                4,
                &mut format,
            );
            if status != 0 || format.is_null() {
                return Err(format!("the parameter sets were refused ({status})"));
            }

            // Normally the decoder is left to hand over pictures as it decodes them, so
            // the values are exactly the stream's. A format is only asked for when it
            // turned out to use one this program cannot read.
            let mut attributes = ptr::null();
            if force_video_range {
                let wanted = FORMAT_VIDEO_RANGE as i32;
                let number = CFNumberCreate(ptr::null(), NUMBER_SINT32, (&raw const wanted).cast());
                let keys = [kCVPixelBufferPixelFormatTypeKey];
                let values = [number];
                attributes = CFDictionaryCreate(
                    ptr::null(),
                    keys.as_ptr(),
                    values.as_ptr(),
                    1,
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
                );
                CFRelease(number);
            }

            let record = OutputCallbackRecord {
                callback: output,
                context: ptr::null_mut(),
            };
            let mut session = ptr::null();
            let status = VTDecompressionSessionCreate(
                ptr::null(),
                format,
                ptr::null(),
                attributes,
                &record,
                &mut session,
            );
            if !attributes.is_null() {
                CFRelease(attributes);
            }
            if status != 0 || session.is_null() {
                CFRelease(format);
                return Err(format!("no H.264 decoder ({status})"));
            }
            // Hand each picture over as soon as it is decoded.
            let _ = VTSessionSetProperty(session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
            Ok(Self { format, session })
        }
    }

    /// Decodes one frame, given as units that each follow their length in four bytes.
    fn decode(&self, sample: &mut [u8]) -> Result<Option<Image>, Status> {
        // SAFETY: `sample` outlives the buffers that point into it, which are released
        // before returning; the null allocator tells the system not to free it. Decoding
        // is synchronous, so `out` outlives the callback that writes to it.
        unsafe {
            let mut block = ptr::null();
            let status = CMBlockBufferCreateWithMemoryBlock(
                ptr::null(),
                sample.as_mut_ptr().cast(),
                sample.len(),
                kCFAllocatorNull,
                ptr::null(),
                0,
                sample.len(),
                0,
                &mut block,
            );
            if status != 0 || block.is_null() {
                return Err(status);
            }
            let size = sample.len();
            let mut buffer = ptr::null();
            let status = CMSampleBufferCreateReady(
                ptr::null(),
                block,
                self.format,
                1,
                0,
                ptr::null(),
                1,
                &size,
                &mut buffer,
            );
            if status != 0 || buffer.is_null() {
                CFRelease(block);
                return Err(status);
            }

            let mut out = Output {
                status: 0,
                image: ptr::null(),
            };
            let mut info = 0u32;
            let status = VTDecompressionSessionDecodeFrame(
                self.session,
                buffer,
                0,
                (&raw mut out).cast(),
                &mut info,
            );
            // Without the asynchronous flag the callback has already run; this makes
            // sure of it before `out` goes away.
            let _ = VTDecompressionSessionWaitForAsynchronousFrames(self.session);
            CFRelease(buffer);
            CFRelease(block);

            let image = (!out.image.is_null()).then(|| Image(out.image));
            if status != 0 {
                return Err(status);
            }
            if out.status != 0 {
                return Err(out.status);
            }
            Ok(image)
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: both were created in `new` and are not used after this.
        unsafe {
            VTDecompressionSessionInvalidate(self.session);
            CFRelease(self.session);
            CFRelease(self.format);
        }
    }
}

pub struct VtDecoder {
    /// The parameter sets the session was made from, or will be.
    sps: Vec<u8>,
    pps: Vec<u8>,
    session: Option<Session>,
    /// Ask the decoder for `420v` pictures instead of taking what it produces.
    force_video_range: bool,
    /// The frame being decoded, rewritten the way VideoToolbox wants it.
    sample: Vec<u8>,
    /// The colour plane, copied when its rows are spaced differently from the other's.
    chroma: Vec<u8>,
}

impl VtDecoder {
    pub fn new() -> Result<Self, String> {
        // The session can only be made once the stream's parameter sets are known.
        Ok(Self {
            sps: Vec::new(),
            pps: Vec::new(),
            session: None,
            force_video_range: false,
            sample: Vec::new(),
            chroma: Vec::new(),
        })
    }

    /// Decodes one access unit (Annex-B), calling `on_picture` for each picture that
    /// comes out. Returns how many came out.
    pub fn decode(
        &mut self,
        data: &[u8],
        on_picture: &mut dyn FnMut(Nv12<'_>),
    ) -> Result<usize, String> {
        // VideoToolbox takes the parameter sets separately, and each other unit behind
        // its length instead of behind a start code.
        self.sample.clear();
        for unit in nal_units(data) {
            match unit[0] & 0x1F {
                NAL_SPS => {
                    if self.sps != unit {
                        self.sps = unit.to_vec();
                        self.session = None;
                    }
                }
                NAL_PPS => {
                    if self.pps != unit {
                        self.pps = unit.to_vec();
                        self.session = None;
                    }
                }
                NAL_DELIMITER | NAL_FILLER => {}
                _ => {
                    self.sample.extend_from_slice(&(unit.len() as u32).to_be_bytes());
                    self.sample.extend_from_slice(unit);
                }
            }
        }
        if self.sample.is_empty() {
            return Ok(0);
        }
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err("a frame arrived before the stream's parameter sets".into());
        }

        loop {
            if self.session.is_none() {
                self.session = Some(Session::new(&self.sps, &self.pps, self.force_video_range)?);
            }
            let Some(session) = &self.session else {
                return Err("no decoder session".into());
            };
            let image = match session.decode(&mut self.sample) {
                Ok(Some(image)) => image,
                Ok(None) => return Ok(0),
                Err(status) => {
                    if status == INVALID_SESSION {
                        // A new one is made for the next frame; the picture stays
                        // broken until the phone's next key frame.
                        self.session = None;
                    }
                    return Err(format!("decoding failed ({status})"));
                }
            };

            // SAFETY: `image` is a live pixel buffer.
            let format = unsafe { CVPixelBufferGetPixelFormatType(image.0) };
            if format != FORMAT_VIDEO_RANGE && format != FORMAT_FULL_RANGE {
                if self.force_video_range {
                    return Err(format!("unexpected picture format '{}'", fourcc(format)));
                }
                // This shows on a stream's first frame, a key frame, so decoding the
                // same frame again with a new session loses nothing.
                log::warn!(
                    "the decoder produces '{}' pictures; asking it for '420v' instead",
                    fourcc(format)
                );
                self.force_video_range = true;
                self.session = None;
                continue;
            }
            deliver(&image, &mut self.chroma, on_picture)?;
            return Ok(1);
        }
    }
}

/// Hands a decoded picture's two planes to `on_picture`.
fn deliver(
    image: &Image,
    chroma: &mut Vec<u8>,
    on_picture: &mut dyn FnMut(Nv12<'_>),
) -> Result<(), String> {
    let buffer = image.0;
    // SAFETY: the buffer stays locked while its memory is read, and every slice made
    // here stays inside the rows the buffer reports for its planes.
    unsafe {
        let status = CVPixelBufferLockBaseAddress(buffer, LOCK_READ_ONLY);
        if status != 0 {
            return Err(format!("the picture cannot be read ({status})"));
        }
        let width = CVPixelBufferGetWidth(buffer);
        let height = CVPixelBufferGetHeight(buffer);
        let y_start = CVPixelBufferGetBaseAddressOfPlane(buffer, 0);
        let uv_start = CVPixelBufferGetBaseAddressOfPlane(buffer, 1);
        let y_stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0);
        let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1);
        let chroma_rows = height.div_ceil(2);
        // Each chroma row holds a pair of bytes for every two pixels.
        let chroma_bytes = width.div_ceil(2) * 2;

        let fits = CVPixelBufferGetPlaneCount(buffer) >= 2
            && !y_start.is_null()
            && !uv_start.is_null()
            && width > 0
            && height > 0
            && width <= y_stride
            && chroma_bytes <= uv_stride
            && CVPixelBufferGetHeightOfPlane(buffer, 0) >= height
            && CVPixelBufferGetHeightOfPlane(buffer, 1) >= chroma_rows
            // One spacing has to serve both planes.
            && (uv_stride == y_stride || chroma_bytes <= y_stride);
        if fits {
            let y = std::slice::from_raw_parts(y_start, (height - 1) * y_stride + width);
            let uv = std::slice::from_raw_parts(
                uv_start,
                (chroma_rows - 1) * uv_stride + chroma_bytes,
            );
            let uv = if uv_stride == y_stride {
                uv
            } else {
                chroma.clear();
                chroma.resize(chroma_rows * y_stride, 0);
                for row in 0..chroma_rows {
                    chroma[row * y_stride..row * y_stride + chroma_bytes]
                        .copy_from_slice(&uv[row * uv_stride..row * uv_stride + chroma_bytes]);
                }
                chroma.as_slice()
            };
            on_picture(Nv12 {
                width,
                height,
                stride: y_stride,
                y,
                uv,
            });
        }
        let _ = CVPixelBufferUnlockBaseAddress(buffer, LOCK_READ_ONLY);
        if fits {
            Ok(())
        } else {
            Err(format!(
                "unexpected picture layout: {width}x{height}, rows of {y_stride} and {uv_stride} bytes"
            ))
        }
    }
}

// ---------------------------------------------------------------------------------------
// Taking an access unit apart
// ---------------------------------------------------------------------------------------

const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_DELIMITER: u8 = 9;
const NAL_FILLER: u8 = 12;

/// The units of an Annex-B access unit, without their start codes.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    // Where each start code begins, and where the unit behind it does.
    let mut codes = Vec::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        if data[index..index + 3] == [0, 0, 1] {
            codes.push((index, index + 3));
            index += 3;
        } else {
            index += 1;
        }
    }
    let mut units = Vec::with_capacity(codes.len());
    for (position, &(_, begin)) in codes.iter().enumerate() {
        let mut end = codes.get(position + 1).map_or(data.len(), |next| next.0);
        // A unit never ends in a zero byte: those belong to a four-byte start code
        // that follows, or are padding.
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            units.push(&data[begin..end]);
        }
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_units_at_both_kinds_of_start_code() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 4, 5, 0];
        let units = nal_units(&data);
        assert_eq!(units, vec![&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 4, 5]]);
    }

    #[test]
    fn data_without_a_start_code_has_no_units() {
        assert!(nal_units(&[1, 2, 3, 4]).is_empty());
        assert!(nal_units(&[]).is_empty());
    }

    /// Encodes flat pictures of known values, the first a key frame and the rest
    /// depending on it, and checks that VideoToolbox gives the same values back.
    #[test]
    fn decodes_an_encoded_stream() {
        use openh264::encoder::Encoder;
        use openh264::formats::YUVBuffer;

        const WIDTH: usize = 320;
        const HEIGHT: usize = 240;
        let mut encoder = Encoder::new().expect("an encoder");
        let mut decoder = VtDecoder::new().unwrap();
        for frame in 0..6u8 {
            let luma = 60 + 30 * frame;
            let mut planes = vec![luma; WIDTH * HEIGHT];
            planes.extend(std::iter::repeat_n(90u8, WIDTH * HEIGHT / 4));
            planes.extend(std::iter::repeat_n(200u8, WIDTH * HEIGHT / 4));
            let source = YUVBuffer::from_vec(planes, WIDTH, HEIGHT);
            let data = encoder.encode(&source).expect("an encoded frame").to_vec();

            let mut seen = Vec::new();
            let pictures = decoder
                .decode(&data, &mut |picture| {
                    let mean = |plane: &[u8], row_bytes: usize, rows: usize, step: usize, first: usize| {
                        let mut sum = 0u64;
                        let mut count = 0u64;
                        for row in 0..rows {
                            let line = &plane[row * picture.stride..row * picture.stride + row_bytes];
                            for value in line.iter().skip(first).step_by(step) {
                                sum += u64::from(*value);
                                count += 1;
                            }
                        }
                        (sum / count) as i32
                    };
                    seen.push((
                        picture.width,
                        picture.height,
                        mean(picture.y, picture.width, picture.height, 1, 0),
                        mean(picture.uv, picture.width, picture.height / 2, 2, 0),
                        mean(picture.uv, picture.width, picture.height / 2, 2, 1),
                    ));
                })
                .unwrap_or_else(|error| panic!("frame {frame}: {error}"));
            assert_eq!(pictures, 1, "frame {frame}");
            let (width, height, y, u, v) = seen[0];
            assert_eq!((width, height), (WIDTH, HEIGHT), "frame {frame}");
            assert!((y - i32::from(luma)).abs() <= 3, "frame {frame}: brightness {y}, wanted {luma}");
            assert!((u - 90).abs() <= 3 && (v - 200).abs() <= 3, "frame {frame}: colour {u}/{v}");
        }
    }

    #[test]
    fn a_frame_before_the_parameter_sets_is_an_error() {
        let mut decoder = VtDecoder::new().unwrap();
        let result = decoder.decode(&[0, 0, 0, 1, 0x65, 1, 2, 3], &mut |_| {});
        assert!(result.is_err());
    }
}
