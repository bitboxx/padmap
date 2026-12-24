#![cfg(target_os = "linux")]
//! Explicit opt-in; opens only nodes returned by the uinput devices created here.
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, InputEvent, KeyCode, RelativeAxisCode, UinputAbsSetup,
    uinput::VirtualDevice,
};
use padmap_linux::{
    devices::{self, DeviceSpec, Hotplug, RawEvent, Reader, Watcher},
    kwin::KWin,
    output::Output,
};
use std::{
    thread,
    time::{Duration, Instant},
};
fn wait<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "two second deadline");
        thread::sleep(Duration::from_millis(20));
    }
}
fn pad() -> VirtualDevice {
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
        .name("padmap-test pad")
        .with_keys(&keys)
        .unwrap();
    for (axis, min, max) in [
        (AbsoluteAxisCode::ABS_X, -32768, 32767),
        (AbsoluteAxisCode::ABS_Y, -32768, 32767),
        (AbsoluteAxisCode::ABS_RX, -32768, 32767),
        (AbsoluteAxisCode::ABS_RY, -32768, 32767),
        (AbsoluteAxisCode::ABS_Z, 0, 255),
        (AbsoluteAxisCode::ABS_RZ, 0, 255),
        (AbsoluteAxisCode::ABS_HAT0X, -1, 1),
        (AbsoluteAxisCode::ABS_HAT0Y, -1, 1),
    ] {
        b = b
            .with_absolute_axis(&UinputAbsSetup::new(
                axis,
                AbsInfo::new(0, min, max, 0, 0, 0),
            ))
            .unwrap();
    }
    b.build().unwrap()
}
#[test]
fn virtual_input_grab_hotplug() {
    if std::env::var_os("PADMAP_GPD_TEST").is_none() {
        return;
    }
    let spec = DeviceSpec {
        name: "padmap-test pad".into(),
        virtual_device: true,
        ..Default::default()
    };
    let mut watcher = Watcher::new(vec![spec.clone()]).unwrap();
    let mut pad = pad();
    let node = pad
        .enumerate_dev_nodes_blocking()
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let info = wait(|| {
        devices::list()
            .unwrap()
            .into_iter()
            .find(|d| d.node == node)
    });
    assert!(spec.matches(&info));
    assert!(
        !DeviceSpec {
            virtual_device: false,
            ..spec.clone()
        }
        .matches(&info)
    );
    assert!(
        Reader::open(
            &info,
            &DeviceSpec {
                virtual_device: false,
                ..spec.clone()
            }
        )
        .is_err()
    );
    wait(|| {
        watcher
            .poll()
            .unwrap()
            .into_iter()
            .find(|e| matches!(e, Hotplug::Added(_)))
    });
    let mut reader = Reader::open(&info, &spec).unwrap();
    let mut second = evdev::Device::open(&node).unwrap();
    second.set_nonblocking(true).unwrap();
    reader.grab().unwrap();
    pad.emit(&[InputEvent::new(1, KeyCode::BTN_SOUTH.0, 1)])
        .unwrap();
    assert!(
        reader
            .read()
            .unwrap()
            .iter()
            .any(|e| e.code == KeyCode::BTN_SOUTH.0 && e.value == 1)
    );
    thread::sleep(Duration::from_millis(30));
    match second.fetch_events() {
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock),
        Ok(e) => assert_eq!(e.count(), 0),
    }
    reader.ungrab().unwrap();
    pad.emit(&[InputEvent::new(1, KeyCode::BTN_SOUTH.0, 0)])
        .unwrap();
    wait(|| {
        second
            .fetch_events()
            .ok()
            .and_then(|mut es| es.find(|e| e.code() == KeyCode::BTN_SOUTH.0 && e.value() == 0))
    });
    drop(pad);
    wait(|| {
        watcher
            .poll()
            .unwrap()
            .into_iter()
            .find(|e| matches!(e, Hotplug::Removed(_)))
    });
    let error = reader.read().unwrap_err();
    assert_eq!(error.raw_os_error(), Some(19));
    let _pad = pad_create_again();
    wait(|| {
        watcher
            .poll()
            .unwrap()
            .into_iter()
            .find(|e| matches!(e, Hotplug::Added(_)))
    });
}
fn pad_create_again() -> VirtualDevice {
    pad()
}
struct Disabled<'a> {
    kwin: &'a KWin,
    path: String,
    enabled: bool,
}
impl<'a> Disabled<'a> {
    fn new(kwin: &'a KWin, name: &str) -> Self {
        let path = wait(|| kwin.device(name).ok());
        let enabled = kwin.enabled(&path).unwrap();
        let guard = Self {
            kwin,
            path,
            enabled,
        };
        guard.kwin.set_enabled(&guard.path, false).unwrap();
        assert!(!guard.kwin.enabled(&guard.path).unwrap());
        guard
    }
}
impl Drop for Disabled<'_> {
    fn drop(&mut self) {
        self.kwin
            .set_enabled(&self.path, self.enabled)
            .expect("restore KWin enabled");
    }
}
#[test]
fn outputs_kwin_and_wheels() {
    if std::env::var_os("PADMAP_GPD_TEST").is_none() {
        return;
    }
    let kwin = KWin::connect().unwrap();
    assert!(
        kwin.shortcut_names()
            .unwrap()
            .iter()
            .any(|s| s == "Window Close")
    );
    let mut keyboard = Output::keyboard().unwrap();
    let mut mouse = Output::mouse().unwrap();
    let _keyboard_guard = Disabled::new(&kwin, "padmap keyboard");
    let mouse_guard = Disabled::new(&kwin, "padmap mouse");
    let old_flat = kwin.flat(&mouse_guard.path).unwrap();
    kwin.set_flat(&mouse_guard.path, true).unwrap();
    assert!(kwin.flat(&mouse_guard.path).unwrap());
    let knode = keyboard.nodes().unwrap().remove(0);
    let mnode = mouse.nodes().unwrap().remove(0);
    let k = evdev::Device::open(knode).unwrap();
    assert_eq!(k.name(), Some("padmap keyboard"));
    for code in 1..=0x2ff {
        assert!(k.supported_keys().unwrap().contains(KeyCode(code)));
    }
    let mut m = evdev::Device::open(mnode).unwrap();
    assert_eq!(m.name(), Some("padmap mouse"));
    for code in [
        RelativeAxisCode::REL_X,
        RelativeAxisCode::REL_Y,
        RelativeAxisCode::REL_WHEEL,
        RelativeAxisCode::REL_HWHEEL,
        RelativeAxisCode::REL_WHEEL_HI_RES,
        RelativeAxisCode::REL_HWHEEL_HI_RES,
    ] {
        assert!(m.supported_relative_axes().unwrap().contains(code));
    }
    for code in [
        KeyCode::BTN_LEFT,
        KeyCode::BTN_RIGHT,
        KeyCode::BTN_MIDDLE,
        KeyCode::BTN_SIDE,
        KeyCode::BTN_EXTRA,
    ] {
        assert!(m.supported_keys().unwrap().contains(code));
    }
    m.set_nonblocking(true).unwrap();
    let events = [
        RawEvent {
            event_type: 2,
            code: 8,
            value: 1,
        },
        RawEvent {
            event_type: 2,
            code: 6,
            value: -1,
        },
        RawEvent {
            event_type: 2,
            code: 11,
            value: 120,
        },
        RawEvent {
            event_type: 2,
            code: 12,
            value: -120,
        },
    ];
    mouse.write(&events).unwrap();
    let received = wait(|| m.fetch_events().ok().map(|es| es.collect::<Vec<_>>()));
    for e in events {
        assert!(received.iter().any(|r| r.event_type().0 == e.event_type
            && r.code() == e.code
            && r.value() == e.value));
    }
    assert_eq!(
        received
            .iter()
            .filter(|e| e.event_type().0 == 0 && e.code() == 0)
            .count(),
        1
    );
    kwin.set_flat(&mouse_guard.path, old_flat).unwrap();
}
#[test]
fn window_snapshot() {
    if std::env::var_os("PADMAP_GPD_TEST").is_none() {
        return;
    }
    use padmap_linux::window::{self, Update};
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = window::run(move |u| {
            let _ = tx.send(u);
        });
    });
    let mut windows = std::collections::BTreeMap::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if let Ok(Update::Window { id, app_id, active }) =
            rx.recv_timeout(Duration::from_millis(100))
        {
            windows.insert(id, (app_id, active));
        }
    }
    assert!(!windows.is_empty());
    assert_eq!(windows.values().filter(|(_, active)| *active).count(), 1);
    let client = window::WindowClient::spawn().unwrap();
    assert_eq!(client.source(), "kwin-wayland");
    assert!(
        client
            .changes
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_some()
    );
}
