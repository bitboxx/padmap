# Agent brief for padmap

- `docs/DESIGN.md` is the contract. A feature gets a design row there first, then code, then a test
  through the public interface (CLI or simulate), then the row's status is updated. A bug found gets a
  regression test that fails before the repair.
- The config format and the CLI output are an interface for other agents: strict parsing, every
  error with its YAML path, JSON on stdout, the exit codes in the design. Do not loosen them.
- The engine (`src/engine`, `src/config`, `src/curve`) has no platform code and is tested on any OS
  with `cargo test`. Linux code (evdev, uinput, Wayland, D-Bus, the socket) sits behind
  `#[cfg(target_os = "linux")]`.
- Never build in this folder on the Mac: it is a synced volume and `target/` would sync. Work in a
  clone outside it, or set `CARGO_TARGET_DIR`.
- Never open, log or print events of an input device the config does not name. On the test machine
  the built-in keyboard shares a USB device with the back buttons: only `.../input1` may be opened.
- Hardware tests use a virtual pad made with uinput, never the real pad, and turn padmap's output
  devices off in KWin while they run, so the tests do not move the user's pointer.
- No personal data in the repo: no names, no paths of the developer's machines beyond the device
  model, no notes from elsewhere.
- Modern Rust 2024 edition, `cargo fmt`, `cargo clippy -- -D warnings` clean.
