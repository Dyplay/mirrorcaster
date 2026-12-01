//! Mirror video: H.264 decoding and colour conversion.
//!
//! The receiver hands over Annex-B access units. A decoder thread turns each into a
//! picture and leaves the newest one where the window picks it up.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::Color32;
use rayon::prelude::*;
use rust_airplay::{RenderError, VideoFrame, VideoStream};

use crate::mf::{MfDecoder, Nv12};
use crate::shared::{Picture, Shared, lock};

enum Message {
    Frame(VideoFrame),
    Flush,
}

/// The video half of a mirror session.
pub struct MirrorVideo {
    sender: Mutex<Option<Sender<Message>>>,
    /// Frames sent to the decoder thread that it has not taken yet.
    pending: Arc<AtomicUsize>,
    shared: Arc<Shared>,
}

impl fmt::Debug for MirrorVideo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("MirrorVideo").finish_non_exhaustive()
    }
}

impl MirrorVideo {
    pub fn open(shared: Arc<Shared>) -> Result<Self, RenderError> {
        let (sender, receiver) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        *lock(&shared.picture) = None;
        std::thread::Builder::new()
            .name("video-decode".into())
            .spawn({
                let pending = Arc::clone(&pending);
                let shared = Arc::clone(&shared);
                move || decode_loop(&receiver, &pending, &shared)
            })
            .map_err(|error| RenderError::Unavailable(format!("decoder thread: {error}")))?;
        shared.video_active.store(true, Ordering::Relaxed);
        shared.repaint();
        Ok(Self {
            sender: Mutex::new(Some(sender)),
            pending,
            shared,
        })
    }

    fn send(&self, message: Message) -> Result<(), RenderError> {
        let guard = lock(&self.sender);
        let sender = guard
            .as_ref()
            .ok_or_else(|| RenderError::Failed("the video stream is closed".into()))?;
        sender
            .send(message)
            .map_err(|_| RenderError::Failed("the video decoder stopped".into()))
    }

    fn shut(&self) {
        if lock(&self.sender).take().is_some() {
            self.shared.video_active.store(false, Ordering::Relaxed);
            *lock(&self.shared.picture) = None;
            self.shared.repaint();
            log::info!("video stream closed");
        }
    }
}

impl VideoStream for MirrorVideo {
    fn push(&self, frame: VideoFrame) -> Result<(), RenderError> {
        self.pending.fetch_add(1, Ordering::Relaxed);
        let sent = self.send(Message::Frame(frame));
        if sent.is_err() {
            self.pending.fetch_sub(1, Ordering::Relaxed);
        }
        sent
    }

    fn flush(&self) -> Result<(), RenderError> {
        self.send(Message::Flush)
    }

    fn close(&self) -> Result<(), RenderError> {
        self.shut();
        Ok(())
    }
}

impl Drop for MirrorVideo {
    fn drop(&mut self) {
        self.shut();
    }
}

fn new_decoder() -> Option<MfDecoder> {
    match MfDecoder::new() {
        Ok(decoder) => Some(decoder),
        Err(error) => {
            log::error!("cannot start the H.264 decoder: {error}");
            None
        }
    }
}

/// Where every received frame is also written, when a recording was asked for.
static DUMP_PATH: OnceLock<PathBuf> = OnceLock::new();

/// The most a recording may grow to, so a forgotten switch cannot fill the disk.
const DUMP_LIMIT: u64 = 400 * 1024 * 1024;

/// Records every received video frame to `path`, for replaying a session later.
///
/// The file holds the frames exactly as the decoder gets them, each behind its length
/// as four big-endian bytes; the `replay` example reads it back.
pub fn record_frames_to(path: PathBuf) {
    let _ = DUMP_PATH.set(path);
}

