//! A check of the network a phone would have to find this computer on (`--netcheck`).
//!
//! It asks every network adapter which services are out there, the way a phone asks for
//! AirPlay receivers, and lists who is heard answering. An adapter where other devices
//! exist but none is heard is one where this computer does not receive their multicast
//! traffic; the receiver's repeated announcements are what still gets it listed there.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

use crate::discovery::{GROUP, PORT, adapters, open_socket};

/// What was heard on one adapter.
#[derive(Debug, Default)]
struct Heard {
    /// Packets from this computer's own programs.
    from_this_computer: u32,
    /// Packets per other device.
    from_others: BTreeMap<Ipv4Addr, u32>,
}

fn question() -> Vec<u8> {
    // One question: PTR _services._dns-sd._udp.local, class IN.
    let mut packet = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in ["_services", "_dns-sd", "_udp", "local"] {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.extend_from_slice(&[0, 0, 12, 0, 1]);
    packet
}

fn check(address: Ipv4Addr, listen: Duration) -> io::Result<Heard> {
    let socket = open_socket(address)?;
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;

    let packet = question();
    let target = SocketAddrV4::new(GROUP, PORT);
    socket.send_to(&packet, target)?;

    let mut heard = Heard::default();
    let mut buffer = [0u8; 9000];
    let started = Instant::now();
    let mut asked_again = false;
    while started.elapsed() < listen {
        if !asked_again && started.elapsed() > listen / 3 {
            asked_again = true;
            let _ = socket.send_to(&packet, target);
        }
        let source = match socket.recv_from(&mut buffer) {
            Ok((_, source)) => source,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::ConnectionReset
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        match source.ip() {
            IpAddr::V4(source) if source == address => heard.from_this_computer += 1,
            IpAddr::V4(source) => *heard.from_others.entry(source).or_default() += 1,
            IpAddr::V6(_) => {}
        }
    }
    Ok(heard)
}

/// Runs the check and writes what it found.
pub fn print_report() {
    let mut lines = vec!["network check: who is heard on each adapter".to_owned()];
    for (name, address) in adapters() {
        lines.push(format!("  {name} ({address})"));
        match check(address, Duration::from_secs(4)) {
            Err(error) => lines.push(format!("    could not check: {error}")),
            Ok(heard) => {
                lines.push(format!(
                    "    packets from this computer's own programs: {}",
                    heard.from_this_computer
                ));
                if heard.from_others.is_empty() {
                    lines.push("    other devices heard: none".to_owned());
                }
                for (source, count) in &heard.from_others {
                    lines.push(format!("    other device heard: {source} ({count} packets)"));
                }
            }
        }
    }
    for line in lines {
        println!("{line}");
        log::info!("{line}");
    }
}
