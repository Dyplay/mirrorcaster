//! Announcing the receiver, so a phone lists it under Screen Mirroring.
//!
//! A copy of the Windows program's `src/discovery.rs` with one difference: how the
//! socket is opened (see `open_socket`). Changes to the announcements themselves belong
//! in both files.
//!
//! Devices find an AirPlay receiver with multicast DNS: they ask the network which
//! receivers exist, and receivers answer. This module is a small responder of its own
//! rather than the protocol library's, for two reasons seen on real machines:
//!
//! - it sends on each network adapter through that adapter's own socket, which is the
//!   one way of sending that reliably leaves through the right adapter on a computer
//!   that also has virtual adapters (VirtualBox, Hyper-V, WSL, VPN);
//! - it repeats the announcement every couple of seconds. On some networks a phone's
//!   question never reaches the computer, so waiting to be asked means never being
//!   listed; an announcement the phone overhears lists the receiver just the same.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rust_airplay::discovery::Advertisement;
use socket2::{Domain, Protocol, Socket, Type};

use crate::shared::Shared;

pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const PORT: u16 = 5353;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 1;
/// Class IN with the bit that says "this replaces what you remembered".
const CLASS_IN_UNIQUE: u16 = 0x8001;

/// How long a listener may remember the records that name the receiver.
const LONG_TTL: u32 = 4500;
/// How long it may remember where the receiver is.
///
/// The usual value is 120 seconds, on the understanding that a listener asks again
/// before it runs out. On networks where a phone's questions never reach this computer
/// that is fatal: the phone hears no answer, decides the receiver has gone, and ends a
/// mirroring session two or three minutes in. A long lifetime costs nothing, because a
/// changed address is announced at once and replaces what listeners remembered.
const SHORT_TTL: u32 = 4500;

/// What is announced: two services on one host.
#[derive(Clone, Debug)]
pub struct Records {
    airplay_instance: String,
    raop_instance: String,
    host: String,
    port: u16,
    airplay_txt: Vec<u8>,
    raop_txt: Vec<u8>,
}

impl Records {
    pub fn new(advertisement: &Advertisement, device_id: &str) -> Self {
        let (airplay_txt, raop_txt) = advertisement.txt_records();
        Self {
            airplay_instance: advertisement.airplay_name.clone(),
            raop_instance: advertisement.raop_name.clone(),
            host: format!("mirrorcaster-{}", device_id.replace(':', "").to_lowercase()),
            port: advertisement.port,
            airplay_txt,
            raop_txt,
        }
    }

    /// The announcements for one adapter: one packet per service.
    ///
    /// With `alive` false the same records are sent with no lifetime, which tells
    /// listeners to forget the receiver.
    fn packets(&self, address: Ipv4Addr, alive: bool) -> [Vec<u8>; 2] {
        [
            self.packet("_airplay", &self.airplay_instance, &self.airplay_txt, address, alive),
            self.packet("_raop", &self.raop_instance, &self.raop_txt, address, alive),
        ]
    }

    fn packet(
        &self,
        service: &str,
        instance: &str,
        txt: &[u8],
        address: Ipv4Addr,
        alive: bool,
    ) -> Vec<u8> {
        let ttl = |seconds: u32| if alive { seconds } else { 0 };
        let service_name = [service, "_tcp", "local"];
        let instance_name = [instance, service, "_tcp", "local"];
        let host_name = [self.host.as_str(), "local"];

        // A response that speaks with authority, carrying five answers.
        let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, 5, 0, 0, 0, 0];

        // "There is a service of this kind here."
        let mut target = Vec::new();
        write_name(&mut target, &service_name);
        write_record(
            &mut packet,
            &["_services", "_dns-sd", "_udp", "local"],
            TYPE_PTR,
            CLASS_IN,
            ttl(LONG_TTL),
            &target,
        );

        // "This is its name."
        let mut target = Vec::new();
        write_name(&mut target, &instance_name);
        write_record(&mut packet, &service_name, TYPE_PTR, CLASS_IN, ttl(LONG_TTL), &target);

