//! Linux orchestration. Only the main thread owns the deterministic engine.
use crate::{Command, default_path, fail, print};
use padmap_core::{Config, Engine, Input};
use padmap_linux::{
    devices::{self, DeviceInfo, DeviceSpec, RawEvent, Reader, Watcher},
    kwin::KWin,
    output::Output,
    window,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command as Process, Stdio},
    sync::mpsc::{self, Sender},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn socket() -> PathBuf {
    std::env::var_os("PADMAP_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default())
                .join("padmap.sock")
        })
}
fn request(command: &str) -> io::Result<Value> {
    let mut stream = UnixStream::connect(socket())?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "{}", json!({"command":command}))?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(io::Error::other)
}
fn reply(v: Value) {
    let code = v["exit_code"].as_i64().unwrap_or(0) as i32;
    if code != 0 {
        fail(code, v);
    }
    print(v);
}
// The successful detached child is intentionally reparented when this short-lived CLI exits.
#[allow(clippy::zombie_processes)]
pub(super) fn cli(command: Option<Command>) {
    let (config, foreground) = match command {
        None => (None, false),
        Some(Command::Start { config, foreground }) => (config, foreground),
        Some(Command::Devices) => {
            let config = crate::load(None);
            let specs = specs(&config);
            match devices::list() {
                Ok(list) => print(
                    json!({"devices":list.iter().map(|d| json!({"name":d.name,"node":d.node,"phys":d.phys,"vendor":d.vendor,"product":d.product,"virtual":d.virtual_device,"matches":specs.iter().filter(|(_, s)|s.matches(d)).map(|(id,_)|id).collect::<Vec<_>>()})).collect::<Vec<_>>()}),
                ),
                Err(e) => fail(1, json!({"ok":false,"error":e.to_string()})),
            }
            return;
        }
        Some(c) => {
            let name = match c {
                Command::Stop => "stop",
                Command::Enable => "enable",
                Command::Disable => "disable",
                Command::Reload => "reload",
                Command::Status => "status",
                _ => unreachable!(),
            };
            match request(name) {
                Ok(v) => reply(v),
                Err(e) => fail(3, json!({"running":false,"error":e.to_string()})),
            }
            return;
        }
    };
    if let Ok(v) = request("status") {
        reply(v);
        return;
    }
    let path = config.unwrap_or_else(default_path);
    // Validate before detaching, preserving structured YAML errors and exit 2.
    let config = crate::load(Some(path.clone()));
    if foreground {
        if let Err(e) = run(path, config) {
            fail(1, json!({"ok":false,"error":e.to_string()}));
        }
        return;
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
        })
        .join("padmap");
    let spawn = || -> io::Result<std::process::Child> {
        fs::create_dir_all(&state)?;
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(state.join("padmap.log"))?;
        let mut cmd = Process::new(std::env::current_exe()?);
        cmd.args(["start", "--foreground", "--config"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        // SAFETY: setsid is async-signal-safe and touches no Rust state after fork.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn()
    };
    let mut child = spawn().unwrap_or_else(|e| fail(1, json!({"error":e.to_string()})));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(v) = request("status") {
            reply(v);
            return;
        }
        // A competing starter may win ownership while our child exits.
        let _ = child.try_wait();
        thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    fail(
        1,
        json!({"error":"daemon did not become ready within 2 seconds"}),
    );
}
fn specs(c: &Config) -> Vec<(String, DeviceSpec)> {
    c.0["devices"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, d)| {
            let m = &d["match"];
            (
                id.clone(),
                DeviceSpec {
                    name: m["name"].as_str().unwrap().into(),
                    phys: m["phys"].as_str().map(str::to_owned),
                    vendor: m["vendor"].as_u64().map(|x| x as u16),
                    product: m["product"].as_u64().map(|x| x as u16),
                    virtual_device: m["virtual"].as_bool().unwrap_or(false),
                },
            )
        })
        .collect()
}
fn hash(c: &Config) -> String {
    format!("{:x}", Sha256::digest(c.0.to_string()))
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
enum Message {
    Events(PathBuf, u64, Vec<RawEvent>),
    Lost(PathBuf, u64),
    Control(Value, Sender<Value>),
    App(Option<String>),
    WindowSource(bool),
    Flat(bool),
}
#[derive(Default)]
struct AppDelay {
    deadline: Option<Instant>,
}
impl AppDelay {
    fn update(&mut self, app: Option<String>, now: Instant) -> Option<Option<String>> {
        if app.is_some() {
            self.deadline = None;
            Some(app)
        } else {
            self.deadline.get_or_insert(now + Duration::from_millis(50));
            None
        }
    }
    fn due(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.deadline = None;
            true
        } else {
            false
        }
    }
}
enum ReaderControl {
    Grab(bool, u64, Sender<io::Result<()>>),
    Stop,
}
fn fresh_epoch() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
fn current_epoch(message: u64, device: u64) -> bool {
    message == device
}
struct Device {
    epoch: u64,
    id: String,
    info: DeviceInfo,
    controls: Sender<ReaderControl>,
    wake: UnixStream,
    handle: Option<thread::JoinHandle<()>>,
    grabbed: bool,
    axes: BTreeMap<u16, evdev::AbsInfo>,
    values: BTreeMap<u16, i32>,
}
impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.controls.send(ReaderControl::Stop);
        let _ = self.wake.write_all(&[1]);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
