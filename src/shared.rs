//! State shared between the receiver threads and the window.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use eframe::egui;

/// One decoded picture, ready to be uploaded as a texture.
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<egui::Color32>,
}

/// What the receiver is doing, as shown on the idle screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiverStatus {
    Starting,
    Listening,
    Failed(String),
}

pub struct Shared {
    /// The newest decoded picture the window has not taken yet.
    pub picture: Mutex<Option<Picture>>,
    /// True while a mirror stream is open.
    pub video_active: AtomicBool,
    /// True while an audio stream is open.
    pub audio_active: AtomicBool,
    /// Pictures decoded since the start, for the statistics overlay.
    pub frames_decoded: AtomicU64,
    /// Linear playback gain, stored as `f32` bits.
    volume_bits: AtomicU32,
    pub status: Mutex<ReceiverStatus>,
    /// The addresses the receiver is announced on, for the idle screen.
    addresses: Mutex<Vec<String>>,
    /// The egui context, so other threads can wake the window.
    ctx: OnceLock<egui::Context>,
}

impl Shared {
    pub fn new() -> Self {
        Self {
            picture: Mutex::new(None),
            video_active: AtomicBool::new(false),
            audio_active: AtomicBool::new(false),
            frames_decoded: AtomicU64::new(0),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            status: Mutex::new(ReceiverStatus::Starting),
            addresses: Mutex::new(Vec::new()),
            ctx: OnceLock::new(),
        }
    }

    pub fn set_ctx(&self, ctx: egui::Context) {
        let _ = self.ctx.set(ctx);
    }

    /// Wakes the window so it draws again.
    pub fn repaint(&self) {
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, gain: f32) {
        self.volume_bits
            .store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn set_status(&self, status: ReceiverStatus) {
        *lock(&self.status) = status;
        self.repaint();
    }

    pub fn set_addresses(&self, addresses: &[String]) {
        *lock(&self.addresses) = addresses.to_vec();
        self.repaint();
    }

    pub fn addresses(&self) -> Vec<String> {
        lock(&self.addresses).clone()
    }

    pub fn status(&self) -> ReceiverStatus {
        lock(&self.status).clone()
    }
}

/// Locks a mutex, continuing with the data if another thread panicked while holding it.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
