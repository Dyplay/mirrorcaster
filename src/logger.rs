//! Logging to a file and, when there is one, the console.
//!
//! The released program has no console window, so the file is how a session that went
//! wrong can be looked at afterwards.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use log::{Level, LevelFilter, Log, Metadata, Record};

struct Logger {
    file: Mutex<Option<File>>,
    /// The level for this program and the protocol library.
    level: LevelFilter,
    start: Instant,
}

impl Logger {
    fn wanted(&self, metadata: &Metadata<'_>) -> bool {
        let target = metadata.target();
        if target.starts_with("mirrorcaster") || target.starts_with("rust_airplay") {
            metadata.level() <= self.level
        } else if target.starts_with("mdns_sd") && self.level >= LevelFilter::Debug {
            // Discovery problems are the usual reason a phone does not list the receiver.
            metadata.level() <= Level::Debug
        } else {
            // Other libraries are only heard when something is wrong.
            metadata.level() <= Level::Warn
        }
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.wanted(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        if !self.wanted(record.metadata()) {
            return;
        }
        let line = format!(
            "[{:9.3}] {:5} {}: {}\n",
            self.start.elapsed().as_secs_f64(),
            record.level(),
            record.target(),
            record.args()
        );
        let _ = std::io::stderr().write_all(line.as_bytes());
        if let Ok(mut file) = self.file.lock() {
            if let Some(file) = file.as_mut() {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut file) = self.file.lock() {
            if let Some(file) = file.as_mut() {
                let _ = file.flush();
            }
        }
    }
}

/// Starts logging to `path` (replacing the previous run's file) and to the console.
pub fn init(path: &Path, verbose: bool) {
    let level = if verbose {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    let logger = Logger {
        file: Mutex::new(File::create(path).ok()),
        level,
        start: Instant::now(),
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(level);
    }
    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
    }));
}