impl Device {
    fn grab(&mut self, value: bool) -> io::Result<()> {
        if self.grabbed == value {
            return Ok(());
        }
        let (tx, rx) = mpsc::channel();
        self.epoch = fresh_epoch();
        self.values.clear();
        self.controls
            .send(ReaderControl::Grab(value, self.epoch, tx))
            .map_err(io::Error::other)?;
        self.wake.write_all(&[1])?;
        rx.recv_timeout(Duration::from_millis(100))
            .map_err(io::Error::other)??;
        self.grabbed = value;
        Ok(())
    }
    fn open(
        id: String,
        info: DeviceInfo,
        spec: &DeviceSpec,
        tx: Sender<Message>,
        grab: bool,
    ) -> io::Result<Self> {
        let mut reader = Reader::open(&info, spec)?;
        reader.set_nonblocking(true)?;
        let axes = reader.abs_info().unwrap_or_default().into_iter().collect();
        if grab {
            reader.grab()?;
        }
        let (controls, rx) = mpsc::channel();
        let (wake, mut reader_wake) = UnixStream::pair()?;
        reader_wake.set_nonblocking(true)?;
        let node = info.node.clone();
        let epoch = fresh_epoch();
        let handle = thread::spawn(move || {
            let mut active = grab;
            let mut epoch = epoch;
            loop {
                while let Ok(c) = rx.try_recv() {
                    match c {
                        ReaderControl::Stop => return,
                        ReaderControl::Grab(on, next_epoch, reply) => {
                            // Discard events queued on the ungrabbed side of the boundary.
                            while reader.read().is_ok_and(|events| !events.is_empty()) {}
                            let result = if on { reader.grab() } else { reader.ungrab() };
                            if result.is_ok() {
                                active = on;
                                epoch = next_epoch;
                            }
                            let _ = reply.send(result);
                        }
                    }
                }
                match reader.read() {
                    Ok(events) => {
                        if active
                            && !events.is_empty()
                            && tx
                                .send(Message::Events(node.clone(), epoch, events))
                                .is_err()
                        {
                            return;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => {
                        let _ = tx.send(Message::Lost(node, epoch));
                        return;
                    }
                }
                use std::os::fd::AsRawFd;
                let mut fds = [
                    libc::pollfd {
                        fd: reader.raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: reader_wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: both owned descriptors and the array remain live during poll.
                let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
                if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    let _ = tx.send(Message::Lost(node, epoch));
                    return;
                }
                use std::io::Read;
                let _ = reader_wake.read(&mut [0; 64]);
            }
        });
        Ok(Self {
            epoch,
            id,
            info,
            controls,
            wake,
            handle: Some(handle),
            grabbed: grab,
            axes,
            values: BTreeMap::new(),
        })
    }
    fn scale(&self, code: u16, trigger: bool) -> f64 {
        let v = *self.values.get(&code).unwrap_or(&0) as f64;
        let Some(info) = self.axes.get(&code) else {
            return 0.0;
        };
        let (min, max) = (info.minimum() as f64, info.maximum() as f64);
        if max <= min {
            return 0.0;
        }
        if trigger {
            ((v - min) / (max - min)).clamp(0.0, 1.0)
        } else if v == 0.0 || v == -1.0 {
            0.0
        } else if v < 0.0 {
            (v / -min).clamp(-1.0, 0.0)
        } else {
            (v / max).clamp(0.0, 1.0)
        }
    }
    fn translate(&mut self, e: RawEvent, keys: bool) -> Vec<Input> {
        if e.event_type == 1 {
            if keys {
                return vec![Input::button(
                    format!("{:?}", evdev::KeyCode(e.code)),
                    f64::from(e.value != 0),
                )];
            }
            let name = match e.code {
                304 => "a",
                305 => "b",
                307 => "x",
                308 => "y",
                310 => "lb",
                311 => "rb",
                314 => "back",
                315 => "start",
                316 => "guide",
                317 => "ls",
                318 => "rs",
                _ => return vec![],
            };
            return vec![Input::button(name, f64::from(e.value != 0))];
        }
        if e.event_type != 3 || keys {
            return vec![];
        }
        self.values.insert(e.code, e.value);
        match e.code {
            0 | 1 => vec![Input::stick(
                "left_stick",
                self.scale(0, false),
                self.scale(1, false),
            )],
            3 | 4 => vec![Input::stick(
                "right_stick",
                self.scale(3, false),
                self.scale(4, false),
            )],
            2 => vec![Input::button("lt", self.scale(2, true))],
            5 => vec![Input::button("rt", self.scale(5, true))],
            16 | 17 => {
                let (negative, positive) = if e.code == 16 {
                    ("dpad_left", "dpad_right")
                } else {
                    ("dpad_up", "dpad_down")
                };
                vec![
                    Input::button(negative, f64::from(e.value < 0)),
                    Input::button(positive, f64::from(e.value > 0)),
                ]
            }
            _ => vec![],
        }
    }
}
struct Outputs {
    keyboard: Output,
    mouse: Output,
    actions: Sender<String>,
}
impl Outputs {
    fn emit(
        &mut self,
        events: Vec<padmap_core::Output>,
        devices: &mut BTreeMap<PathBuf, Device>,
        enabled: bool,
    ) -> io::Result<()> {
        emit_events(
            events,
            enabled,
            |mouse, events| {
                if mouse {
                    self.mouse.write(events)
                } else {
                    self.keyboard.write(events)
                }
            },
            |on| {
                for d in devices.values_mut() {
                    d.grab(on)?;
                }
                Ok(())
            },
            |name| {
                let _ = self.actions.send(name.into());
            },
        )
    }
}
fn emit_events(
    events: Vec<padmap_core::Output>,
    enabled: bool,
    mut write: impl FnMut(bool, &[RawEvent]) -> io::Result<()>,
    mut grab: impl FnMut(bool) -> io::Result<()>,
    mut action: impl FnMut(&str),
) -> io::Result<()> {
    let (mut keys, mut mouse) = (vec![], vec![]);
    for out in events {
        let e = out.event;
        let code = e["code"].as_str().unwrap_or("");
        let value = e["value"].as_i64().unwrap_or(0) as i32;
        match e["type"].as_str().unwrap_or("") {
            "key" => {
                if let Ok(code) = code.parse::<evdev::KeyCode>() {
                    keys.push(RawEvent {
                        event_type: 1,
                        code: code.0,
                        value,
                    });
                }
            }
            "button" => {
                if let Ok(code) = code.parse::<evdev::KeyCode>() {
                    mouse.push(RawEvent {
                        event_type: 1,
                        code: code.0,
                        value,
                    });
                }
            }
            "rel" => {
                if let Ok(code) = code.parse::<evdev::RelativeAxisCode>() {
                    mouse.push(RawEvent {
                        event_type: 2,
                        code: code.0,
                        value,
                    });
                }
            }
            "kwin" => {
                action(e["action"].as_str().unwrap_or(""));
            }
            "grab" => {
                // Output::write completes its SYN_REPORT before returning.
                if !keys.is_empty() {
                    write(false, &keys)?;
                    keys.clear();
                }
                if !mouse.is_empty() {
                    write(true, &mouse)?;
                    mouse.clear();
                }
                grab(enabled && e["value"] == true)?;
            }
            _ => {}
        }
    }
    if !keys.is_empty() {
        write(false, &keys)?;
    }
    if !mouse.is_empty() {
        write(true, &mouse)?;
    }
    Ok(())
}

fn socket_is_stale(path: &std::path::Path) -> bool {
    UnixStream::connect(path).is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
}
fn bind_private(path: &std::path::Path) -> io::Result<UnixListener> {
    // Called before this process starts any threads. Restore the inherited mask afterwards.
    let mask = unsafe { libc::umask(0o177) };
    let result = UnixListener::bind(path);
    unsafe {
        libc::umask(mask);
    }
    result
}
struct SocketGuard(PathBuf);
impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn run(path: PathBuf, config: Config) -> io::Result<()> {
    let sock = socket();
    // Hold a stable sidecar lock for the entire socket lifetime (never unlink the lock inode).
    use std::os::fd::AsRawFd;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(sock.with_extension("sock.lock"))?;
    // SAFETY: lock owns this descriptor until run returns.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "daemon start already owned",
        ));
    }
    // Never unlink a listening instance, and never unlink a non-socket path.
    if let Ok(meta) = fs::symlink_metadata(&sock) {
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() || !socket_is_stale(&sock) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "socket path already in use",
            ));
        }
        fs::remove_file(&sock)?;
    }
    let listener = bind_private(&sock)?;
    let _socket_guard = SocketGuard(sock.clone());
    fs::set_permissions(sock, fs::Permissions::from_mode(0o600))?;
    let (tx, rx) = mpsc::channel();
    let control_tx = tx.clone();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            let mut line = String::new();
            use std::io::Read;
            if BufReader::new(&stream)
                .take(65536)
                .read_line(&mut line)
                .is_err()
            {
                continue;
            }
            let result = if let Ok(v) = serde_json::from_str(&line) {
                let (reply, rx) = mpsc::channel();
                if control_tx.send(Message::Control(v, reply)).is_err() {
                    break;
                }
                rx.recv()
                    .unwrap_or(json!({"exit_code":1,"error":"daemon stopped"}))
            } else {
                json!({"exit_code":1,"error":"invalid JSON request"})
            };
            let _ = writeln!(stream, "{result}");
        }
    });
    let keyboard = Output::keyboard()?;
    let mouse = Output::mouse()?;
    let (actions, action_rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let kwin = KWin::connect().ok();
        for action in action_rx {
            if let Some(path) = std::env::var_os("PADMAP_KWIN_DRY_RUN") {
                if let Ok(mut file) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(path)
                {
                    let _ = writeln!(
                        file,
                        "{}",
                        json!({"destination":"org.kde.kglobalaccel","path":"/component/kwin","interface":"org.kde.kglobalaccel.Component","method":"invokeShortcut","args":[action]})
                    );
                }
            } else if let Some(k) = &kwin {
                let _ = k.invoke_shortcut(&action);
            }
        }
    });
    let flat_tx = tx.clone();
    thread::spawn(move || {
        let name = format!(
            "{} mouse",
            std::env::var("PADMAP_OUTPUT_PREFIX").unwrap_or_else(|_| "padmap".into())
        );
        let end = Instant::now() + Duration::from_secs(3);
        let mut flat = false;
        if let Ok(k) = KWin::connect() {
            while Instant::now() < end {
                if let Ok(p) = k.device(&name)
                    && k.set_flat(&p, true).is_ok()
                {
                    flat = true;
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = flat_tx.send(Message::Flat(flat));
    });
    let window_tx = tx.clone();
    thread::spawn(move || {
        window::run_reconnecting(move |u| match u {
            window::Update::Global { .. } => {
                let _ = window_tx.send(Message::WindowSource(true));
            }
            window::Update::Active(app) => {
                let _ = window_tx.send(Message::App(app));
            }
            window::Update::Unavailable => {
                let _ = window_tx.send(Message::WindowSource(false));
            }
            _ => {}
        });
    });
    let mut outputs = Outputs {
        keyboard,
        mouse,
        actions,
    };
    let mut engine = Engine::new(config);
    let mut device_specs = specs(engine.config());
    let mut watcher = Watcher::new(device_specs.iter().map(|(_, s)| s.clone()).collect())?;
    let mut devices = BTreeMap::<PathBuf, Device>::new();
    let mut enabled = true;
    let mut mouse_flat = false;
    let mut active_app = None;
    let mut app_delay = AppDelay::default();
    let mut window_source = "none";
    let mut config_hash = hash(engine.config());
    let mut loaded_at = now();
    let mut last_error = Value::Null;
    let start = Instant::now();
    let mut next_tick = Instant::now();
    let mut next_scan = Instant::now();
    loop {
        let t = start.elapsed().as_secs_f64() * 1000.0;
        if app_delay.due(Instant::now()) {
            active_app = None;
            outputs.emit(engine.set_app(None, t), &mut devices, enabled)?;
        }
        if Instant::now() >= next_scan {
            let _ = watcher.poll()?;
            let present = devices::list()?;
            let lost: Vec<_> = devices
                .keys()
                .filter(|n| !present.iter().any(|d| &d.node == *n))
                .cloned()
                .collect();
            if !lost.is_empty() {
                outputs.emit(engine.release_all(t), &mut devices, enabled)?;
                for n in lost {
                    devices.remove(&n);
                }
            }
            for info in present {
                if devices.contains_key(&info.node) {
                    continue;
                }
                if let Some((id, spec)) = device_specs.iter().find(|(_, s)| s.matches(&info))
                    && let Ok(d) = Device::open(
                        id.clone(),
                        info.clone(),
                        spec,
                        tx.clone(),
                        enabled && !engine.is_passthrough(),
                    )
                {
                    devices.insert(info.node, d);
                }
            }
            next_scan = Instant::now() + Duration::from_secs(1);
        }
        let period = Duration::from_secs_f64(1.0 / engine.config().tick_hz());
        let ticking = enabled && engine.needs_tick();
        if !ticking {
            engine.resume_clock(t);
            next_tick = Instant::now() + period;
        }
        if ticking && Instant::now() >= next_tick {
            if enabled {
                outputs.emit(engine.tick(t), &mut devices, enabled)?;
            }
            next_tick += period;
            if next_tick < Instant::now() {
                next_tick = Instant::now() + period;
            }
        }
        let deadline = if ticking {
            next_tick.min(next_scan)
        } else {
            next_scan
        };
        let deadline = app_delay.deadline.map_or(deadline, |d| d.min(deadline));
        let message = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        let t = start.elapsed().as_secs_f64() * 1000.0;
        match message {
            Message::Flat(v) => mouse_flat = v,
            Message::WindowSource(v) => {
                window_source = if v { "kwin-wayland" } else { "none" };
                if !v {
                    app_delay.deadline = None;
                    active_app = None;
                    outputs.emit(engine.set_app(None, t), &mut devices, enabled)?;
                }
            }
            Message::App(app) => {
                if let Some(app) = app_delay.update(app, Instant::now()) {
                    active_app = app;
                    outputs.emit(
                        engine.set_app(active_app.as_deref(), t),
                        &mut devices,
                        enabled,
                    )?;
                }
            }
            Message::Lost(node, epoch) => {
                if devices
                    .get(&node)
                    .is_some_and(|d| current_epoch(epoch, d.epoch))
                {
                    outputs.emit(engine.release_all(t), &mut devices, enabled)?;
                    devices.remove(&node);
                }
            }
            Message::Events(node, epoch, events) => {
                let mut out = vec![];
                if let Some(d) = devices.get_mut(&node)
                    && enabled
                    && d.grabbed
                    && current_epoch(epoch, d.epoch)
                {
                    let keys = engine.config().0["devices"][&d.id]["kind"] == "keys";
                    for e in events {
                        for input in d.translate(e, keys) {
                            out.extend(engine.input(&d.id, input, t));
                        }
                    }
                }
                outputs.emit(out, &mut devices, enabled)?;
            }
            Message::Control(v, reply) => {
                let mut response = None;
                let mut stop = false;
                let valid = v
                    .as_object()
                    .is_some_and(|o| o.len() == 1 && o.contains_key("command"));
                match if valid {
                    v["command"].as_str().unwrap_or("")
                } else {
                    ""
                } {
                    "status" => {}
                    "stop" => {
                        outputs.emit(engine.release_all(t), &mut devices, enabled)?;
                        devices.clear();
                        stop = true;
                    }
                    "enable" | "disable" => {
                        outputs.emit(engine.release_all(t), &mut devices, enabled)?;
                        enabled = v["command"] == "enable";
                        for d in devices.values_mut() {
                            d.grab(enabled && !engine.is_passthrough())?;
                        }
                    }
                    "reload" => match fs::read_to_string(&path) {
                        Ok(text) => match padmap_core::parse(&text) {
                            Ok(c) => {
                                outputs.emit(engine.replace_config(c, t), &mut devices, enabled)?;
                                devices.clear();
                                device_specs = specs(engine.config());
                                watcher = Watcher::new(
                                    device_specs.iter().map(|(_, s)| s.clone()).collect(),
                                )?;
                                config_hash = hash(engine.config());
                                loaded_at = now();
                                last_error = Value::Null;
                                next_scan = Instant::now();
                            }
                            Err(errors) => {
                                last_error = json!({"errors":errors});
                                response = Some(json!({"ok":false,"exit_code":2,"errors":errors}));
                            }
                        },
                        Err(e) => {
                            last_error = json!({"error":e.to_string()});
                            response =
                                Some(json!({"ok":false,"exit_code":1,"error":e.to_string()}));
                        }
                    },
                    _ => {
                        response = Some(
                            json!({"ok":false,"exit_code":1,"error":"unknown command or fields"}),
                        )
                    }
                }
                let status = || json!({"running":!stop,"pid":std::process::id(),"enabled":enabled,"config_path":path,"config_hash":config_hash,"loaded_at":loaded_at,"last_error":last_error,"window_source":window_source,"active_app":active_app,"active_layer":engine.active_layer(),"passthrough":engine.is_passthrough(),"mouse_flat":mouse_flat,"devices":devices.values().map(|d|json!({"id":d.id,"name":d.info.name,"node":d.info.node,"grabbed":d.grabbed})).collect::<Vec<_>>()});
                let _ = reply.send(response.unwrap_or_else(status));
                if stop {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod review_tests {
    use super::*;
    #[test]
    fn listening_socket_is_not_stale_before_accept_thread_starts() {
        let path = std::env::temp_dir().join(format!("padmap-review-{}.sock", std::process::id()));
        let _ = fs::remove_file(&path);
        let listener = bind_private(&path).unwrap();
        // A second starter must not remove this socket just because nobody answers status yet.
        assert!(!socket_is_stale(&path));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(listener);
        assert!(socket_is_stale(&path));
        fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod epoch_tests {
    use super::*;
    #[test]
    fn queued_events_cannot_cross_grab_or_reopen() {
        // Reader queued a press, control disable/enable executes before it is consumed.
        assert!(!current_epoch(1, 2));
        assert!(current_epoch(2, 2));
        // An ENODEV from an old reader cannot remove a new device on the same node.
        assert!(!current_epoch(2, 3));
    }
}

#[cfg(test)]
mod scaling_tests {
    use super::*;
    fn fake_device() -> Device {
        let (controls, _) = mpsc::channel();
        let (wake, _) = UnixStream::pair().unwrap();
        Device {
            epoch: 0,
            id: "pad".into(),
            info: DeviceInfo {
                node: PathBuf::new(),
                name: String::new(),
                phys: String::new(),
                vendor: 0,
                product: 0,
                virtual_device: true,
            },
            controls,
            wake,
            handle: None,
            grabbed: false,
            axes: [
                (0, evdev::AbsInfo::new(0, -32768, 32767, 0, 0, 0)),
                (2, evdev::AbsInfo::new(0, 0, 255, 0, 0, 0)),
            ]
            .into_iter()
            .collect(),
            values: BTreeMap::new(),
        }
    }
    #[test]
    fn xpad_absinfo_endpoints_rest_trigger_and_hat() {
        let mut d = fake_device();
        for (raw, expected) in [(-32768, -1.0), (-1, 0.0), (0, 0.0), (32767, 1.0)] {
            d.values.insert(0, raw);
            assert_eq!(d.scale(0, false), expected);
        }
        for (raw, expected) in [(0, 0.0), (128, 128.0 / 255.0), (255, 1.0)] {
            d.values.insert(2, raw);
            assert_eq!(d.scale(2, true), expected);
        }
        for code in [16, 17] {
            for value in [-1, 0, 1] {
                let inputs = d.translate(
                    RawEvent {
                        event_type: 3,
                        code,
                        value,
                    },
                    false,
                );
                assert_eq!(inputs[0].value, f64::from(value < 0));
                assert_eq!(inputs[1].value, f64::from(value > 0));
            }
        }
    }
}

#[cfg(test)]
mod output_order_tests {
    use super::*;
    #[test]
    fn passthrough_writes_releases_before_ungrab() {
        use std::{cell::RefCell, rc::Rc};
        for fail_ungrab in [false, true] {
            let calls = Rc::new(RefCell::new(Vec::new()));
            let sink = calls.clone();
            let controller = calls.clone();
            let events = [
                json!({"type":"key","code":"KEY_W","value":0}),
                json!({"type":"button","code":"BTN_LEFT","value":0}),
                json!({"type":"grab","value":false}),
            ]
            .into_iter()
            .map(|event| padmap_core::Output { t_ms: 0.0, event })
            .collect();
            let result = emit_events(
                events,
                true,
                move |mouse, batch| {
                    assert_eq!(batch.len(), 1);
                    assert_eq!(batch[0].value, 0);
                    let mut calls = sink.borrow_mut();
                    calls.push(if mouse {
                        "mouse release"
                    } else {
                        "key release"
                    });
                    // Output::write emits SYN_REPORT before returning (covered by L2).
                    calls.push("SYN_REPORT");
                    Ok(())
                },
                move |on| {
                    assert!(!on);
                    controller.borrow_mut().push("ungrab");
                    if fail_ungrab {
                        Err(io::Error::other("fake ungrab failure"))
                    } else {
                        Ok(())
                    }
                },
                |_| {},
            );
            assert_eq!(result.is_err(), fail_ungrab);
            assert_eq!(
                *calls.borrow(),
                [
                    "key release",
                    "SYN_REPORT",
                    "mouse release",
                    "SYN_REPORT",
                    "ungrab"
                ]
            );
        }
    }
}

#[cfg(test)]
mod app_delay_tests {
    use super::*;
    #[test]
    fn absent_app_waits_50ms_and_replacement_is_immediate() {
        let mut delay = AppDelay::default();
        let now = Instant::now();
        let mut engine =
            Engine::new(padmap_core::parse(include_str!("../tests/fixtures/engine.yaml")).unwrap());
        assert_eq!(
            delay.update(Some("game".into()), now),
            Some(Some("game".into()))
        );
        engine.set_app(Some("game"), 0.0);
        assert!(engine.is_passthrough());
        assert_eq!(
            delay.update(None, now),
            None,
            "transient None must not reach engine"
        );
        assert!(!delay.due(now + Duration::from_millis(49)));
        let app = delay
            .update(Some("game".into()), now + Duration::from_millis(49))
            .unwrap();
        assert!(engine.set_app(app.as_deref(), 49.0).is_empty());
        assert!(!delay.due(now + Duration::from_millis(50)));
        assert!(engine.is_passthrough());
        assert_eq!(delay.update(None, now + Duration::from_millis(100)), None);
        assert!(!delay.due(now + Duration::from_millis(149)));
        assert!(delay.due(now + Duration::from_millis(150)));
        let events = engine.set_app(None, 150.0);
        assert!(
            events
                .iter()
                .any(|e| e.event == json!({"type":"grab", "value":true}))
        );
        assert_eq!(engine.active_layer(), "base");
        assert!(!delay.due(now + Duration::from_secs(1)));
    }
}
