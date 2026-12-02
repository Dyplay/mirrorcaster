//! A one-line web page that proves a phone can reach this computer.
//!
//! Mirroring needs the phone to open connections to the computer. When that is blocked
//! (a firewall, a router that separates its Wi-Fi clients), the phone lists the receiver
//! and then fails to connect. Opening `http://<this computer>:7100` in the phone's
//! browser tells the two cases apart: the page loads, or it does not.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

/// The port the test page is served on.
pub const PORT: u16 = 7100;

const PAGE: &str = "<!doctype html><meta name=viewport content=\"width=device-width\">\
<title>MirrorCaster</title><body style=\"font:20px system-ui;margin:3em 1.5em\">\
<b>MirrorCaster is reachable.</b><p>This device can connect to the computer, \
so screen mirroring is not blocked by the network.</p>";

/// Serves the test page for the life of the program.
pub fn start() {
    let listener = match TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)) {
        Ok(listener) => listener,
        Err(error) => {
            log::warn!("the connection test page is unavailable on port {PORT}: {error}");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("reachability".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let peer = stream
                    .peer_addr()
                    .map(|address| address.ip().to_string())
                    .unwrap_or_else(|_| "an unknown address".to_owned());
                log::info!("connection test: {peer} reached this computer");
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                    PAGE.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
    if let Err(error) = spawned {
        log::warn!("cannot start the connection test page: {error}");
    }
}
