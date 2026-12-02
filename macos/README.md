# MirrorCaster for macOS

The macOS version of MirrorCaster: an AirPlay screen-mirroring receiver written in Rust. The
Mac appears in the Screen Mirroring list of an iPhone or iPad and shows what it sends in a
window, with audio.

This folder is a project of its own. The Windows program in the folder above is not changed
by it; the files that work on both systems (`../src/app.rs`, `audio.rs`, `video.rs` and so
on) are compiled from there as they are.

## Build and run

Needs Rust (<https://rustup.rs>) and the Xcode command line tools (`xcode-select --install`).

```sh
cd macos
cargo run --release            # run from the terminal
./bundle.sh                    # or build MirrorCaster.app
open MirrorCaster.app
```

Always build `--release`; a debug build is too slow to mirror in real time.

The first time, macOS asks whether MirrorCaster may find devices on the local network. Allow
it, or the phone never sees the Mac (System Settings > Privacy & Security > Local Network).
Then, on the iPhone, open Control Center, tap Screen Mirroring and choose
"MirrorCaster (<name of the Mac>)".

The command-line options are the same as on Windows (`cargo run --release -- --help`).

## What differs from Windows

| | Windows | macOS |
| --- | --- | --- |
| H.264 decoder | Media Foundation (`../src/mf.rs`) | VideoToolbox (`src/vt.rs`) |
| Audio output | WASAPI through cpal | Core Audio through cpal |
| Settings and log | `%APPDATA%\MirrorCaster` | `~/Library/Application Support/MirrorCaster` |
| Default name | the PC's name | `MirrorCaster (<the Mac's name>)` |
| Discovery socket | `SO_REUSEADDR` | `SO_REUSEADDR` and `SO_REUSEPORT` |

- **The default name is not the Mac's own name.** A Mac with AirPlay Receiver switched on
  already announces itself under that name, and a second receiver with the same name makes
  macOS rename its own to "<name> (2)".
- **Port 7000 is usually taken** by macOS's AirPlay Receiver; MirrorCaster then picks a free
  port by itself, which the log notes.

## Files

| File | What it does |
| --- | --- |
| `src/main.rs` | Options and start-up; a copy of `../src/main.rs` with the macOS folder and name |
| `src/vt.rs` | H.264 decoding through VideoToolbox, with the interface of `../src/mf.rs` |
| `src/discovery.rs` | A copy of `../src/discovery.rs` that opens its socket the macOS way |
| `bundle.sh` | Builds `MirrorCaster.app` with the Info.plist the network permission needs |
| `../assets/` | The logo and icons, shared with Windows; `make-icons.sh` regenerates them from `logo.png` |

`src/main.rs` and `src/discovery.rs` are copies: a change to the options or to the
announcements belongs in both this folder and the one above.

## Testing

```sh
cargo test --release
```

Besides the shared tests, `vt.rs` has one that encodes a few pictures with OpenH264 and
checks that VideoToolbox decodes them to the same values. A full session still needs a real
iPhone on the same network; `--record` and `--play` work as on Windows.
