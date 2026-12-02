# MirrorCaster

An AirPlay screen-mirroring receiver for Windows, written in Rust. It shows up in an
iPhone's Screen Mirroring list (like LonelyScreen) and displays what the phone sends in a
window, with audio.

## Build and run

```powershell
cargo build --release
cargo test --release
cargo run --release -- --help
```

- Always build `--release`: the debug build is too slow to mirror in real time.
- Windows only (Media Foundation, WASAPI).
- If the project sits in a deeply nested folder, linking fails with `LNK1104` because of the
  260-character path limit. Set `CARGO_TARGET_DIR` to a short path, or move the project.
- Release builds have no console window. Everything is logged to
  `%APPDATA%\MirrorCaster\mirrorcaster.log` (replaced on each start).

Settings live in `%APPDATA%\MirrorCaster\`: `identity.bin` (the receiver's secret seed; keep
it, or phones see a new device), `name.txt`, and the log.

## Command-line options

| Option | Purpose |
| --- | --- |
| `--name <name>` | Name shown on the phone (saved for next time) |
| `--size <WxH>` | Largest picture to ask for. Default `1920x1920` |
| `--fps <n>` | Highest frame rate to ask for. Default 60 |
| `--port <n>` | Control port. Default 7000, or a free one if taken |
| `--all-adapters` | Announce on every network adapter, not only the main one |
| `--verbose` | Debug-level protocol logging |
| `--netcheck` | Print which adapters hear multicast DNS, then exit |
| `--record <file>` | Also save every received video frame |
| `--play <file>` | Play a `--record` file into the window, as if a phone sent it |

## Layout

| File | What it does |
| --- | --- |
| `src/main.rs` | Options, settings folder, start-up and shutdown order |
| `src/receiver.rs` | `Renderer` implementation for the protocol library; runs the library on its own thread and tokio runtime |
| `src/discovery.rs` | Our own multicast DNS responder (announces `_airplay._tcp` and `_raop._tcp`) |
| `src/video.rs` | Decoder thread, NV12 to RGBA conversion, SPS colour parsing, frame recording and playback |
| `src/mf.rs` | H.264 decoding through Media Foundation |
| `src/audio.rs` | AAC-ELD / ALAC decoding, resampling, output through cpal |
| `src/app.rs` | The egui window: idle screen, video view, rename, fullscreen |
| `src/shared.rs` | State shared between the receiver threads and the window |
| `src/netcheck.rs`, `src/reachability.rs` | Network diagnostics (`--netcheck`, test page on port 7100) |
| `src/logger.rs` | File and stderr logging |
| `build.rs` | Embeds `assets/icon.ico` into `mirrorcaster.exe` |
| `assets/` | The logo and the icons made from it; `make-icons.sh` (run on a Mac) regenerates them from `logo.png` |
| `examples/replay.rs` | Replays a `--record` file through a decoder offline |
| `vendor/rust-airplay/` | The protocol library, patched (see below) |

The AirPlay protocol itself (pairing, FairPlay, RTSP, decryption) comes from the
`rust-airplay` crate. This program supplies everything around it: discovery, decoding,
display and sound.

## Decisions that were made the hard way

Each of these was found by testing with a real iPhone. Do not undo one without a recording
that proves the replacement works.

- **Video is decoded with Media Foundation, not OpenH264.** OpenH264 decodes an iPhone's
  stream with no error reported and visibly smeared pictures. Its "flush after decode" mode
  also breaks it about 1,000 frames after each key frame. `openh264` remains only as a
  dev-dependency, pinned to `=0.8.1`, so `examples/replay.rs` can compare decoders.
- **`rust-airplay` is vendored with one change.** Upstream keeps 8 video frames queued and
  clears the queue when more arrive in a burst, which corrupts the picture until the next key
  frame. `vendor/rust-airplay/src/receiver/state.rs` raises `QUEUED_FRAMES`,
  `STARTUP_QUEUED_FRAMES` and `STARTUP_WINDOW_NANOS`. Our decoder thread decodes a backlog
  and shows only the newest picture, so a deep queue is safe. Re-apply this when updating
  the crate. It is wired in through `[patch.crates-io]` in `Cargo.toml`.
- **Discovery is our own responder, not the library's** (`config.advertise = false`). It
  sends through one socket per adapter, announces only on the adapter that leads to the
  network (virtual adapters from VirtualBox, Hyper-V and WSL otherwise hand the phone an
  unreachable address), and repeats the announcement every 2 seconds because on some
  networks the phone's question never reaches the PC.
- **The advertised display is square (1920x1920).** The phone fits its picture inside the
  advertised size, so a 1920x1080 display makes an upright phone send only 498x1080.
- **PIN pairing is off** (`PinMode::Disabled`): any device on the network can mirror.

## Troubleshooting a session

1. Read `%APPDATA%\MirrorCaster\mirrorcaster.log`. A phone that connects logs `-> GET /info`
   and `SETUP` lines; nothing at all means its traffic never reached the app.
2. **Phone lists the PC but cannot connect:** a firewall is dropping inbound connections.
   On the original development machine this was Portmaster, which blocks incoming
   connections per app by default; Windows Firewall's allow rules were fine. Check by
   opening `http://<pc address>:7100` on the phone. Firewall settings are the user's to
   change, and firewalls that key on the executable path need the rule again after the
   exe moves.
3. **Picture problems:** reproduce offline instead of guessing. Run with
   `--record session.frames`, then:

   ```powershell
   cargo run --release --example replay -- session.frames 1 mf
   cargo run --release -- --play session.frames
   ```

   `replay` takes `<file> [first frame] [mode] [frame to save]`; modes are `mf`,
   `noflush` (OpenH264) and the default (OpenH264 with flushing). A saved frame is written
   as raw YUV planes.

## Testing

- Unit tests cover the SPS colour parser, colour conversion, the discovery packet builder
  and the resampler. Run `cargo test --release`.
- There is no automated end-to-end test: a full session needs a real iPhone on the same
  network. `--play` with a recording is the closest substitute for the picture path.
- Audio has not been verified by ear yet.

## Conventions

- Comments explain why, not what; several record a failure that a line of code prevents.
- Errors a user could hit are logged with enough context to diagnose from the log alone.
- `unsafe` is confined to `src/mf.rs` (Media Foundation COM calls).
- The program links GPL-3.0 code (`rust-airplay`), so it is GPL-3.0 if distributed.