/// Plays a recording made with `--record` into the window, at the pace it was
/// probably captured, as if a phone were sending it. For checking the picture path
/// without a phone.
pub fn play_recording(path: PathBuf, shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new().name("replay".into()).spawn(move || {
        let data = match std::fs::read(&path) {
            Ok(data) => data,
            Err(error) => {
                log::error!("cannot read the recording {}: {error}", path.display());
                return;
            }
        };
        // Give the window a moment to appear.
        std::thread::sleep(Duration::from_millis(1500));
        let Ok(stream) = MirrorVideo::open(shared) else {
            return;
        };
        log::info!("playing the recording {}", path.display());
        let mut offset = 0;
        while offset + 4 <= data.len() {
            let length = u32::from_be_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]) as usize;
            offset += 4;
            if offset + length > data.len() {
                break;
            }
            let frame = VideoFrame {
                data: data[offset..offset + length].to_vec(),
                timestamp: 0,
                keyframe: false,
            };
            offset += length;
            if stream.push(frame).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        log::info!("the recording has ended");
        // Leave the last picture up for a while before going back to the idle screen.
        std::thread::sleep(Duration::from_secs(20));
    });
    if let Err(error) = spawned {
        log::error!("cannot start the replay thread: {error}");
    }
}

struct Recording {
    file: std::io::BufWriter<std::fs::File>,
    written: u64,
}

impl Recording {
    fn open() -> Option<Self> {
        let path = DUMP_PATH.get()?;
        match std::fs::OpenOptions::new().create(true).append(true).open(path) {
            Ok(file) => {
                log::info!("recording video frames to {}", path.display());
                Some(Self {
                    written: file.metadata().map(|data| data.len()).unwrap_or(0),
                    file: std::io::BufWriter::new(file),
                })
            }
            Err(error) => {
                log::warn!("cannot record video frames to {}: {error}", path.display());
                None
            }
        }
    }

    fn write(&mut self, frame: &[u8]) {
        use std::io::Write;
        if self.written > DUMP_LIMIT {
            return;
        }
        let length = (frame.len() as u32).to_be_bytes();
        if self.file.write_all(&length).and_then(|()| self.file.write_all(frame)).is_ok() {
            self.written += 4 + frame.len() as u64;
        }
    }
}

fn decode_loop(receiver: &Receiver<Message>, pending: &AtomicUsize, shared: &Shared) {
    let Some(mut decoder) = new_decoder() else {
        return;
    };
    let mut recording = Recording::open();
    let mut colour = Colour::default();
    let mut size = (0usize, 0usize);
    let mut last_shown = Instant::now();
    let mut errors = 0u64;

    while let Ok(message) = receiver.recv() {
        let frame = match message {
            Message::Frame(frame) => frame,
            Message::Flush => {
                log::debug!("video flush");
                continue;
            }
        };
        let behind = pending.fetch_sub(1, Ordering::Relaxed).saturating_sub(1);
        if let Some(recording) = &mut recording {
            recording.write(&frame.data);
        }

        // A parameter set at the front says how the colours are coded.
        let has_parameters = first_nal_type(&frame.data) == Some(NAL_SPS);
        if has_parameters {
            if let Some(found) = sps_colour(&frame.data) {
                if found != colour {
                    log::info!("video colour: {found:?}");
                }
                colour = found;
            }
        }

        // When frames are queued up, decode them all but only show the newest: every
        // frame is needed as a reference, but converting one nobody sees is wasted time.
        let show = behind == 0 || last_shown.elapsed() > Duration::from_millis(100);

        let mut outcome = decode_one(&mut decoder, &frame.data, show, colour);
        if outcome.is_err() && has_parameters {
            // New parameter sets can describe a new picture size (the device was
            // rotated). A fresh decoder starts cleanly from them.
            if let Some(fresh) = new_decoder() {
                decoder = fresh;
                outcome = decode_one(&mut decoder, &frame.data, show, colour);
            }
        }
        match outcome {
            Ok(Some(picture)) => {
                if (picture.width, picture.height) != size {
                    size = (picture.width, picture.height);
                    log::info!("video size: {}x{}", size.0, size.1);
                }
                last_shown = Instant::now();
                shared.frames_decoded.fetch_add(1, Ordering::Relaxed);
                *lock(&shared.picture) = Some(picture);
                shared.repaint();
            }
            Ok(None) => {}
            Err(error) => {
                errors += 1;
                if errors <= 5 || errors % 100 == 0 {
                    log::warn!("H.264 decode error #{errors}: {error}");
                }
            }
        }
    }
}

