# padmap design

padmap turns a gamepad into a desktop pointer and keyboard on Linux, with a different layer for each
application, and gets out of the way for games. One binary, one YAML file, no GUI. The config is
written by agents as often as by people, so the file format and the command line are the interface,
and both are strict and machine readable.

First target: a GPD WIN Mini 2024 on Manjaro, KDE Plasma 6.8 on Wayland (KWin 6.8.4, kernel 6.18).
The pad is the kernel's xpad device "Microsoft X-Box 360 pad" (045e:028e). The two back buttons arrive
as KEY_SYSRQ and KEY_PAUSE on a second interface of the built-in keyboard, "  Mouse for Windows"
(2f24:0135, phys `.../input1`; the keyboard itself is `.../input0` and must never be opened).
`examples/gpd-win-mini.yaml` is that machine's config.

## How it works

```
evdev devices (grabbed) ──> engine (layers, curves, 250 Hz tick) ──> uinput "padmap keyboard" / "padmap mouse"
                                   ^                                └─> KWin actions over D-Bus
KWin window protocol ──> active app id ──> layer or passthrough
CLI ──> Unix socket ──> daemon
```

- **Input.** The daemon opens only the devices that a `devices.*.match` in the config names, and
  grabs them (EVIOCGRAB), so the desktop no longer sees their raw events. Devices whose sysfs path is
  under `/devices/virtual` (other remappers' copies, padmap's own outputs) are skipped unless the
  match says `virtual: true`.
- **Engine.** Platform independent and deterministic: input events and clock ticks in, output
  events out. The same code runs in the daemon and in `padmap simulate`, `padmap curve` and the tests.
- **Output.** One virtual keyboard ("padmap keyboard") and one virtual mouse ("padmap mouse":
  REL_X, REL_Y, REL_WHEEL, REL_HWHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES, BTN_LEFT, BTN_RIGHT,
  BTN_MIDDLE, BTN_SIDE, BTN_EXTRA). On start the daemon puts "padmap mouse" on KWin's flat
  acceleration profile, so a curve in px/s is px/s on screen. KWin actions go to
  `org.kde.kglobalaccel /component/kwin org.kde.kglobalaccel.Component.invokeShortcut(name)`.
- **Active window.** A Wayland client cannot see other windows. KWin offers its
  `org_kde_plasma_window_management` protocol to a program whose `.desktop` file lists it in
  `X-KDE-Wayland-Interfaces` and whose `Exec=` is the program's real path; the protocol reports each
  window's app id and its active state. padmap installs such a file
  (`packaging/padmap.desktop`). Only the app id is kept; window titles are never stored or logged.
  If the protocol is not offered, `status` says `window_source: "none"` and the default layer stays
  active. (Fallback if KWin refuses: a KWin script, loaded by the daemon over D-Bus, that calls the
  daemon on each window activation. Built only if the probe in row W1 fails.)
- **Control.** The CLI talks to the daemon over `$XDG_RUNTIME_DIR/padmap.sock` (mode 0600), one JSON
  request line, one JSON reply line.
- **Safety.** If the daemon dies, the kernel drops its grabs and its virtual devices, so the raw pad
  works again and no key stays pressed. On every layer change, app change, disable, stop and device
  loss, the engine first releases every output it holds.
- **Privacy.** padmap never opens an input device the config does not name. Input event data
  (what was pressed or moved, including key/button codes and axis values) and window titles never
  appear in logs, errors or panic messages. Debug output counts events; it does not print them.
  The config's own key names may appear in `check` and `reload` errors, as row C6 requires.
  The daemon's descriptors are the configured input nodes, uinput, its sockets, its log, inotify
  and its lock file.

## Code layout

A Cargo workspace. `crates/padmap-core`: config, validation, schema, curves, engine; no platform code.
`crates/padmap-linux`: evdev input, uinput output, the KWin window protocol, KWin over D-Bus.
`crates/padmap`: the binary, the CLI, the control socket and the daemon loop (input threads send to
one channel; the main thread runs the engine and ticks at `tick_hz`). `packaging/`: the `.desktop`
file, the systemd user unit, the udev rule for `/dev/uinput`. `examples/<machine>/`: machine-specific
udev rules.

