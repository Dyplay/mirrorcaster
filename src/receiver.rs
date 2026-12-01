//! The AirPlay receiver: the renderer the protocol library plays through, and the
//! thread the library runs on.

use std::fmt;
use std::sync::Arc;
use std::thread::JoinHandle;

use rust_airplay::discovery::{Advertisement, Protection};
use rust_airplay::server::{DeviceIdentity, PairingState, PinMode};
use rust_airplay::{
    AudioConfig, AudioStream, Config, RenderError, Renderer, VideoCodec, VideoConfig, VideoStream,
    Volume,
};
use tokio::sync::watch;

use crate::audio::{AudioOutput, MirrorAudio};
use crate::discovery::{Discovery, Records};
use crate::shared::{ReceiverStatus, Shared};
use crate::video::MirrorVideo;

/// The port AirPlay receivers traditionally listen on.
const PREFERRED_PORT: u16 = 7000;

/// The hardware-style address the receiver is known by, derived from its secret the
/// same way the protocol library derives it, so the identity stays what it was.
fn device_id(seed: &[u8; 32]) -> String {
    use sha2::{Digest, Sha512};
    let digest = Sha512::new()
        .chain_update(b"rust-airplay-device-id")
        .chain_update(seed)
        .finalize();
    let mut octets = [0u8; 6];
    octets.copy_from_slice(&digest[..6]);
    // Marked as locally administered, as an address that no factory assigned.
    octets[0] = (octets[0] & 0xfc) | 0x02;
    octets.map(|octet| format!("{octet:02x}")).join(":")
}

/// Plays what a client sends: video into the window, audio to the default device.
pub struct MirrorRenderer {
    shared: Arc<Shared>,
    audio: AudioOutput,
}

impl MirrorRenderer {
    pub fn new(shared: Arc<Shared>, audio: AudioOutput) -> Self {
        Self { shared, audio }
    }
}

impl fmt::Debug for MirrorRenderer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("MirrorRenderer").finish_non_exhaustive()
    }
}

impl Renderer for MirrorRenderer {
    fn open_audio(&self, config: AudioConfig) -> Result<Box<dyn AudioStream>, RenderError> {
        log::info!(
            "audio stream opened: {}, {} Hz, {} channels, {} samples a frame",
            config.codec.name(),
            config.sample_rate,
            config.channels,
            config.samples_per_frame
        );
        let stream = MirrorAudio::open(config, self.audio.clone(), Arc::clone(&self.shared))
            .inspect_err(|error| log::error!("cannot play audio: {error}"))?;
        Ok(Box::new(stream))
    }

    fn open_video(&self, config: VideoConfig) -> Result<Box<dyn VideoStream>, RenderError> {
        log::info!(
            "video stream opened: {} {:?}x{:?}",
            config.codec.name(),
            config.width,
            config.height
        );
        if config.codec != VideoCodec::H264 {
            let error = RenderError::Unavailable(format!(
                "{} video is not supported, only H.264",
                config.codec.name()
            ));
            log::error!("cannot play video: {error}");
            return Err(error);
        }
        let stream = MirrorVideo::open(Arc::clone(&self.shared))
            .inspect_err(|error| log::error!("cannot play video: {error}"))?;
        Ok(Box::new(stream))
    }

    fn set_volume(&self, volume: Volume) -> Result<(), RenderError> {
        self.shared.set_volume(volume.level() as f32);
        Ok(())
    }
}

/// What a receiver needs to know to start.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The name shown in the device's Screen Mirroring list.
    pub name: String,
    /// The secret the receiver's identity derives from.
    pub seed: [u8; 32],
    /// The picture size and rate the device is told it may send.
    pub width: u64,
    pub height: u64,
    pub fps: u64,
    /// Control port; `None` prefers 7000 and falls back to any free port.
    pub port: Option<u16>,
    /// Announce on every network adapter, not only the one that leads to the network.
    pub all_adapters: bool,
}

