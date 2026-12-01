//! Audio: decoding what a client sends and playing it on the default output device.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rust_airplay::{AudioCodec, AudioConfig, AudioFrame, AudioStream, RenderError};

use crate::shared::{Shared, lock};

/// The rate and layout every AirPlay audio format arrives in.
const SOURCE_RATE: u32 = 44_100;
const SOURCE_CHANNELS: usize = 2;

/// How much audio is collected before playback starts, to ride out network jitter.
const TARGET_FRAMES: usize = SOURCE_RATE as usize * 70 / 1000;
/// Above this the queue is trimmed, so sound never drifts far behind the picture.
const MAX_FRAMES: usize = SOURCE_RATE as usize * 350 / 1000;

// ---------------------------------------------------------------------------------------
// Output device
// ---------------------------------------------------------------------------------------

struct Inner {
    /// Interleaved stereo samples at [`SOURCE_RATE`], waiting to be played.
    queue: Mutex<VecDeque<f32>>,
    /// Set when the output stream has to be built again (device changed or failed).
    restart: AtomicBool,
    shared: Arc<Shared>,
}

/// Plays queued samples on the default output device.
///
/// The device stream lives on its own thread for the life of the program and plays
/// silence while nothing is queued, so opening a session costs nothing.
#[derive(Clone)]
pub struct AudioOutput {
    inner: Arc<Inner>,
}

impl fmt::Debug for AudioOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("AudioOutput").finish_non_exhaustive()
    }
}

impl AudioOutput {
    pub fn start(shared: Arc<Shared>) -> Self {
        let inner = Arc::new(Inner {
            queue: Mutex::new(VecDeque::with_capacity(MAX_FRAMES * SOURCE_CHANNELS * 2)),
            restart: AtomicBool::new(false),
            shared,
        });
        let spawned = std::thread::Builder::new().name("audio-output".into()).spawn({
            let inner = Arc::clone(&inner);
            move || device_loop(&inner)
        });
        if let Err(error) = spawned {
            log::error!("cannot start the audio thread: {error}");
        }
        Self { inner }
    }

    /// Queues interleaved stereo samples for playback.
    fn push(&self, samples: &[i16]) {
        let mut queue = lock(&self.inner.queue);
        queue.extend(samples.iter().map(|&sample| f32::from(sample) / 32768.0));
        let frames = queue.len() / SOURCE_CHANNELS;
        if frames > MAX_FRAMES {
            let excess = (frames - TARGET_FRAMES) * SOURCE_CHANNELS;
            queue.drain(..excess);
            log::debug!("audio queue trimmed by {} frames", excess / SOURCE_CHANNELS);
        }
    }

    fn clear(&self) {
        lock(&self.inner.queue).clear();
    }
}

/// Keeps an output stream alive, rebuilding it when the device goes away or changes.
fn device_loop(inner: &Arc<Inner>) {
    let mut last_failure = String::new();
    loop {
        inner.restart.store(false, Ordering::Relaxed);
        let stream = match build_stream(inner) {
            Ok(stream) => {
                last_failure.clear();
                Some(stream)
            }
            Err(error) => {
                if error != last_failure {
                    log::warn!("no audio output: {error}");
                    last_failure = error;
                }
                None
            }
        };
        let since = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(200));
            if inner.restart.load(Ordering::Relaxed) {
                break;
            }
            // Without a stream, look for a device again every few seconds.
            if stream.is_none() && since.elapsed() > Duration::from_secs(3) {
                break;
            }
        }
        drop(stream);
    }
}

fn build_stream(inner: &Arc<Inner>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_owned())?;
    let supported = device
        .default_output_config()
        .map_err(|error| format!("cannot read the device format: {error}"))?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    log::info!("audio output: {rate} Hz, {channels} channels, {format}");

    let mut player = Player::new(Arc::clone(inner), rate, channels);
    let on_error = {
        let inner = Arc::clone(inner);
        move |error: cpal::Error| {
            log::warn!("audio output error: {error}");
            inner.restart.store(true, Ordering::Relaxed);
        }
    };
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| player.fill(data),
            on_error,
            None,
        ),
        cpal::SampleFormat::I16 => {
            let mut scratch = Vec::new();
            device.build_output_stream(
                config,
                move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                    scratch.resize(data.len(), 0.0);
                    player.fill(&mut scratch);
                    for (out, &sample) in data.iter_mut().zip(&scratch) {
                        *out = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                on_error,
                None,
            )
        }
        other => return Err(format!("unsupported device sample format {other}")),
    }
    .map_err(|error| format!("cannot open the output stream: {error}"))?;
    stream
        .play()
        .map_err(|error| format!("cannot start the output stream: {error}"))?;
    Ok(stream)
}

