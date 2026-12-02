# MirrorCaster for macOS

The macOS program, kept separate from the Windows one in the folder above on purpose: do
not change files outside `macos/` for a macOS need. See `README.md` here for the build
commands and what differs, and `../CLAUDE.md` for the decisions that apply to both.

- Build and test from this folder: `cargo build --release`, `cargo test --release`.
- The shared modules are pulled in with `#[path = "../../src/..."]` in `src/main.rs`. The
  shared `video.rs` imports `crate::mf::{MfDecoder, Nv12}`; `main.rs` maps that name onto
  `vt::VtDecoder`, so the two decoders must keep the same interface.
- `src/main.rs` and `src/discovery.rs` are copies of the Windows files with small changes;
  keep them in step when the originals change.
- `unsafe` is confined to `src/vt.rs` (VideoToolbox and Core Foundation calls).
- This folder has its own `Cargo.lock` and `target/`.
