//! Replays a session recorded with `mirrorcaster --record <file>` through the H.264
//! decoder, and reports how it went: pictures decoded, errors, and how fast.
//!
//! Run with: cargo run --release --example replay -- <file>

use std::time::Instant;

#[path = "../src/mf.rs"]
mod mf;

use openh264::OpenH264API;
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;

fn new_decoder(mode: &str) -> Decoder {
    match mode {
        "noflush" | "idleflush" => Decoder::with_api_config(
            OpenH264API::from_source(),
            DecoderConfig::new().flush_after_decode(Flush::NoFlush),
        ),
        _ => Decoder::new(),
    }
    .expect("a decoder")
}

/// Writes a picture's three planes, without row padding, to `picture_<frame>_<w>x<h>.yuv`.
fn save_picture(picture: &impl YUVSource, frame: u32) {
    let (width, height) = picture.dimensions();
    let (y_stride, u_stride, v_stride) = picture.strides();
    let mut out = Vec::with_capacity(width * height * 3 / 2);
    for row in 0..height {
        out.extend_from_slice(&picture.y()[row * y_stride..row * y_stride + width]);
    }
    for row in 0..height.div_ceil(2) {
        out.extend_from_slice(&picture.u()[row * u_stride..row * u_stride + width.div_ceil(2)]);
    }
    for row in 0..height.div_ceil(2) {
        out.extend_from_slice(&picture.v()[row * v_stride..row * v_stride + width.div_ceil(2)]);
    }
    let name = format!("picture_{frame}_{width}x{height}.yuv");
    std::fs::write(&name, out).expect("a writable picture file");
    println!("saved {name}");
}

/// The same replay through the decoder that ships with Windows.
fn replay_with_windows_decoder(data: &[u8], first: u32, save: u32) {
    let mut decoder = mf::MfDecoder::new().expect("the Windows H.264 decoder");
    let (mut frames, mut pictures, mut errors, mut bytes) = (0u32, 0u32, 0u32, 0usize);
    let mut size = (0, 0);
    let mut offset = 0;
    let started = Instant::now();
    while offset + 4 <= data.len() {
        let length = u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap()) as usize;
        offset += 4;
        if offset + length > data.len() {
            break;
        }
        let frame = &data[offset..offset + length];
        offset += length;
        frames += 1;
        if frames < first {
            continue;
        }
        bytes += length;
        let result = decoder.decode(frame, &mut |picture| {
            pictures += 1;
            if (picture.width, picture.height) != size {
                size = (picture.width, picture.height);
                println!("frame {frames}: picture size {}x{} (stride {})", size.0, size.1, picture.stride);
            }
            if frames == save {
                let (width, height) = (picture.width, picture.height);
                let mut out = Vec::with_capacity(width * height * 3 / 2);
                for row in 0..height {
                    out.extend_from_slice(&picture.y[row * picture.stride..row * picture.stride + width]);
                }
                for component in 0..2 {
                    for row in 0..height.div_ceil(2) {
                        let line = &picture.uv[row * picture.stride..row * picture.stride + width.div_ceil(2) * 2];
                        out.extend(line.iter().skip(component).step_by(2));
                    }
                }
                let name = format!("picture_mf_{frames}_{width}x{height}.yuv");
                std::fs::write(&name, out).expect("a writable picture file");
                println!("saved {name}");
            }
        });
        if let Err(error) = result {
            errors += 1;
            if errors <= 5 {
                println!("frame {frames} ({length} bytes): {error}");
            }
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{frames} frames, {bytes} bytes: {pictures} pictures, {errors} errors, {:.0} frames a second",
        f64::from(frames) / seconds.max(0.001)
    );
}

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: replay <recorded file>");
        std::process::exit(2);
    };
    let data = std::fs::read(&path).expect("a readable recording");
    // Optional: the frame to start at (it should be a key frame), and a decoder mode.
    let first: u32 = std::env::args().nth(2).and_then(|text| text.parse().ok()).unwrap_or(1);
    let mode = std::env::args().nth(3).unwrap_or_default();
    // Optional: a frame whose picture is saved as tightly packed planes, to look at.
    let save: u32 = std::env::args().nth(4).and_then(|text| text.parse().ok()).unwrap_or(0);

    if mode == "mf" {
        replay_with_windows_decoder(&data, first, save);
        return;
    }
    let mut decoder = new_decoder(&mode);
    let (mut frames, mut pictures, mut errors, mut bytes) = (0u32, 0u32, 0u32, 0usize);
    let mut size = (0, 0);
    let mut state = String::new();
    let (mut flushed, mut flushes) = (0u32, 0u32);
    let mut offset = 0;
    let started = Instant::now();
    while offset + 4 <= data.len() {
        let length = u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap()) as usize;
        offset += 4;
        if offset + length > data.len() {
            break;
        }
        let frame = &data[offset..offset + length];
        offset += length;
        frames += 1;
        if frames < first {
            continue;
        }
        bytes += length;
        // A frame that starts with a sequence parameter set may change the picture
        // size; the program starts a fresh decoder when one of those fails.
        let has_parameters = frame.get(4).map(|header| header & 0x1F) == Some(7);
        let mut outcome = decoder.decode(frame).map(|picture| {
            picture.map(|p| {
                if frames == save {
                    save_picture(&p, frames);
                }
                p.dimensions()
            })
        });
        if outcome.is_err() && has_parameters {
            decoder = new_decoder(&mode);
            outcome = decoder.decode(frame).map(|picture| picture.map(|p| p.dimensions()));
        }
        match outcome {
            Ok(Some(dimensions)) => {
                pictures += 1;
                if dimensions != size {
                    size = dimensions;
                    println!("frame {frames}: picture size {}x{}", size.0, size.1);
                }
            }
            Ok(None) => {}
            Err(error) => {
                errors += 1;
                let text = error.to_string();
                let code = text
                    .split("Native:")
                    .nth(1)
                    .and_then(|rest| rest.split('.').next())
                    .unwrap_or("?")
                    .to_owned();
                if state != code {
                    println!("frame {frames} ({length} bytes, {bytes} so far): errors start, code {code}");
                    state = code;
                }
                continue;
            }
        }
        // Now and then, ask for whatever the decoder is holding back, the way the
        // program does when the phone stops sending for a moment.
        if mode == "idleflush" && frames % 30 == 0 {
            match decoder.flush_remaining() {
                Ok(held) => {
                    flushed += held.len() as u32;
                    flushes += 1;
                }
                Err(error) => println!("frame {frames}: flush failed: {error}"),
            }
        }
        if !state.is_empty() {
            println!("frame {frames} ({length} bytes): decoding again{}", if has_parameters { " (new parameter sets)" } else { "" });
            state.clear();
        }
    }
    let held_at_end = decoder.flush_remaining().map(|held| held.len()).unwrap_or(0);
    println!("{flushes} flushes returned {flushed} pictures; {held_at_end} held at the end");
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{frames} frames, {bytes} bytes: {pictures} pictures, {errors} errors, {:.0} frames a second",
        f64::from(frames) / seconds.max(0.001)
    );
}