/// Pulls samples off the queue and resamples them to the device's rate and layout.
struct Player {
    inner: Arc<Inner>,
    channels: usize,
    /// Source frames consumed per output frame.
    step: f64,
    /// Position between `history[1]` and `history[2]`, from 0 to 1.
    position: f64,
    /// The last four source frames, for cubic interpolation.
    history: [[f32; 2]; 4],
    /// True while the queue is filling up to its target.
    priming: bool,
    scratch: Vec<f32>,
}

impl Player {
    fn new(inner: Arc<Inner>, device_rate: u32, channels: usize) -> Self {
        Self {
            inner,
            channels: channels.max(1),
            step: f64::from(SOURCE_RATE) / f64::from(device_rate.max(1)),
            position: 0.0,
            history: [[0.0; 2]; 4],
            priming: true,
            scratch: Vec::new(),
        }
    }

    fn fill(&mut self, out: &mut [f32]) {
        let frames = out.len() / self.channels;
        let needed = (self.position + frames as f64 * self.step).floor() as usize;

        self.scratch.clear();
        {
            let mut queue = lock(&self.inner.queue);
            let available = queue.len() / SOURCE_CHANNELS;
            if self.priming && available >= TARGET_FRAMES {
                self.priming = false;
            }
            if !self.priming {
                let take = needed.min(available);
                self.scratch.extend(queue.drain(..take * SOURCE_CHANNELS));
                if take < needed {
                    // Ran dry: play silence until the queue has filled again.
                    self.priming = true;
                }
            }
        }
        self.scratch.resize(needed * SOURCE_CHANNELS, 0.0);

        let gain = self.inner.shared.volume();
        let mut next = 0;
        for frame in out.chunks_mut(self.channels) {
            self.position += self.step;
            while self.position >= 1.0 {
                self.position -= 1.0;
                let incoming = if next < needed {
                    [self.scratch[next * 2], self.scratch[next * 2 + 1]]
                } else {
                    [0.0; 2]
                };
                next += 1;
                self.history.rotate_left(1);
                self.history[3] = incoming;
            }
            let t = self.position as f32;
            let [h0, h1, h2, h3] = self.history;
            let left = cubic(h0[0], h1[0], h2[0], h3[0], t) * gain;
            let right = cubic(h0[1], h1[1], h2[1], h3[1], t) * gain;
            match frame {
                [mono] => *mono = (left + right) * 0.5,
                [first, second, rest @ ..] => {
                    *first = left;
                    *second = right;
                    rest.fill(0.0);
                }
                [] => {}
            }
        }
    }
}

/// Catmull-Rom interpolation between `y1` and `y2`.
#[inline]
fn cubic(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let a = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
    let b = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c = -0.5 * y0 + 0.5 * y2;
    ((a * t + b) * t + c) * t + y1
}

// ---------------------------------------------------------------------------------------
// One client's audio stream
// ---------------------------------------------------------------------------------------

enum Codec {
    AacEld(fdk_aac::dec::Decoder),
    Alac(alac::Decoder),
}

struct Decoding {
    codec: Codec,
    pcm: Vec<i16>,
}

/// The audio half of a session: decodes each frame and queues it for playback.
pub struct MirrorAudio {
    decoding: Mutex<Decoding>,
    output: AudioOutput,
    shared: Arc<Shared>,
    closed: AtomicBool,
    errors: AtomicU64,
}

impl fmt::Debug for MirrorAudio {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("MirrorAudio").finish_non_exhaustive()
    }
}

