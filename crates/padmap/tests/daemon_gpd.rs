#![cfg(target_os = "linux")]
//! Opt-in hardware integration: exclusively virtual inputs, isolated daemon and disabled outputs.
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, InputEvent, KeyCode, UinputAbsSetup,
    uinput::VirtualDevice,
};
use padmap_linux::{devices, kwin::KWin, window::WindowClient};
use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};
fn wait<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "two second deadline");
        thread::sleep(Duration::from_millis(5));
    }
}
fn pad(name: &str) -> VirtualDevice {
    let keys: AttributeSet<KeyCode> = [
        KeyCode::BTN_SOUTH,
        KeyCode::BTN_EAST,
        KeyCode::BTN_NORTH,
        KeyCode::BTN_WEST,
        KeyCode::BTN_TL,
        KeyCode::BTN_TR,
        KeyCode::BTN_SELECT,
        KeyCode::BTN_START,
        KeyCode::BTN_MODE,
        KeyCode::BTN_THUMBL,
        KeyCode::BTN_THUMBR,
    ]
    .into_iter()
    .collect();
    let mut b = VirtualDevice::builder()
        .unwrap()
        .name(name)
        .with_keys(&keys)
        .unwrap();
    for (code, min, max) in [
        (0, -32768, 32767),
        (1, -32768, 32767),
        (3, -32768, 32767),
        (4, -32768, 32767),
        (2, 0, 255),
        (5, 0, 255),
        (16, -1, 1),
        (17, -1, 1),
    ] {
        b = b
            .with_absolute_axis(&UinputAbsSetup::new(
                AbsoluteAxisCode(code),
                AbsInfo::new(0, min, max, 0, 0, 0),
            ))
            .unwrap();
    }
    b.build().unwrap()
}
fn node(d: &mut VirtualDevice) -> PathBuf {
    d.enumerate_dev_nodes_blocking()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
}
struct Test {
    dir: PathBuf,
    socket: PathBuf,
    prefix: String,
    pid: Option<u32>,
}
impl Test {
    fn command(&self, args: &[&str]) -> (i32, Value) {
        let output = Command::new(env!("CARGO_BIN_EXE_padmap"))
            .args(args)
            .env("PADMAP_SOCKET", &self.socket)
            .env("PADMAP_OUTPUT_PREFIX", &self.prefix)
            .env("PADMAP_KWIN_DRY_RUN", self.dir.join("kwin-calls.jsonl"))
            .env("XDG_CONFIG_HOME", &self.dir)
            .env("XDG_STATE_HOME", &self.dir)
            .output()
            .unwrap();
        let v = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            panic!(
                "non-JSON CLI response: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        });
        (output.status.code().unwrap(), v)
    }
    fn ok(&self, args: &[&str]) -> Value {
        let (code, v) = self.command(args);
        assert_eq!(code, 0, "{v}");
        v
    }
    fn status(&self) -> Value {
        self.ok(&["status"])
    }
    fn start(&mut self) -> Value {
        let begin = Instant::now();
        let s = self.ok(&[]);
        assert!(begin.elapsed() < Duration::from_secs(2));
        self.pid = Some(s["pid"].as_u64().unwrap() as u32);
        s
    }
    fn outputs(&self, k: &KWin) -> (evdev::Device, evdev::Device) {
        let mut nodes = vec![];
        for suffix in ["keyboard", "mouse"] {
            let name = format!("{} {suffix}", self.prefix);
            let p = wait(|| k.device(&name).ok());
            k.set_enabled(&p, false).unwrap();
            assert!(!k.enabled(&p).unwrap());
            let info = wait(|| {
                devices::list()
                    .unwrap()
                    .into_iter()
                    .find(|d| d.name == name)
            });
            let d = evdev::Device::open(info.node).unwrap();
            d.set_nonblocking(true).unwrap();
            nodes.push(d);
        }
        (nodes.remove(0), nodes.remove(0))
    }
}
impl Drop for Test {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            let _ = self.command(&["stop"]);
            // PID belongs only to the daemon spawned by this test; no pattern-based kills.
            if fs::metadata(format!("/proc/{pid}")).is_ok() {
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn drain(d: &mut evdev::Device) -> Vec<(u16, u16, i32)> {
    let mut all = vec![];
    loop {
        match d.fetch_events() {
            Ok(events) => {
                let events: Vec<_> = events
                    .map(|e| (e.event_type().0, e.code(), e.value()))
                    .collect();
                if events.is_empty() {
                    break;
                }
                all.extend(events);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("{e}"),
        }
    }
    all
}
fn received(d: &mut evdev::Device, code: u16, value: i32) {
    wait(|| drain(d).contains(&(1, code, value)).then_some(()));
}
fn emit(p: &mut VirtualDevice, kind: u16, code: u16, value: i32) {
    p.emit(&[InputEvent::new(kind, code, value)]).unwrap();
}
fn config(app: &str) -> String {
    format!(
        r#"version: 1
tick_hz: 250
devices:
  pad:
    kind: gamepad
    match: {{name: padmap-test pad, virtual: true}}
  keys:
    kind: keys
    match: {{name: padmap-test keys, virtual: true}}
  excluded:
    kind: gamepad
    match: {{name: padmap-test excluded}}
default_layer: base
layers:
  base:
    pad:
      a: {{key: W}}
      x: {{mouse: left}}
      guide: {{kwin: Window Close}}
      right_stick:
        pointer:
          dead_zone: 0.002
          curve_px_per_s:
            points: [[0.01, 0], [0.05, 0.3], [0.10, 0.7], [0.20, 2.3], [0.30, 5.0], [0.40, 10], [0.50, 18], [0.60, 28], [0.70, 44], [0.80, 64], [0.84, 72], [0.86, 196], [0.88, 352], [0.90, 608], [0.92, 962], [0.94, 1418], [0.96, 2026], [0.98, 2932], [1.00, 2938]]
  active:
    extends: base
    pad:
      a: {{key: E}}
apps:
  - {{app: {app:?}, layer: active}}
  - {{app: 'steam_app_*', layer: passthrough}}
"#
    )
}
#[test]
fn d1_to_d8_daemon_virtual() {
    if std::env::var_os("PADMAP_GPD_TEST").is_none() {
        return;
    }
    let root = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/padmap-build");
    let dir = root.join(format!("daemon-test-{}", std::process::id()));
    fs::create_dir_all(dir.join("padmap")).unwrap();
    let mut test = Test {
        dir,
        socket: PathBuf::from(format!(
            "/run/user/1000/padmap-test-{}.sock",
            std::process::id()
        )),
        prefix: format!("padmap-test-{}", std::process::id()),
        pid: None,
    };
    let path = test.dir.join("padmap/config.yaml");
    let initial = config("padmap-test-no-such-app");
    fs::write(&path, &initial).unwrap();
    let mut pad = pad("padmap-test pad");
    let pad_node = node(&mut pad);
    let keys: AttributeSet<KeyCode> = [
        KeyCode::KEY_PAUSE,
        KeyCode::KEY_SYSRQ,
        KeyCode::KEY_A,
        KeyCode::KEY_SPACE,
        KeyCode::KEY_ENTER,
    ]
    .into_iter()
    .collect();
    let mut keys = VirtualDevice::builder()
        .unwrap()
        .name("padmap-test keys")
        .with_keys(&keys)
        .unwrap()
        .build()
        .unwrap();
    let key_node = node(&mut keys);
    let mut excluded = crate::pad("padmap-test excluded");
    let excluded_node = node(&mut excluded);
    let kwin = KWin::connect().unwrap();
    // Raw virtual keyboard/pad nodes must also be disabled before ungrabbing or emitting.
    {
        let p = wait(|| kwin.device("padmap-test keys").ok());
        kwin.set_enabled(&p, false).unwrap();
        assert!(!kwin.enabled(&p).unwrap());
    }
    let (first, competing) = thread::scope(|scope| {
        let other = scope.spawn(|| test.ok(&["start"]));
        let first = test.ok(&["start"]);
        (first, other.join().unwrap())
    });
    test.pid = Some(first["pid"].as_u64().unwrap() as u32);
    assert_eq!(first["pid"], competing["pid"]);
    let pid = test.pid.unwrap();
    let second = test.ok(&["start"]);
    assert_eq!(first["pid"], second["pid"]);
    assert_eq!(
        fs::metadata(&test.socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (mut keyboard, mut mouse) = test.outputs(&kwin);
    wait(|| (test.status()["devices"].as_array().unwrap().len() == 2).then_some(()));
    for entry in fs::read_dir(format!("/proc/{pid}/fd")).unwrap() {
        let target = fs::read_link(entry.unwrap().path()).unwrap();
        let s = target.to_string_lossy();
        if s.starts_with("/dev/input/") {
            assert!(target == pad_node || target == key_node);
            assert_ne!(target, excluded_node);
        }
    }
    assert!(
        test.status()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["grabbed"] == true)
    );
    let listing = test.ok(&["devices"]);
    assert!(
        listing["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["node"] == excluded_node.to_str().unwrap()
                && d["matches"].as_array().unwrap().is_empty())
    );
    // Resting virtual inputs: count every thread, not just the main loop.
    let before = idle_sample(pid);
    thread::sleep(Duration::from_secs(30));
    let after = idle_sample(pid);
    let cpu = after.0 - before.0;
    let switches = after.1 - before.1;
    eprintln!("idle 30s: cpu_ticks={cpu}, context_switches={switches}");
    assert!(
        switches < 1000,
        "idle reader/tick polling: {switches} switches"
    );
    // D4: unmapped keyboard forwarded, unmapped pad dropped; mapped mouse button immediate.
    emit(&mut keys, 1, 119, 1);
    received(&mut keyboard, 119, 1);
    emit(&mut keys, 1, 119, 0);
    received(&mut keyboard, 119, 0);
    emit(&mut pad, 1, 305, 1);
    emit(&mut pad, 1, 305, 0);
    thread::sleep(Duration::from_millis(30));
    assert!(drain(&mut keyboard).is_empty());
    assert!(drain(&mut mouse).is_empty());
    emit(&mut pad, 1, 307, 1);
    received(&mut mouse, 272, 1);
    emit(&mut pad, 1, 307, 0);
    received(&mut mouse, 272, 0);
    // KWin dispatch is dry-run only: assert the call without invoking a shortcut.
    emit(&mut pad, 1, 316, 1);
    let call = wait(|| {
        fs::read_to_string(test.dir.join("kwin-calls.jsonl"))
            .ok()
            .filter(|s| !s.is_empty())
    });
    let call: Value = serde_json::from_str(call.trim()).unwrap();
    assert_eq!(call["destination"], "org.kde.kglobalaccel");
    assert_eq!(call["path"], "/component/kwin");
    assert_eq!(call["interface"], "org.kde.kglobalaccel.Component");
    assert_eq!(call["method"], "invokeShortcut");
    assert_eq!(call["args"][0], "Window Close");
    emit(&mut pad, 1, 316, 0);
    // D2: every control and invalid reload retain the loaded configuration.
    emit(&mut pad, 1, 304, 1);
    received(&mut keyboard, 17, 1);
    assert_eq!(test.ok(&["disable"])["enabled"], false);
    received(&mut keyboard, 17, 0);
    assert!(
        test.status()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["grabbed"] == false)
    );
    emit(&mut pad, 1, 304, 0);
    // Reconnect during disable must stay ungrabbed, and cannot forward raw input.
    drop(pad);
    let mut pad = crate::pad("padmap-test pad");
    let disabled_node = node(&mut pad);
    wait(|| {
        test.status()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["node"] == disabled_node.to_str().unwrap() && d["grabbed"] == false)
            .then_some(())
    });
    emit(&mut pad, 1, 304, 1);
    emit(&mut pad, 1, 304, 0);
    thread::sleep(Duration::from_millis(30));
    assert!(drain(&mut keyboard).is_empty());
    test.ok(&["enable"]);
    let old_hash = test.status()["config_hash"].clone();
    fs::write(&path, "version: wrong\n").unwrap();
    let (code, bad) = test.command(&["reload"]);
    assert_eq!(code, 2);
    assert!(bad["errors"].is_array());
    assert_eq!(test.status()["config_hash"], old_hash);
    assert!(!test.status()["last_error"].is_null());
    fs::write(&path, &initial).unwrap();
    test.ok(&["reload"]);
    assert!(test.status()["last_error"].is_null());
    wait(|| (test.status()["devices"].as_array().unwrap().len() == 2).then_some(()));
    // D5: loss releases held output, recreation is grabbed within the deadline.
    emit(&mut pad, 1, 304, 1);
    received(&mut keyboard, 17, 1);
    drop(pad);
    received(&mut keyboard, 17, 0);
    let begin = Instant::now();
    let mut pad = crate::pad("padmap-test pad");
    let pad_node = node(&mut pad);
    wait(|| {
        test.status()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["node"] == pad_node.to_str().unwrap() && d["grabbed"] == true)
            .then_some(())
    });
    assert!(begin.elapsed() < Duration::from_secs(2));
    // D7: actual evdev REL_X totals, not desktop motion; compare public curve CLI.
    wait(|| (test.status()["mouse_flat"] == true).then_some(()));
    for value in [0.5, 0.86, 1.0] {
        let curve = test.ok(&[
            "curve",
            "--input",
            "base.pad.right_stick",
            "--at",
            &value.to_string(),
        ]);
        let rate = curve["values"][0]["rate"].as_f64().unwrap();
        drain(&mut mouse);
        emit(&mut pad, 3, 3, (value * 32767.0_f64).round() as i32);
        // Warm up outside the measurement interval so integer pixel truncation at
        // the first tick cannot turn 18 px/s into a misleading 17 px sample.
        thread::sleep(Duration::from_millis(100));
        drain(&mut mouse);
        let end = Instant::now() + Duration::from_secs(1);
        let mut total = 0;
        while Instant::now() < end {
            total += drain(&mut mouse)
                .iter()
                .filter(|e| e.0 == 2 && e.1 == 0)
                .map(|e| e.2)
                .sum::<i32>();
            thread::sleep(Duration::from_millis(2));
        }
        emit(&mut pad, 3, 3, 0);
        thread::sleep(Duration::from_millis(10));
        total += drain(&mut mouse)
            .iter()
            .filter(|e| e.0 == 2 && e.1 == 0)
            .map(|e| e.2)
            .sum::<i32>();
        assert!(
            (f64::from(total) - rate).abs() <= rate * 0.03,
            "tilt {value}: total {total}, curve {rate}"
        );
    }
    // D8: compare independent window client without changing focus, then reload app rule.
    let client = WindowClient::spawn().unwrap();
    let app = client
        .changes
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    wait(|| (test.status()["active_app"] == app).then_some(()));
    assert_eq!(test.status()["window_source"], "kwin-wayland");
    fs::write(&path, config(&app)).unwrap();
    test.ok(&["reload"]);
    wait(|| {
        (test.status()["active_layer"] == "active"
            && test.status()["devices"].as_array().unwrap().len() == 2)
            .then_some(())
    });
    emit(&mut pad, 1, 304, 1);
    received(&mut keyboard, 18, 1);
    emit(&mut pad, 1, 304, 0);
    received(&mut keyboard, 18, 0);
    // Select passthrough for the existing app without changing desktop focus.
    fs::write(
        &path,
        config(&app).replace("layer: active}", "layer: passthrough}"),
    )
    .unwrap();
    test.ok(&["reload"]);
    wait(|| {
        (test.status()["passthrough"] == true
            && test.status()["devices"].as_array().unwrap().len() == 2)
            .then_some(())
    });
    assert!(
        test.status()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["grabbed"] == false)
    );
    fs::write(&path, config(&app)).unwrap();
    test.ok(&["reload"]);
    wait(|| {
        (test.status()["active_layer"] == "active"
            && test.status()["devices"].as_array().unwrap().len() == 2)
            .then_some(())
    });
    // D6: kernel destroys outputs and releases grabs after SIGKILL of the exact test PID.
    emit(&mut pad, 1, 304, 1);
    received(&mut keyboard, 18, 1);
    assert!(
        Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    test.pid = None;
    wait(|| {
        (!devices::list()
            .unwrap()
            .iter()
            .any(|d| d.name.starts_with(&test.prefix)))
        .then_some(())
    });
    let mut probe = evdev::Device::open(&pad_node).unwrap();
    wait(|| probe.grab().ok());
    probe.ungrab().unwrap();
    drop(keyboard);
    drop(mouse);
    // Restart after a stale socket, then graceful stop destroys all output nodes too.
    test.start();
    let _outputs = test.outputs(&kwin);
    let s = test.ok(&["stop"]);
    assert_eq!(s["running"], false);
    test.pid = None;
    wait(|| (!test.socket.exists()).then_some(()));
    assert_eq!(test.command(&["status"]).0, 3);
}
use std::os::unix::fs::PermissionsExt;

fn idle_sample(pid: u32) -> (u64, u64) {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<_> = stat
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let cpu = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    let switches = fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .map(|entry| {
            fs::read_to_string(entry.unwrap().path().join("status"))
                .unwrap()
                .lines()
                .filter(|line| {
                    line.starts_with("voluntary_ctxt_switches:")
                        || line.starts_with("nonvoluntary_ctxt_switches:")
                })
                .map(|line| {
                    line.split_whitespace()
                        .nth(1)
                        .unwrap()
                        .parse::<u64>()
                        .unwrap()
                })
                .sum::<u64>()
        })
        .sum();
    (cpu, switches)
}
