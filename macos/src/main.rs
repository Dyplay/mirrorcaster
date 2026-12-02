//! MirrorCaster: an AirPlay receiver for macOS.
//!
//! It shows up in an iPhone's Screen Mirroring list and displays what the phone sends.
//!
//! This is the macOS program. The Windows one lives in the folder above and is not
//! touched by this one: the modules that work on both systems are compiled from there
//! as they are, and only what macOS does differently is kept here.

// Shared with the Windows program, unchanged.
#[path = "../../src/app.rs"]
mod app;
#[path = "../../src/audio.rs"]
mod audio;
#[path = "../../src/logger.rs"]
mod logger;
#[path = "../../src/netcheck.rs"]
mod netcheck;
#[path = "../../src/reachability.rs"]
mod reachability;
#[path = "../../src/receiver.rs"]
mod receiver;
#[path = "../../src/shared.rs"]
mod shared;
#[path = "../../src/video.rs"]
mod video;

// Written for macOS.
mod discovery;
mod vt;

/// The shared `video.rs` asks for the decoder under its Windows name. This hands it the
/// macOS one, which has the same interface.
mod mf {
    pub use crate::vt::{Nv12, VtDecoder as MfDecoder};
}

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::app::{Controller, IDLE_SIZE, MirrorApp};
use crate::audio::AudioOutput;
use crate::receiver::{MirrorRenderer, Settings};
use crate::shared::{Shared, lock};

const USAGE: &str = "\
MirrorCaster - an AirPlay screen mirroring receiver

Usage: mirrorcaster [options]

  --name <name>      the name shown on the iPhone (remembered for next time)
  --size <WxH>       the largest picture to ask for (default 1920x1920, so a phone
                     held upright is as sharp as one held sideways)
  --record <file>    also save the received video frames, for troubleshooting
  --play <file>      show a recording made with --record, as if a phone sent it
  --fps <number>     the highest frame rate to ask for (default 60)
  --port <number>    the control port (default 7000, or any free port)
  --all-adapters     announce on every network adapter, not only the main one
  --verbose          write detailed protocol logs
  --netcheck         test which network adapters carry device discovery, then exit
  --help             show this text
";

struct Options {
    name: Option<String>,
    width: u64,
    height: u64,
    fps: u64,
    port: Option<u16>,
    verbose: bool,
    netcheck: bool,
    all_adapters: bool,
    record: Option<PathBuf>,
    play: Option<PathBuf>,
}