impl MirrorAudio {
    pub fn open(
        config: AudioConfig,
        output: AudioOutput,
        shared: Arc<Shared>,
    ) -> Result<Self, RenderError> {
        if config.sample_rate != SOURCE_RATE || usize::from(config.channels) != SOURCE_CHANNELS {
            return Err(RenderError::Unavailable(format!(
                "unsupported audio layout: {} Hz, {} channels",
                config.sample_rate, config.channels
            )));
        }
        let decoding = match config.codec {
            AudioCodec::AacEld => {
                let mut decoder = fdk_aac::dec::Decoder::new(fdk_aac::dec::Transport::Raw);
                // The AudioSpecificConfig of what a mirroring client sends: AAC-ELD,
                // 44.1 kHz, stereo, 480 samples a frame.
                decoder
                    .config_raw(&[0xF8, 0xE8, 0x50, 0x00])
                    .map_err(|error| {
                        RenderError::Unavailable(format!("AAC-ELD decoder: {}", error.message()))
                    })?;
                Decoding {
                    codec: Codec::AacEld(decoder),
                    pcm: vec![0; 8192],
                }
            }
            AudioCodec::Alac => {
                let parameters = format!(
                    "{} 0 16 40 10 14 {} 255 0 0 {}",
                    config.samples_per_frame, config.channels, config.sample_rate
                );
                let info = alac::StreamInfo::from_sdp_format_parameters(&parameters)
                    .map_err(|error| RenderError::Unavailable(format!("ALAC decoder: {error}")))?;
                let samples = info.max_samples_per_packet() as usize;
                Decoding {
                    codec: Codec::Alac(alac::Decoder::new(info)),
                    pcm: vec![0; samples],
                }
            }
            other => {
                return Err(RenderError::Unavailable(format!(
                    "unsupported audio coding {}",
                    other.name()
                )));
            }
        };
        output.clear();
        shared.audio_active.store(true, Ordering::Relaxed);
        shared.repaint();
        Ok(Self {
            decoding: Mutex::new(decoding),
            output,
            shared,
            closed: AtomicBool::new(false),
            errors: AtomicU64::new(0),
        })
    }

    fn report(&self, what: &str) {
        let count = self.errors.fetch_add(1, Ordering::Relaxed) + 1;
        if count <= 5 || count % 500 == 0 {
            log::warn!("audio decode error #{count}: {what}");
        }
    }

    fn shut(&self) {
        if !self.closed.swap(true, Ordering::Relaxed) {
            self.output.clear();
            self.shared.audio_active.store(false, Ordering::Relaxed);
            self.shared.repaint();
            log::info!("audio stream closed");
        }
    }
}

impl AudioStream for MirrorAudio {
    fn push(&self, frame: AudioFrame) -> Result<(), RenderError> {
        if frame.data.is_empty() {
            return Ok(());
        }
        let mut guard = lock(&self.decoding);
        let Decoding { codec, pcm } = &mut *guard;
        match codec {
            Codec::AacEld(decoder) => {
                if let Err(error) = decoder.fill(&frame.data) {
                    self.report(error.message());
                    return Ok(());
                }
                match decoder.decode_frame(pcm) {
                    Ok(()) => {
                        let samples = decoder.decoded_frame_size().min(pcm.len());
                        self.output.push(&pcm[..samples]);
                    }
                    Err(error) => self.report(error.message()),
                }
            }
            Codec::Alac(decoder) => match decoder.decode_packet(&frame.data, pcm.as_mut_slice()) {
                Ok(samples) => self.output.push(samples),
                Err(error) => self.report(&error.to_string()),
            },
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), RenderError> {
        self.output.clear();
        Ok(())
    }

    fn close(&self) -> Result<(), RenderError> {
        self.shut();
        Ok(())
    }
}

impl Drop for MirrorAudio {
    fn drop(&mut self) {
        self.shut();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolation_passes_through_its_end_points() {
        assert_eq!(cubic(0.0, 1.0, 2.0, 3.0, 0.0), 1.0);
        assert!((cubic(0.0, 1.0, 2.0, 3.0, 1.0) - 2.0).abs() < 1e-6);
        assert!((cubic(0.0, 1.0, 2.0, 3.0, 0.5) - 1.5).abs() < 1e-6);
    }
}