/// A running receiver. Dropping it withdraws the advertisement and stops serving.
pub struct Receiver {
    stop: watch::Sender<bool>,
    thread: Option<JoinHandle<()>>,
}

impl Receiver {
    pub fn start(settings: Settings, renderer: Arc<dyn Renderer>, shared: Arc<Shared>) -> Self {
        let (stop, stopped) = watch::channel(false);
        shared.set_status(ReceiverStatus::Starting);
        let thread = std::thread::Builder::new()
            .name("airplay".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || run(settings, renderer, &shared, stopped)
            })
            .inspect_err(|error| {
                shared.set_status(ReceiverStatus::Failed(format!("cannot start a thread: {error}")));
            })
            .ok();
        Self { stop, thread }
    }

    pub fn stop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(
    settings: Settings,
    renderer: Arc<dyn Renderer>,
    shared: &Arc<Shared>,
    mut stopped: watch::Receiver<bool>,
) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("airplay-worker")
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            shared.set_status(ReceiverStatus::Failed(format!("cannot start the runtime: {error}")));
            return;
        }
    };

    // The announcement names the port, so it has to be known before serving starts.
    let port = settings.port.unwrap_or_else(|| {
        // Prefer the traditional port, but another program may hold it.
        match std::net::TcpListener::bind(("0.0.0.0", PREFERRED_PORT)) {
            Ok(_) => PREFERRED_PORT,
            Err(error) => {
                log::warn!("port {PREFERRED_PORT} is taken ({error}); using a free one");
                std::net::TcpListener::bind(("0.0.0.0", 0))
                    .and_then(|listener| listener.local_addr())
                    .map(|address| address.port())
                    .unwrap_or(PREFERRED_PORT)
            }
        }
    });

    // The records a phone finds the receiver by. They are built the way the library
    // builds its own, so what is announced matches what the receiver then says.
    let device_id = device_id(&settings.seed);
    let public_key = PairingState::new(settings.seed, PinMode::Disabled).identity_public();
    let identity = DeviceIdentity::new(&device_id, &settings.name, public_key.to_vec());
    let advertisement = Advertisement::new(&identity, port, Protection::None);
    let records = Records::new(&advertisement, &device_id);

    let mut config = Config::new(settings.name.clone(), settings.seed, renderer);
    config.port = port;
    config.device_id = Some(device_id);
    // This program announces the receiver itself; see the discovery module for why.
    config.advertise = false;
    // No PIN: any device on the network can mirror, as with LonelyScreen.
    config.pin = PinMode::Disabled;
    // A device that reconnects takes over its own earlier connection.
    config.nohold = true;
    config.display.width = settings.width;
    config.display.height = settings.height;
    config.display.refresh_rate = settings.fps as f64;
    config.display.max_fps = settings.fps;

    log::info!(
        "starting receiver \"{}\" ({}x{} at {} fps)",
        settings.name,
        settings.width,
        settings.height,
        settings.fps
    );

    let mut discovery = Discovery::start(records, settings.all_adapters, Arc::clone(shared));
    let result = runtime.block_on(async {
        // The library does not say when it is ready, only when it failed to start, so
        // the window is told "listening" once startup has had time to fail.
        let ready = tokio::spawn({
            let shared = Arc::clone(shared);
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                if shared.status() == ReceiverStatus::Starting {
                    shared.set_status(ReceiverStatus::Listening);
                }
            }
        });
        let result = rust_airplay::serve(config, async move {
            // Completes when told to stop, or when the sender is gone.
            let _ = stopped.wait_for(|stop| *stop).await;
        })
        .await;
        ready.abort();
        result
    });
    discovery.stop();

    match result {
        Ok(()) => log::info!("receiver stopped"),
        Err(error) => {
            log::error!("receiver failed: {error}");
            shared.set_status(ReceiverStatus::Failed(error.to_string()));
        }
    }
}
