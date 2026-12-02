# MirrorCaster

An AirPlay screen-mirroring receiver for Windows, written in Rust.

MirrorCaster makes your PC appear in the Screen Mirroring list of an iPhone or iPad, the way
an Apple TV does, and shows the mirrored screen in a window with sound. It is a small,
self-contained alternative to tools like LonelyScreen.

## Download

- Windows: [MirrorCaster-windows.zip](https://github.com/Dyplay/mirrorcaster/releases/latest/download/MirrorCaster-windows.zip)
- macOS (Intel and Apple Silicon): [MirrorCaster-macos.zip](https://github.com/Dyplay/mirrorcaster/releases/latest/download/MirrorCaster-macos.zip)

These links always fetch the newest release; every version is on the
[releases page](https://github.com/Dyplay/mirrorcaster/releases). The programs are not
signed with a paid certificate, so the first start needs one extra step: on Windows,
"More info" and then "Run anyway" in the SmartScreen window; on macOS, right-click the app
and choose Open. The macOS version is described in [macos/README.md](macos/README.md).

## Features

- Shows up automatically in Control Center under Screen Mirroring
- Video up to 1920 pixels on the long side at up to 60 frames a second
- Follows the phone when it is rotated and resizes the window to fit
- Audio playback on the default output device
- Fullscreen, always-on-top and a statistics overlay
- Rename the receiver from the window; the name is remembered
- Built-in network diagnostics for when a phone cannot find or reach the PC

## Requirements

- Windows 10 or 11
- On Windows N editions, the Media Feature Pack, which provides the H.264 decoder
- An iPhone or iPad on the same network as the PC
- To build: a recent stable Rust toolchain with the MSVC build tools

## Building

```powershell
cargo build --release
```

The program is `target\release\mirrorcaster.exe`. Always use a release build; a debug build
is too slow to mirror in real time.

GitHub also builds the program on every push (see `.github/workflows/build.yml`). The exe
of a run is under the run's Artifacts on the Actions tab, and pushing a tag such as `v0.1.0`
publishes a release with the exe attached.

If the build fails at the link step with `LNK1104`, the project folder path is too long for
Windows. Move the project to a shorter path, or set `CARGO_TARGET_DIR` to a short folder.

## Using it

1. Start `mirrorcaster.exe`. The window shows "Ready to mirror" and the PC's address.
2. The first time, Windows Firewall asks whether to allow the program. Allow it on private
   networks.
3. On the iPhone, open Control Center, tap Screen Mirroring and choose the PC.

To stop, end mirroring on the phone or close the window.

### Controls

| Input | Action |
| --- | --- |
| `F11` or `F`, or double-click | Toggle fullscreen |
| `Esc` | Leave fullscreen |
| `T` | Toggle always on top |
| `I` | Toggle the statistics overlay |
| Right-click | Menu with the same actions |

### Options

```text
--name <name>      the name shown on the iPhone (remembered for next time)
--size <WxH>       the largest picture to ask for (default 1920x1920)
--fps <number>     the highest frame rate to ask for (default 60)
--port <number>    the control port (default 7000, or any free port)
--all-adapters     announce on every network adapter, not only the main one
--verbose          write detailed protocol logs
--netcheck         test which network adapters carry device discovery, then exit
--record <file>    also save the received video frames, for troubleshooting
--play <file>      show a recording made with --record, as if a phone sent it
```

The default size is a square on purpose. A phone fits its picture inside the size it is
given, so a square lets an upright phone be as sharp as one held sideways.

## Troubleshooting

Settings and the log are kept in `%APPDATA%\MirrorCaster`. The log, `mirrorcaster.log`, is
replaced each time the program starts and is the first place to look.

**The PC does not appear on the phone.**
Both devices must be on the same network, and a VPN on either one can hide them from each
other. Run `mirrorcaster.exe --netcheck` to see which network adapters hear other devices.

**The PC appears, but connecting fails.**
Something is blocking incoming connections to the program. Open
`http://<address shown in the window>:7100` in the phone's browser. If the page does not
load, a firewall is in the way. Application firewalls such as Portmaster block incoming
connections for each program by default, separately from Windows Firewall, and need the
program allowed there as well. Firewalls that identify a program by its path need this
again after the program is moved.

**The picture is wrong.**
Start the program with `--record session.frames`, reproduce the problem, and replay the
file afterwards with `--play session.frames`. The same file can be run through the decoder
offline with `cargo run --release --example replay -- session.frames 1 mf`.

## How it works

The AirPlay protocol itself, including pairing, key exchange and decryption, is handled by
the [rust-airplay](https://github.com/rust-airplay/rust-airplay) library. MirrorCaster adds
what a complete receiver needs around it:

- **Discovery.** Its own multicast DNS responder announces the receiver on the adapter that
  leads to the network and repeats the announcement every two seconds.
- **Video.** H.264 is decoded with the decoder built into Windows (Media Foundation),
  converted to RGB on several cores, and drawn with egui.
- **Audio.** AAC-ELD and ALAC are decoded, resampled to the output device's rate and played
  through WASAPI.

A copy of rust-airplay lives in `vendor/` with one change: a much deeper video queue, so a
burst of frames over Wi-Fi is decoded instead of dropped.

`CLAUDE.md` describes the code layout and the reasoning behind these choices in more
detail.

## Limitations

- Windows only.
- H.264 only. HEVC is not offered to the phone, so it sends H.264.
- No PIN or password: any device on the network can mirror to the PC.
- Mirroring only. Sending a video by URL (for example from the YouTube app's AirPlay
  button) is not supported.
- Audio has had little testing so far.

## License

MirrorCaster is free software, licensed under the GNU General Public License, version 3 or
(at your option) any later version. The full text is in [LICENSE](LICENSE).

In short: you may use, change and share it, including commercially. If you distribute a
changed version, you have to make its source available under the same license. It comes
with no warranty.

MirrorCaster builds on [rust-airplay](https://github.com/rust-airplay/rust-airplay), which is
under the same license; a patched copy is in `vendor/rust-airplay`.