## Command line

Every command prints JSON on stdout (one object, or JSON lines for `simulate`). Exit codes: 0 ok,
1 error, 2 invalid config, 3 daemon not running.

| Command | Effect |
|---|---|
| `padmap` or `padmap start [--config FILE] [--foreground]` | Starts the daemon in the background and returns once it answers on the socket. If it already runs, prints `status` and starts nothing. `--foreground` is for the systemd unit. |
| `padmap stop` | Releases all outputs and grabs, removes the virtual devices, ends the daemon. |
| `padmap disable` | Releases outputs and grabs: the pad is a plain gamepad. Lasts until `enable`, `stop` or a restart. |
| `padmap enable` | Grabs again with the loaded config. |
| `padmap reload` | Reads the config file again. Valid: it becomes active, the reply has its hash. Invalid: exit 2 with the errors, the old config stays active, `status.last_error` is set. There is no file watcher. |
| `padmap status` | `running, pid, enabled, config_path, config_hash, loaded_at, last_error, window_source, active_app, active_layer, passthrough, devices[{id, name, node, grabbed}]`. |
| `padmap check [FILE]` | Validates a file without the daemon. |
| `padmap resolve --app ID [--config FILE]` | Prints the merged layer for an app id, or `{"passthrough": true}`. |
| `padmap curve --input PATH --at X,Y,... [--config FILE]` | Prints the output rate at each input value, from the engine's own code. PATH is like `base.pad.right_stick`. |
| `padmap simulate --app ID [--config FILE]` | JSON lines of input events on stdin, JSON lines of output events on stdout, on a virtual clock. |
| `padmap schema` | JSON Schema (draft 2020-12) of the config file. |
| `padmap devices` | Input devices present (name, node, phys, ids, virtual) and which config device each matches. Never reads events. |

Default config path: `$XDG_CONFIG_HOME/padmap/config.yaml` (else `~/.config/padmap/config.yaml`).

## Config file, version 1

```yaml
version: 1
tick_hz: 250                    # optional, default 250
devices:
  pad:
    kind: gamepad               # gamepad | keys
    match: {name: "Microsoft X-Box 360 pad"}
  back:
    kind: keys
    match: {name: "  Mouse for Windows", phys: "*/input1"}
default_layer: base             # optional, default "base"
layers:
  base:
    pad:
      a: {mouse: left}
      x: {key: Ctrl+W}
      rt: {scroll: {direction: down, dead_zone: 0.02, outer_dead_zone: 0.10,
                    curve_notches_per_s: {power: 2, min: 0.5, max: 40}}}
      right_stick: {pointer: {dead_zone: 0.002, curve_px_per_s: {points: [[0, 0], [0.5, 18], [1, 2938]]}}}
    back:
      sysrq: {key: Meta+Minus}
  close_window:
    extends: base
    pad:
      x: {kwin: Window Close}
apps:                           # tried in order, first match wins; no match: default_layer
  - {app: systemsettings, layer: close_window}
  - {app: "steam_app_*", layer: passthrough}
```

Rules:

- Errors have one most-specific YAML path with line and column, a message under 200 characters
  naming the bad value, and, for known choices, up to 20 closest-first `expected` values and a `hint`
  when edit distance is at most 2.

- Parsing is strict. An unknown key, a wrong type, an unknown device, input, key name, mouse button
  or layer, an `extends` cycle, a curve with x outside 0..1 or not increasing: each is an error with
  its YAML path (`layers.base.pad.x.kye`) and line and column. `check` reports all errors, not the
  first.