        // "It listens on this port of this host."
        let mut target = vec![0, 0, 0, 0];
        target.extend_from_slice(&self.port.to_be_bytes());
        write_name(&mut target, &host_name);
        write_record(
            &mut packet,
            &instance_name,
            TYPE_SRV,
            CLASS_IN_UNIQUE,
            ttl(SHORT_TTL),
            &target,
        );

        // "This is what it can do."
        write_record(&mut packet, &instance_name, TYPE_TXT, CLASS_IN_UNIQUE, ttl(LONG_TTL), txt);

        // "The host is at this address."
        write_record(
            &mut packet,
            &host_name,
            TYPE_A,
            CLASS_IN_UNIQUE,
            ttl(SHORT_TTL),
            &address.octets(),
        );
        packet
    }
}

fn write_name(out: &mut Vec<u8>, labels: &[&str]) {
    for label in labels {
        // A label holds at most 63 bytes; cut a longer one at a character boundary.
        let mut end = label.len().min(63);
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        out.push(end as u8);
        out.extend_from_slice(&label.as_bytes()[..end]);
    }
    out.push(0);
}

fn write_record(out: &mut Vec<u8>, name: &[&str], kind: u16, class: u16, ttl: u32, data: &[u8]) {
    write_name(out, name);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

/// Every IPv4 adapter that is up, except loopback and self-assigned addresses.
pub fn adapters() -> Vec<(String, Ipv4Addr)> {
    let mut list: Vec<(String, Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| interface.is_oper_up() && !interface.is_loopback())
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(address) if !address.is_link_local() => Some((interface.name, address)),
            _ => None,
        })
        .collect();
    list.sort();
    list.dedup();
    list
}

/// The address this computer reaches the rest of the world from, if it has one.
///
/// Nothing is sent: connecting a datagram socket only asks the system which adapter it
/// would use, and that adapter is the one on the home network.
fn primary_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(203, 0, 113, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) if !address.is_unspecified() && !address.is_loopback() => Some(address),
        _ => None,
    }
}

/// The adapters the receiver is announced on.
///
/// By default that is only the adapter the computer's own traffic leaves through. A
/// computer with virtual adapters (VirtualBox, Hyper-V, WSL) would otherwise announce
/// one name with several addresses, and a phone that picks a virtual one connects to
/// nowhere. With `all` set, or when no adapter leads anywhere, every adapter is used.
pub fn announce_adapters(all: bool) -> Vec<(String, Ipv4Addr)> {
    let every = adapters();
    if all {
        return every;
    }
    match primary_address() {
        Some(primary) if every.iter().any(|(_, address)| *address == primary) => every
            .into_iter()
            .filter(|(_, address)| *address == primary)
            .collect(),
        _ => every,
    }
}

/// A socket that sends and receives multicast DNS on the adapter with `address`.
pub fn open_socket(address: Ipv4Addr) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Other programs listen on this port too (browsers, the system's own responder).
    // macOS only lets a second program bind it when both of these are set; with the
    // address option alone the bind fails with "address already in use".
    socket.set_reuse_address(true)?;
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())?;
    socket.join_multicast_v4(&GROUP, &address)?;
    socket.set_multicast_if_v4(&address)?;
    socket.set_multicast_ttl_v4(255)?;
    socket.set_multicast_loop_v4(true)?;
    Ok(socket.into())
}

/// One adapter the receiver is announced on.
struct Outlet {
    name: String,
    address: Ipv4Addr,
    socket: UdpSocket,
    last_sent: Instant,
    /// Someone on this adapter asked, so answer without waiting for the next round.
    asked: bool,
    failed: bool,
}

fn open_outlets(wanted: &[(String, Ipv4Addr)]) -> Vec<Outlet> {
    wanted
        .iter()
        .filter_map(|(name, address)| {
            let opened = open_socket(*address).and_then(|socket| {
                socket.set_nonblocking(true)?;
                Ok(socket)
            });
            match opened {
                Ok(socket) => {
                    log::info!("announcing on {name} ({address})");
                    Some(Outlet {
                        name: name.clone(),
                        address: *address,
                        socket,
                        last_sent: Instant::now() - Duration::from_secs(60),
                        asked: false,
                        failed: false,
                    })
                }
                Err(error) => {
                    log::warn!("cannot announce on {name} ({address}): {error}");
                    None
                }
            }
        })
        .collect()
}