fn decode_one(
    decoder: &mut MfDecoder,
    data: &[u8],
    show: bool,
    colour: Colour,
) -> Result<Option<Picture>, String> {
    let mut newest = None;
    decoder.decode(data, &mut |decoded| {
        if show {
            newest = convert(&decoded, colour);
        }
    })?;
    Ok(newest)
}

// ---------------------------------------------------------------------------------------
// Colour conversion
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Matrix {
    Bt601,
    Bt709,
}

/// How the luma and chroma samples map to RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Colour {
    matrix: Matrix,
    full_range: bool,
}

impl Default for Colour {
    fn default() -> Self {
        Self {
            matrix: Matrix::Bt709,
            full_range: false,
        }
    }
}

/// Fixed-point factors, scaled by 2^13.
struct Factors {
    y_offset: i32,
    y: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

const SHIFT: i32 = 13;

impl Factors {
    fn new(colour: Colour) -> Self {
        let (kr, kb) = match colour.matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
        };
        let kg = 1.0 - kr - kb;
        let (y_scale, c_scale, y_offset) = if colour.full_range {
            (1.0, 1.0, 0)
        } else {
            (255.0 / 219.0, 255.0 / 224.0, 16)
        };
        let fixed = |value: f64| (value * f64::from(1 << SHIFT)).round() as i32;
        Self {
            y_offset,
            y: fixed(y_scale),
            rv: fixed(2.0 * (1.0 - kr) * c_scale),
            gu: fixed(2.0 * kb * (1.0 - kb) / kg * c_scale),
            gv: fixed(2.0 * kr * (1.0 - kr) / kg * c_scale),
            bu: fixed(2.0 * (1.0 - kb) * c_scale),
        }
    }
}

fn convert(picture: &Nv12<'_>, colour: Colour) -> Option<Picture> {
    let (width, height, stride) = (picture.width, picture.height, picture.stride);
    // Each chroma row holds a pair of bytes for every two pixels.
    let chroma_bytes = width.div_ceil(2) * 2;
    if width == 0
        || height == 0
        || chroma_bytes > stride
        || picture.y.len() < (height - 1) * stride + width
        || picture.uv.len() < (height.div_ceil(2) - 1) * stride + chroma_bytes
    {
        return None;
    }
    let (y_plane, uv_plane) = (picture.y, picture.uv);

    let factors = Factors::new(colour);
    let mut pixels = vec![Color32::BLACK; width * height];
    const ROWS_PER_TASK: usize = 16;
    pixels
        .par_chunks_mut(width * ROWS_PER_TASK)
        .enumerate()
        .for_each(|(task, block)| {
            for (offset, out) in block.chunks_mut(width).enumerate() {
                let row = task * ROWS_PER_TASK + offset;
                let y_row = &y_plane[row * stride..row * stride + width];
                let uv_row = &uv_plane[(row / 2) * stride..(row / 2) * stride + chroma_bytes];
                convert_row(out, y_row, uv_row, &factors);
            }
        });
    Some(Picture {
        width,
        height,
        pixels,
    })
}

/// Converts one row. `uv_row` holds the two colour components in turn, one pair for
/// every two pixels.
#[inline]
fn convert_row(out: &mut [Color32], y_row: &[u8], uv_row: &[u8], f: &Factors) {
    const ROUND: i32 = 1 << (SHIFT - 1);
    for (x, (pixel, &luma)) in out.iter_mut().zip(y_row).enumerate() {
        let pair = x & !1;
        let y = (i32::from(luma) - f.y_offset) * f.y + ROUND;
        let u = i32::from(uv_row[pair]) - 128;
        let v = i32::from(uv_row[pair + 1]) - 128;
        let r = ((y + f.rv * v) >> SHIFT).clamp(0, 255) as u8;
        let g = ((y - f.gu * u - f.gv * v) >> SHIFT).clamp(0, 255) as u8;
        let b = ((y + f.bu * u) >> SHIFT).clamp(0, 255) as u8;
        *pixel = Color32::from_rgb(r, g, b);
    }
}

// ---------------------------------------------------------------------------------------
// Reading the colour description out of a sequence parameter set
// ---------------------------------------------------------------------------------------

const NAL_SPS: u8 = 7;

/// The position after the first start code, if the data begins with one.
fn first_nal_start(data: &[u8]) -> Option<usize> {
    if data.starts_with(&[0, 0, 0, 1]) {
        Some(4)
    } else if data.starts_with(&[0, 0, 1]) {
        Some(3)
    } else {
        None
    }
}