- Units are in the key names: `curve_px_per_s`, `curve_notches_per_s`, `*_ms`. Stick and trigger
  values run from 0 to 1 (a stick's direction is separate).
- A layer has an entry per config device, and under it an entry per input. `extends` names one other
  layer; the child's entry for an input replaces the parent's entry for that input whole.
  `passthrough` is a reserved layer name: the daemon releases its grabs while it applies.
- Gamepad inputs: `a b x y lb rb back start guide ls rs dpad_up dpad_down dpad_left dpad_right`
  (buttons), `lt rt` (triggers, 0..1), `left_stick right_stick`. Keys device inputs: evdev key names
  without `KEY_`, any case (`sysrq`, `pause`).
- Button actions: `{key: "Ctrl+W"}` (a chord: pressed in the order written, released in reverse;
  names are evdev key names without `KEY_`, any case, plus `Ctrl Shift Alt Meta` for the left
  modifiers), `{mouse: left|right|middle|side|extra}`, `{kwin: "<KWin shortcut name>"}` (once, on
  press), `{layer: NAME}` (held: NAME applies while the input is held), `none`.
- A trigger takes a button action with `threshold` (default 0.5), or `{scroll: {...}}`.
- A stick takes `{pointer: {...}}`, `{scroll: {...}}`, or
  `{directions: {threshold: 0.25, up: ACTION, down: ACTION, left: ACTION, right: ACTION}}`.
- Thresholds have a hysteresis of 0.02: pressed at `>= threshold`, released at `< threshold - 0.02`.
- `pointer`: `dead_zone`, `outer_dead_zone` (default 0), `curve_px_per_s`, `invert_x`, `invert_y`,
  `smoothing_ms` (default 0), `edge` (default off). The dead zones are radial: magnitude
  `m = min(1, sqrt(x² + y²))`, speed `curve(m)`, direction kept, so a diagonal moves as fast as a
  straight push of the same size.
- `scroll` on a stick: `vertical` and `horizontal`, each `{dead_zone, outer_dead_zone, curve_notches_per_s,
  invert}`, per axis (an axis lock against stray sideways scrolling), and `glide_ms`. Stick up is
  wheel up and stick right is wheel right unless `invert`. On a trigger: `direction`, `dead_zone`,
  `outer_dead_zone`, `curve_notches_per_s`, `glide_ms`.
- Curves, three forms. x is the raw value 0..1 in every form; below `dead_zone` the output is 0, at or
  above `1 - outer_dead_zone` it is the curve at 1.
  - `{points: [[x, v], ...]}`: monotone cubic interpolation (Fritsch-Carlson), so no overshoot; 0
    before the first point, the last value after the last point.
  - `{expo: k, max: v}`: `v * ((1 - k) u + k u³)` with `u = (x - dead_zone) / (1 - dead_zone - outer_dead_zone)`
    (the curve of Input Remapper's analog mappings).
  - `{power: p, min: a, max: b}`: `a + (b - a) u^p`, same `u`.
- `glide_ms`: after the input falls back into the dead zone, the scroll speed decays with this time
  constant until it is under 0.05 notch/s. 0 is off.
- `smoothing_ms`: exponential smoothing of the stick input. 0 is off.
- `edge: {from: 0.95, after_ms: 300, ramp_ms: 1000, max_factor: 2.0}`: while the magnitude stays at or
  over `from` for longer than `after_ms`, the speed grows linearly to `max_factor` over `ramp_ms`.
  A stick input under `from` ends the hold at once, also while the engine does not tick.
- Scroll output: REL_WHEEL_HI_RES and REL_HWHEEL_HI_RES (120 per notch) every tick with the fraction
  carried, and REL_WHEEL or REL_HWHEEL ±1 each time the carried total crosses a multiple of 120.
- Pointer output: REL_X and REL_Y every tick with the fraction carried.
- The engine ticks only while something can move. An input that wakes it starts the clock at its own
  time, so the first tick counts from the input and not from the last idle wake.
- Buttons are sent on the input event, not on the tick.
- Unmapped keys of a `keys` device go out unchanged through "padmap keyboard". Unmapped inputs of a
  `gamepad` device are dropped.

## Simulate format

Input lines: `{"t_ms": 0, "device": "pad", "input": "x", "value": 1}`; a button is 0 or 1, a trigger
0..1, a stick `{"input": "right_stick", "x": 0.3, "y": -0.2}`; `{"t_ms": 500, "app": "steam_app_1"}`
changes the active app; `{"t_ms": 2000, "end": true}` ends the run (else the last event plus one
second). Output lines: `{"t_ms": 4, "type": "key", "code": "KEY_W", "value": 1}`,
`{"t_ms": 4, "type": "rel", "code": "REL_WHEEL_HI_RES", "value": 7}`,
`{"t_ms": 4, "type": "kwin", "action": "Window Close"}`, `{"t_ms": 500, "type": "grab", "value": false}`.

## Design rows

One testable sentence per row. A row is done when its test passes; the status column says which
test and when.

| Row | Sentence | Test | Status |
|---|---|---|---|
| C1 | `check` exits 0 on `examples/gpd-win-mini.yaml` and exits 2 on each broken variant, with the YAML path, line and column of every error | unit + CLI | `c1_check` passed 2026-12-24 |
| C2 | `schema` output validates the example, and rejects each broken variant of C1 | CLI | `c2_schema` passed 2026-12-24 |
| C3 | `resolve` returns the merged layer by `extends`, the first matching app rule wins, no match gives `default_layer`, `passthrough` gives `{"passthrough": true}` | CLI | `c3_resolve` passed 2026-12-24 |
| C4 | `curve` returns the same values the engine uses; points are monotone cubic, never overshoot; expo and power match their formulas | unit + CLI | `c4_curve + config::tests::c4_curves` passed 2026-12-24 |
| C5 | On the example config, `curve` for `base.pad.right_stick` equals the 24 Dec 2026 curve (6x + 115x³ + 329x⁹ + 250x¹⁰ px/s, sampled every 5%) within 1%, and no 5% step is more than 1.6 times steeper than the step before it | golden | `c5_measured` passed 2026-12-24 |
| C6 | `check` reports each problem once with concise, actionable diagnostics and ranked choices, without changing validity or schema | CLI | `c6_errors` passed 2026-12-24 |
| E1 | A `key` chord presses in order and releases in reverse; `mouse` mirrors the input; `kwin` emits once on press | simulate | `e1_buttons` passed 2026-12-24 |
| E2 | A held `layer` action applies its layer while held; every output held when a layer or app changes is released first | simulate | `e2_layers` passed 2026-12-24 |
| E3 | Trigger scroll over 1 s at a fixed value emits curve × 120 hi-res units ±1, at `tick_hz`, with REL_WHEEL steps at every 120 | simulate | `e3_trigger_second` passed 2026-12-24 |
| E4 | Stick pointer speed over 1 s equals the curve at the radial magnitude ±1%, and a diagonal equals a straight push of the same magnitude | simulate | `e4_radial_second` passed 2026-12-24 |
| E5 | Stick scroll uses per-axis dead zones and `invert` | simulate | `e5_axis_scroll` passed 2026-12-24 |
| E6 | Thresholds press at the threshold and release 0.02 below it; `directions` maps a stick to four actions | simulate | `e6_thresholds` passed 2026-12-24 |
| E7 | `glide_ms`, `smoothing_ms` and `edge` behave as defined, and are off by default | simulate | `e7_effects` passed 2026-12-24 |
| E8 | An app event that maps to `passthrough` releases outputs, then emits `grab false`; leaving it emits `grab true` | simulate | `e8_passthrough` passed 2026-12-24 |
| W1 | On the GPD, a minimal client bound to `org_kde_plasma_window_management` with the `.desktop` file prints the active app id on every focus change | probe | passed 2026-12-24: v18 with and without the desktop file; a passive 30-minute probe saw a focus change (`org.kde.konsole`, then no active window, then `chromium`) |
| L1 | The Linux library lists devices from sysfs without opening inputs, matches explicit specs, grabs and reads only matched nodes, and reports hotplug within 2 s | public library GPD virtual-device test | passed on GPD: opt-in serialized integration tests |
| L2 | The Linux library creates keyboard/mouse outputs, writes synchronized batches, and controls flat/enabled properties and shortcuts through KWin D-Bus | public library GPD virtual-device test | passed on GPD: opt-in serialized integration tests |
| L3 | The window library delivers active-app changes on its own thread and exposes the source name | public library/probe GPD | passed on GPD: window_snapshot, threaded initial active-app delivery |
| P1 | Packaging supplies a hidden Wayland-authorized desktop entry, restarting user unit and scoped uaccess rules | udevadm verify and template inspection | passed on GPD: python3 packaging/check.py; two rules verified, none installed |
| D1 | `padmap` returns within 2 s with the daemon running; a second call prints status and starts no second daemon | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D2 | `stop`, `disable`, `enable`, `reload` and `status` behave as in the command table, `reload` of a broken file keeps the old config | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D3 | Only matching, non-virtual devices are opened; the built-in keyboard node is never opened; no key event is ever logged | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D4 | Unmapped keys of a `keys` device are forwarded; unmapped gamepad inputs are dropped | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D5 | A device that disappears has its outputs released; when it comes back it is grabbed again within 2 s | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D6 | `kill -9` of the daemon leaves no pressed key and no grab | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D7 | "padmap mouse" is on KWin's flat profile after start, and virtual right-stick holds at 0.5, 0.86 and 1.0 produce one-second REL_X totals within 3% of `curve`, with test outputs disabled in KWin | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D8 | The active app from KWin selects the layer; a `steam_app_*` window gives the raw pad to the game | GPD | `d1_to_d8_daemon_virtual` passed 2026-12-24 |
| D9 | The systemd user unit starts padmap at login and restarts it on failure; the udev rules give the user access to the configured devices and `/dev/uinput` | GPD | `packaging/check.py` + `systemd-analyze --user verify` passed 2026-12-24 (verification only; not installed) |

## Review regressions

| Row | Sentence | Test | Status |
|---|---|---|---|
| R1 | Release-all cancels held layers when disable or loss prevents their physical release | public engine `release_all_cancels_held_layer` | passed after reproduced failure |
| R2 | Idle readers block in poll and engine ticks run only for motion, smoothing or glide; hotplug reconciliation is at most once per second | public engine and 30 s virtual GPD measurement | passed: 30 s idle reduced from 331 CPU ticks / 55354 switches to 14 / 153 |
| R3 | Window session loss clears the source and app and retries with a one-second backoff | fake session supervisor + GPD snapshot | fake supervisor passed; no real compositor restart |
| R4 | Socket creation is owner-only at bind, live listeners are never treated as stale, and start ownership is serialized | Linux socket regression + virtual daemon | socket regression and concurrent-start virtual test passed |
| R5 | Reader messages carry a grab/open epoch so queued input or loss from a retired reader cannot affect a new session | epoch regression + virtual daemon | passed; guard-only race test |
| R6 | KWin Active(None) is applied only after 50 ms without a replacement app id; app ids apply immediately and source loss clears immediately | controllable-clock daemon/engine regression | `absent_app_waits_50ms_and_replacement_is_immediate` passed after runtime failure |

### Settled review findings

- Release-before-ungrab is repaired: both output batches, including SYN_REPORT, finish before
  the grab controller runs, even if ungrab fails (`passthrough_writes_releases_before_ungrab`).
- Live removal of the bound window-management registry global clears windows, source and app;
  reannouncement binds again (`registry_removal_clears_window_source`, fake registry regression).
- Finding 7 was a false alarm: C6's config key-name diagnostics do not expose input event data.
  The contradictory ignored test was removed; config parsing and the CLI contract are unchanged.

## Measured reference, 22 Dec 2026

Right stick on Input Remapper 2.2.1 with the presets this config ports, on-screen px/s with the flat
profile: tilt 1% 0, 5% 0.3, 10% 0.7, 20% 2.3, 30% 5.0, 40% 10, 50% 18, 60% 28, 70% 44, 80% 64, 84% 72,
86% 196, 88% 352, 90% 608, 92% 962, 94% 1418, 96% 2026, 98% 2932, 100% 2938.