fn parse_options() -> Result<Options, String> {
    let mut options = Options {
        name: None,
        // A square: the phone fits its picture inside this, upright or sideways.
        // With a 1920x1080 "display" an upright phone would send only 498x1080.
        width: 1920,
        height: 1920,
        fps: 60,
        port: None,
        verbose: false,
        netcheck: false,
        all_adapters: false,
        record: None,
        play: None,
    };
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        let mut value = |what: &str| {
            arguments
                .next()
                .ok_or_else(|| format!("{argument} needs {what}"))
        };
        match argument.as_str() {
            "--name" => options.name = Some(value("a name")?),
            "--size" => {
                let size = value("a size like 1920x1080")?;
                let (width, height) = size
                    .split_once(['x', 'X'])
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .filter(|&(w, h): &(u64, u64)| (320..=7680).contains(&w) && (240..=4320).contains(&h))
                    .ok_or_else(|| format!("{size} is not a size like 1920x1080"))?;
                options.width = width;
                options.height = height;
            }
            "--fps" => {
                options.fps = value("a number")?
                    .parse()
                    .ok()
                    .filter(|fps| (1..=120).contains(fps))
                    .ok_or("the frame rate has to be between 1 and 120")?;
            }
            "--port" => {
                options.port = Some(
                    value("a number")?
                        .parse()
                        .map_err(|_| "the port has to be a number up to 65535")?,
                );
            }
            "--verbose" => options.verbose = true,
            "--netcheck" => options.netcheck = true,
            "--all-adapters" => options.all_adapters = true,
            "--record" => options.record = Some(PathBuf::from(value("a file name")?)),
            "--play" => options.play = Some(PathBuf::from(value("a file name")?)),
            "--help" | "-h" => return Err(String::new()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(options)
}

/// The folder settings and the log are kept in.
fn data_folder() -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support"))
        .unwrap_or_else(std::env::temp_dir);
    let folder = base.join("MirrorCaster");
    // The program used to be called MirrorCast. Taking its folder over keeps the
    // receiver's identity and name, so phones do not see a new device.
    let former = base.join("MirrorCast");
    if !folder.exists() && former.is_dir() {
        let _ = std::fs::rename(&former, &folder);
    }
    let _ = std::fs::create_dir_all(&folder);
    folder
}

/// The secret the receiver's identity derives from, created on the first run.
///
/// Keeping it means a phone sees the same receiver every time, not a new one.
fn load_seed(path: &Path) -> [u8; 32] {
    if let Ok(bytes) = std::fs::read(path) {
        if let Ok(seed) = <[u8; 32]>::try_from(bytes.as_slice()) {
            return seed;
        }
    }
    let mut seed = [0u8; 32];
    if let Err(error) = getrandom::fill(&mut seed) {
        log::warn!("no random numbers from the system ({error}); using the clock");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        for (index, byte) in seed.iter_mut().enumerate() {
            *byte = (nanos >> ((index % 16) * 8)) as u8 ^ (index as u8).wrapping_mul(151);
        }
    }
    if let Err(error) = std::fs::write(path, seed) {
        log::warn!("cannot save the identity: {error}");
    }
    seed
}

/// "MirrorCaster (<the Mac's name>)".
///
/// Not the Mac's name alone: a Mac with AirPlay Receiver switched on already announces
/// itself under that, and a second receiver of the same name makes macOS rename its own
/// to "<name> (2)".
fn default_name() -> String {
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .map_or_else(|| "MirrorCaster".to_owned(), |name| format!("MirrorCaster ({name})"))
}

fn main() {
    let folder = data_folder();
    let options = match parse_options() {
        Ok(options) => options,
        Err(problem) => {
            if problem.is_empty() {
                println!("{USAGE}");
            } else {
                eprintln!("{problem}\n\n{USAGE}");
                std::process::exit(2);
            }
            return;
        }
    };
    logger::init(&folder.join("mirrorcaster.log"), options.verbose);
    log::info!("MirrorCaster {} starting", env!("CARGO_PKG_VERSION"));
    if options.netcheck {
        netcheck::print_report();
        log::logger().flush();
        return;
    }

    let name_file = folder.join("name.txt");
    let name = match options.name {
        Some(name) => {
            let _ = std::fs::write(&name_file, &name);
            name
        }
        None => std::fs::read_to_string(&name_file)
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(default_name),
    };
    let settings = Settings {
        name: name.clone(),
        seed: load_seed(&folder.join("identity.bin")),
        width: options.width,
        height: options.height,
        fps: options.fps,
        port: options.port,
        all_adapters: options.all_adapters,
    };

    if let Some(path) = options.record {
        video::record_frames_to(path);
    }
    let shared = Arc::new(Shared::new());
    reachability::start();
    let audio = AudioOutput::start(Arc::clone(&shared));
    let renderer = Arc::new(MirrorRenderer::new(Arc::clone(&shared), audio));
    let controller = Arc::new(Mutex::new(Controller::start(
        settings,
        renderer,
        Arc::clone(&shared),
        name_file,
    )));

    if let Some(path) = options.play {
        video::play_recording(path, Arc::clone(&shared));
    }

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MirrorCaster")
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-macos.png"))
                    .expect("the bundled icon is a valid PNG"),
            )
            .with_inner_size(IDLE_SIZE)
            .with_min_inner_size([240.0, 200.0]),
        centered: true,
        ..Default::default()
    };
    let result = eframe::run_native(
        "MirrorCaster",
        native_options,
        Box::new({
            let shared = Arc::clone(&shared);
            let controller = Arc::clone(&controller);
            move |context| Ok(Box::new(MirrorApp::new(context, shared, controller)))
        }),
    );
    if let Err(error) = result {
        log::error!("the window could not be opened: {error}");
    }

    // Withdraw the advertisement, so the phone's list drops this computer at once.
    lock(&controller).stop();
    log::info!("MirrorCaster stopped");
    log::logger().flush();
}