fn first_nal_type(data: &[u8]) -> Option<u8> {
    let start = first_nal_start(data)?;
    data.get(start).map(|header| header & 0x1F)
}

/// Reads the colour description from the parameter set at the front of `data`.
fn sps_colour(data: &[u8]) -> Option<Colour> {
    let start = first_nal_start(data)?;
    let body = &data[start..];
    // The parameter set ends where the next start code begins.
    let end = body
        .windows(3)
        .position(|window| window == [0, 0, 1])
        .unwrap_or(body.len());
    // Skip the one-byte unit header, and drop the escape bytes inside the payload.
    let mut payload = Vec::with_capacity(end);
    let mut zeros = 0;
    for &byte in body.get(1..end)? {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        payload.push(byte);
    }
    parse_sps(&payload)
}

struct Bits<'a> {
    data: &'a [u8],
    position: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.position / 8)?;
        let bit = (byte >> (7 - self.position % 8)) & 1;
        self.position += 1;
        Some(u32::from(bit))
    }

    fn bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Some(value)
    }

    /// An unsigned Exp-Golomb number.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    /// A signed Exp-Golomb number.
    fn se(&mut self) -> Option<i32> {
        let value = self.ue()?;
        let magnitude = value.div_ceil(2) as i32;
        Some(if value % 2 == 1 { magnitude } else { -magnitude })
    }
}