/// The adapters in use, for the window: "192.168.0.65 (Wi-Fi)".
fn outlets_summary(outlets: &[Outlet]) -> Vec<String> {
    outlets
        .iter()
        .map(|outlet| format!("{} ({})", outlet.address, outlet.name))
        .collect()
}

/// The running announcer. Dropping it tells the network the receiver is gone.
pub struct Discovery {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Discovery {
    pub fn start(records: Records, all_adapters: bool, shared: Arc<Shared>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("discovery".into())
            .spawn({
                let stop = Arc::clone(&stop);
                move || run(&records, all_adapters, &shared, &stop)
            })
            .inspect_err(|error| log::error!("cannot start the discovery thread: {error}"))
            .ok();
        Self { stop, thread }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How often the adapters are looked at again (Wi-Fi reconnects, addresses change).
const RESCAN: Duration = Duration::from_secs(5);
/// The least time between two announcements on one adapter.
const MIN_GAP: Duration = Duration::from_millis(300);

fn run(records: &Records, all_adapters: bool, shared: &Shared, stop: &AtomicBool) {
    let mut wanted = announce_adapters(all_adapters);
    let mut outlets = open_outlets(&wanted);
    shared.set_addresses(&outlets_summary(&outlets));
    let mut scanned = Instant::now();
    let mut next_round = Instant::now();
    let mut rounds = 0u32;
    let mut askers: HashSet<IpAddr> = HashSet::new();
    let mut buffer = [0u8; 9000];

    while !stop.load(Ordering::Relaxed) {
        let broken = outlets.iter().any(|outlet| outlet.failed);
        if broken || scanned.elapsed() > RESCAN {
            scanned = Instant::now();
            let current = announce_adapters(all_adapters);
            if broken || current != wanted {
                log::info!("network adapters changed; announcing again");
                wanted = current;
                outlets = open_outlets(&wanted);
                shared.set_addresses(&outlets_summary(&outlets));
                next_round = Instant::now();
                rounds = 0;
            }
        }

        // Listen for questions about AirPlay receivers.
        for outlet in &mut outlets {
            loop {
                match outlet.socket.recv_from(&mut buffer) {
                    Ok((length, source)) => {
                        let data = &buffer[..length];
                        if !is_question_for_us(data, &records.host) {
                            continue;
                        }
                        outlet.asked = true;
                        if source.ip() != IpAddr::V4(outlet.address) && askers.insert(source.ip()) {
                            log::info!(
                                "a device at {} is looking for AirPlay receivers (via {})",
                                source.ip(),
                                outlet.name
                            );
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    // Windows reports an unreachable peer of an earlier send here.
                    Err(error) if error.kind() == io::ErrorKind::ConnectionReset => continue,
                    Err(error) => {
                        log::warn!("discovery on {} stopped: {error}", outlet.name);
                        outlet.failed = true;
                        break;
                    }
                }
            }
        }

        let now = Instant::now();
        let round = now >= next_round;
        for outlet in &mut outlets {
            let answer = outlet.asked && outlet.last_sent.elapsed() >= MIN_GAP;
            if !(round || answer) || outlet.failed {
                continue;
            }
            outlet.asked = false;
            outlet.last_sent = now;
            send(outlet, records, true);
        }
        if round {
            rounds += 1;
            // Quickly at first, then steadily, and no slower while a phone is
            // connected: a phone that stops hearing the receiver ends its session, and
            // it misses many of these while it is busy sending video.
            let pause = if rounds <= 3 {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(2)
            };
            next_round = now + pause;
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    // Say goodbye, so the phone's list drops this computer at once.
    for outlet in &mut outlets {
        send(outlet, records, false);
    }
}

fn send(outlet: &mut Outlet, records: &Records, alive: bool) {
    let target = SocketAddrV4::new(GROUP, PORT);
    for packet in records.packets(outlet.address, alive) {
        if let Err(error) = outlet.socket.send_to(&packet, target) {
            if !outlet.failed {
                log::warn!("cannot announce on {}: {error}", outlet.name);
            }
            outlet.failed = true;
            return;
        }
    }
}

/// True for a question that mentions the services announced here, or the host they
/// are on (a listener asks for the host's address by name when its record is ageing).
fn is_question_for_us(data: &[u8], host: &str) -> bool {
    let is_question = data.len() > 12 && data[2] & 0x80 == 0;
    is_question
        && [&b"_airplay"[..], b"_raop", b"_services", host.as_bytes()]
            .iter()
            .any(|needle| data.windows(needle.len()).any(|window| window == *needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records() -> Records {
        Records {
            airplay_instance: "Büro PC".to_owned(),
            raop_instance: "AABBCCDDEEFF@Büro PC".to_owned(),
            host: "mirrorcaster-aabbccddeeff".to_owned(),
            port: 7000,
            airplay_txt: vec![3, b'a', b'=', b'b'],
            raop_txt: vec![3, b'c', b'=', b'd'],
        }
    }

    /// Reads a name without compression, returning its labels and the next offset.
    fn read_name(data: &[u8], mut offset: usize) -> (Vec<String>, usize) {
        let mut labels = Vec::new();
        loop {
            let length = data[offset] as usize;
            offset += 1;
            if length == 0 {
                return (labels, offset);
            }
            labels.push(String::from_utf8(data[offset..offset + length].to_vec()).unwrap());
            offset += length;
        }
    }

    #[test]
    fn announcement_parses_back_into_its_five_records() {
        let [packet, _] = records().packets(Ipv4Addr::new(192, 168, 0, 65), true);
        assert_eq!(&packet[..12], &[0, 0, 0x84, 0, 0, 0, 0, 5, 0, 0, 0, 0]);

        let mut offset = 12;
        let mut seen = Vec::new();
        while offset < packet.len() {
            let (name, next) = read_name(&packet, offset);
            let kind = u16::from_be_bytes([packet[next], packet[next + 1]]);
            let ttl = u32::from_be_bytes(packet[next + 4..next + 8].try_into().unwrap());
            let length = u16::from_be_bytes([packet[next + 8], packet[next + 9]]) as usize;
            let data = packet[next + 10..next + 10 + length].to_vec();
            seen.push((name.join("."), kind, ttl, data));
            offset = next + 10 + length;
        }
        assert_eq!(offset, packet.len());
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[0].0, "_services._dns-sd._udp.local");
        assert_eq!(seen[1].0, "_airplay._tcp.local");
        assert_eq!(seen[2].0, "Büro PC._airplay._tcp.local");
        assert_eq!(seen[2].1, TYPE_SRV);
        assert_eq!(&seen[2].3[4..6], &7000u16.to_be_bytes());
        assert_eq!(seen[3].3, vec![3, b'a', b'=', b'b']);
        assert_eq!(seen[4].0, "mirrorcaster-aabbccddeeff.local");
        assert_eq!(seen[4].3, vec![192, 168, 0, 65]);
        assert!(seen.iter().all(|record| record.2 > 0));
    }

    #[test]
    fn goodbye_has_no_lifetime() {
        let [_, packet] = records().packets(Ipv4Addr::new(10, 0, 0, 2), false);
        let (_, next) = read_name(&packet, 12);
        assert_eq!(&packet[next + 4..next + 8], &[0, 0, 0, 0]);
    }

    #[test]
    fn long_labels_are_cut_at_a_character() {
        let mut out = Vec::new();
        let label = "ü".repeat(40); // 80 bytes
        write_name(&mut out, &[&label]);
        assert_eq!(out[0], 62);
        assert!(std::str::from_utf8(&out[1..63]).is_ok());
    }

    #[test]
    fn questions_are_told_from_answers() {
        let mut question = vec![0u8; 12];
        question.extend_from_slice(b"\x08_airplay\x04_tcp\x05local\x00\x00\x0c\x00\x01");
        assert!(is_question_for_us(&question, "mirrorcaster-aabbccddeeff"));
        let mut answer = question.clone();
        answer[2] = 0x84;
        assert!(!is_question_for_us(&answer, "mirrorcaster-aabbccddeeff"));
        let mut other = vec![0u8; 12];
        other.extend_from_slice(b"\x0b_googlecast\x04_tcp\x05local\x00\x00\x0c\x00\x01");
        assert!(!is_question_for_us(&other, "mirrorcaster-aabbccddeeff"));
    }
}