fn parse_sps(payload: &[u8]) -> Option<Colour> {
    let mut bits = Bits {
        data: payload,
        position: 0,
    };
    let profile = bits.bits(8)?;
    bits.bits(16)?; // constraint flags and level
    bits.ue()?; // parameter set id
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma_format = bits.ue()?;
        if chroma_format == 3 {
            bits.bit()?;
        }
        bits.ue()?; // luma bit depth
        bits.ue()?; // chroma bit depth
        bits.bit()?; // transform bypass
        if bits.bit()? == 1 {
            let lists = if chroma_format == 3 { 12 } else { 8 };
            for index in 0..lists {
                if bits.bit()? == 1 {
                    let size = if index < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + bits.se()? + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    bits.ue()?; // frame number bits
    match bits.ue()? {
        0 => {
            bits.ue()?;
        }
        1 => {
            bits.bit()?;
            bits.se()?;
            bits.se()?;
            for _ in 0..bits.ue()? {
                bits.se()?;
            }
        }
        _ => {}
    }
    bits.ue()?; // reference frames
    bits.bit()?; // gaps allowed
    let width_in_macroblocks = bits.ue()? + 1;
    let height_in_map_units = bits.ue()? + 1;
    if bits.bit()? == 0 {
        bits.bit()?; // adaptive frame/field
    }
    bits.bit()?; // direct 8x8 inference
    if bits.bit()? == 1 {
        for _ in 0..4 {
            bits.ue()?; // cropping
        }
    }

    // Without a description, high-definition pictures are taken as BT.709.
    let high_definition = width_in_macroblocks * 16 >= 1280 || height_in_map_units * 16 >= 720;
    let mut colour = Colour {
        matrix: if high_definition {
            Matrix::Bt709
        } else {
            Matrix::Bt601
        },
        full_range: false,
    };
    if bits.bit()? == 0 {
        return Some(colour); // no usability information
    }
    if bits.bit()? == 1 {
        // aspect ratio
        if bits.bits(8)? == 255 {
            bits.bits(32)?;
        }
    }
    if bits.bit()? == 1 {
        bits.bit()?; // overscan
    }
    if bits.bit()? == 1 {
        bits.bits(3)?; // video format
        colour.full_range = bits.bit()? == 1;
        if bits.bit()? == 1 {
            bits.bits(16)?; // primaries and transfer
            match bits.bits(8)? {
                1 => colour.matrix = Matrix::Bt709,
                5 | 6 => colour.matrix = Matrix::Bt601,
                _ => {}
            }
        }
    }
    Some(colour)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_numbers() {
        // 1, 010, 011, 00100 -> 0, 1, 2, 3
        let mut bits = Bits {
            data: &[0b1010_0110, 0b0100_0000],
            position: 0,
        };
        assert_eq!(bits.ue(), Some(0));
        assert_eq!(bits.ue(), Some(1));
        assert_eq!(bits.ue(), Some(2));
        assert_eq!(bits.ue(), Some(3));
    }

    #[test]
    fn signed_exp_golomb_numbers() {
        // 010 -> +1, 011 -> -1
        let mut bits = Bits {
            data: &[0b0100_1100],
            position: 0,
        };
        assert_eq!(bits.se(), Some(1));
        assert_eq!(bits.se(), Some(-1));
    }

    #[test]
    fn limited_range_grey_and_white() {
        let factors = Factors::new(Colour::default());
        let mut out = [Color32::BLACK; 2];
        convert_row(&mut out, &[16, 235], &[128, 128], &factors);
        assert_eq!(out[0], Color32::from_rgb(0, 0, 0));
        assert_eq!(out[1], Color32::from_rgb(255, 255, 255));
    }

    #[test]
    fn full_range_passes_luma_through() {
        let factors = Factors::new(Colour {
            matrix: Matrix::Bt709,
            full_range: true,
        });
        let mut out = [Color32::BLACK; 1];
        convert_row(&mut out, &[200], &[128, 128], &factors);
        assert_eq!(out[0], Color32::from_rgb(200, 200, 200));
    }

    #[test]
    fn sps_of_a_baseline_stream_without_description() {
        // A 1280x720 baseline SPS: profile 66, no VUI.
        // profile(66) constraints(0) level(31) | ue(0) sps id | ue(0) frame num |
        // ue(0) poc type | ue(0) poc lsb | ue(1) refs | 0 gaps | ue(79) width |
        // ue(44) height | 1 frame only | 1 direct | 0 crop | 0 vui
        let mut writer = BitWriter::default();
        writer.bits(66, 8);
        writer.bits(0, 8);
        writer.bits(31, 8);
        for value in [0, 0, 0, 0, 1] {
            writer.ue(value);
        }
        writer.bits(0, 1);
        writer.ue(79);
        writer.ue(44);
        writer.bits(1, 1);
        writer.bits(1, 1);
        writer.bits(0, 1);
        writer.bits(0, 1);
        let colour = parse_sps(&writer.finish()).expect("a readable SPS");
        assert_eq!(colour, Colour::default());
    }

    #[test]
    fn sps_with_full_range_bt601() {
        let mut writer = BitWriter::default();
        writer.bits(66, 8);
        writer.bits(0, 8);
        writer.bits(31, 8);
        for value in [0, 0, 0, 0, 1] {
            writer.ue(value);
        }
        writer.bits(0, 1);
        writer.ue(79);
        writer.ue(44);
        writer.bits(1, 1);
        writer.bits(1, 1);
        writer.bits(0, 1);
        writer.bits(1, 1); // vui present
        writer.bits(0, 1); // no aspect ratio
        writer.bits(0, 1); // no overscan
        writer.bits(1, 1); // video signal type
        writer.bits(5, 3);
        writer.bits(1, 1); // full range
        writer.bits(1, 1); // colour description
        writer.bits(6, 8);
        writer.bits(6, 8);
        writer.bits(6, 8); // BT.601
        let colour = parse_sps(&writer.finish()).expect("a readable SPS");
        assert_eq!(
            colour,
            Colour {
                matrix: Matrix::Bt601,
                full_range: true
            }
        );
    }

    #[derive(Default)]
    struct BitWriter {
        bytes: Vec<u8>,
        used: usize,
    }

    impl BitWriter {
        fn bits(&mut self, value: u32, count: u32) {
            for index in (0..count).rev() {
                if self.used % 8 == 0 {
                    self.bytes.push(0);
                }
                let bit = ((value >> index) & 1) as u8;
                *self.bytes.last_mut().unwrap() |= bit << (7 - self.used % 8);
                self.used += 1;
            }
        }

        fn ue(&mut self, value: u32) {
            let coded = value + 1;
            let length = 32 - coded.leading_zeros();
            self.bits(0, length - 1);
            self.bits(coded, length);
        }

        fn finish(mut self) -> Vec<u8> {
            self.bits(1, 1); // stop bit
            self.bytes
        }
    }
}
