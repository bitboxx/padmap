//! KWin window metadata. Titles are deliberately ignored.
use std::collections::BTreeMap;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, protocol::wl_registry};
use wayland_protocols_plasma::plasma_window_management::client::{
    org_kde_plasma_window as win, org_kde_plasma_window_management as wm,
};

#[derive(Clone, Debug)]
pub enum Update {
    Global {
        version: u32,
    },
    Window {
        id: String,
        app_id: String,
        active: bool,
    },
    Active(Option<String>),
    Unavailable,
}
#[derive(Default)]
struct Window {
    app_id: String,
    active: bool,
    ready: bool,
}
struct State {
    windows: BTreeMap<String, Window>,
    active: Option<String>,
    emit: Box<dyn FnMut(Update) + Send>,
    found: bool,
    global: Option<u32>,
}
impl State {
    fn changed(&mut self, id: &str) {
        let w = &self.windows[id];
        if !w.ready {
            return;
        }
        (self.emit)(Update::Window {
            id: id.into(),
            app_id: w.app_id.clone(),
            active: w.active,
        });
        let active = self
            .windows
            .values()
            .find(|w| w.ready && w.active)
            .map(|w| w.app_id.clone());
        if active != self.active {
            self.active = active.clone();
            (self.emit)(Update::Active(active));
        }
    }
}
impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        s.registry_event(event, |name, version| {
            registry.bind::<wm::OrgKdePlasmaWindowManagement, _, _>(name, version, qh, name);
        });
    }
}
impl State {
    fn registry_event(&mut self, event: wl_registry::Event, mut bind: impl FnMut(u32, u32)) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            if self.global == Some(name) {
                self.global = None;
                self.found = false;
                self.windows.clear();
                self.active = None;
                (self.emit)(Update::Unavailable);
                (self.emit)(Update::Active(None));
            }
            return;
        }
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "org_kde_plasma_window_management"
            && self.global.is_none()
        {
            let version = version.min(18);
            bind(name, version);
            self.global = Some(name);
            self.found = true;
            (self.emit)(Update::Global { version });
        }
    }
}

impl Dispatch<wm::OrgKdePlasmaWindowManagement, u32> for State {
    fn event(
        s: &mut Self,
        proxy: &wm::OrgKdePlasmaWindowManagement,
        event: wm::Event,
        name: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if s.global != Some(*name) {
            return;
        }
        let id = match event {
            wm::Event::WindowWithUuid { uuid, .. } => {
                proxy.get_window_by_uuid(uuid.clone(), qh, uuid.clone());
                uuid
            }
            wm::Event::Window { id } if proxy.version() < 13 => {
                let key = id.to_string();
                proxy.get_window(id, qh, key.clone());
                key
            }
            _ => return,
        };
        s.windows.entry(id).or_default();
    }
}
impl Dispatch<win::OrgKdePlasmaWindow, String> for State {
    fn event(
        s: &mut Self,
        proxy: &win::OrgKdePlasmaWindow,
        event: win::Event,
        id: &String,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(w) = s.windows.get_mut(id) else {
            return;
        };
        match event {
            win::Event::AppIdChanged { app_id } => w.app_id = app_id,
            win::Event::StateChanged { flags } => w.active = flags & 1 != 0,
            win::Event::InitialState => w.ready = true,
            win::Event::Unmapped => {
                s.windows.remove(id);
                proxy.destroy();
                let active = s
                    .windows
                    .values()
                    .find(|w| w.ready && w.active)
                    .map(|w| w.app_id.clone());
                if active != s.active {
                    s.active = active.clone();
                    (s.emit)(Update::Active(active));
                }
                return;
            }
            _ => return,
        }
        s.changed(id);
    }
}
/// Active-app stream owned by a dedicated Wayland thread.
pub struct WindowClient {
    pub changes: std::sync::mpsc::Receiver<Option<String>>,
}
impl WindowClient {
    pub fn spawn() -> std::io::Result<Self> {
        let (tx, changes) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("padmap-window".into())
            .spawn(move || {
                run_reconnecting(move |update| {
                    if let Update::Active(app) = update {
                        let _ = tx.send(app);
                    }
                });
            })?;
        Ok(Self { changes })
    }
    pub fn source(&self) -> &'static str {
        "kwin-wayland"
    }
}
fn supervise(
    mut session: impl FnMut() -> bool,
    mut wait: impl FnMut(),
    mut emit: impl FnMut(Update),
) {
    while session() {
        emit(Update::Unavailable);
        emit(Update::Active(None));
        wait();
    }
}
/// Retry disconnected sessions without busy-looping or retaining stale application state.
pub fn run_reconnecting(emit: impl FnMut(Update) + Send + 'static) {
    use std::sync::{Arc, Mutex};
    let emit = Arc::new(Mutex::new(emit));
    let session_emit = emit.clone();
    supervise(
        move || {
            let callback = session_emit.clone();
            let _ = run(move |u| (callback.lock().unwrap())(u));
            true
        },
        || std::thread::sleep(std::time::Duration::from_secs(1)),
        move |u| (emit.lock().unwrap())(u),
    );
}
/// Runs until the compositor disconnects. The callback never receives titles.
pub fn run(emit: impl FnMut(Update) + Send + 'static) -> Result<(), Box<dyn std::error::Error>> {
    let conn = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Connection::connect_to_env()?
    } else {
        let runtime = std::path::PathBuf::from(
            std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?,
        );
        use std::os::unix::fs::FileTypeExt;
        let mut sockets = std::fs::read_dir(runtime)?
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name().to_string_lossy().starts_with("wayland-")
                    && e.file_type().is_ok_and(|t| t.is_socket())
            })
            .map(|e| e.path())
            .collect::<Vec<_>>();
        sockets.sort();
        let path = sockets.first().ok_or("no Wayland socket found")?;
        Connection::from_socket(std::os::unix::net::UnixStream::connect(path)?)?
    };
    let mut queue = conn.new_event_queue();
    conn.display().get_registry(&queue.handle(), ());
    let mut state = State {
        windows: BTreeMap::new(),
        active: None,
        emit: Box::new(emit),
        found: false,
        global: None,
    };
    queue.roundtrip(&mut state)?;
    if !state.found {
        return Err("window management global unavailable".into());
    }
    loop {
        queue.blocking_dispatch(&mut state)?;
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    #[test]
    fn lost_session_clears_source_and_retries_with_backoff() {
        let mut attempts = 0;
        let mut waits = 0;
        let mut updates = Vec::new();
        supervise(
            || {
                attempts += 1;
                attempts < 3
            },
            || waits += 1,
            |u| updates.push(u),
        );
        assert_eq!(attempts, 3);
        assert_eq!(waits, 2);
        assert_eq!(updates.len(), 4);
        assert!(matches!(updates[0], Update::Unavailable));
        assert!(matches!(updates[1], Update::Active(None)));
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;
    #[test]
    fn registry_removal_clears_window_source() {
        use std::sync::{Arc, Mutex};
        let updates = Arc::new(Mutex::new(Vec::new()));
        let sink = updates.clone();
        let mut state = State {
            windows: BTreeMap::new(),
            active: None,
            found: false,
            global: None,
            emit: Box::new(move |u| sink.lock().unwrap().push(u)),
        };
        let mut binds = Vec::new();
        let global = |name| wl_registry::Event::Global {
            name,
            interface: "org_kde_plasma_window_management".into(),
            version: 99,
        };
        state.registry_event(global(7), |n, v| binds.push((n, v)));
        state.windows.insert(
            "fake".into(),
            Window {
                app_id: "game".into(),
                active: true,
                ready: true,
            },
        );
        state.changed("fake");
        state.registry_event(wl_registry::Event::GlobalRemove { name: 8 }, |_, _| {
            panic!("unexpected bind")
        });
        assert_eq!(state.active.as_deref(), Some("game"));
        state.registry_event(wl_registry::Event::GlobalRemove { name: 7 }, |_, _| {
            panic!("unexpected bind")
        });
        assert!(!state.found, "removed global must clear the source");
        assert!(state.windows.is_empty());
        assert!(state.active.is_none());
        {
            let updates = updates.lock().unwrap();
            assert!(matches!(updates[updates.len() - 2], Update::Unavailable));
            assert!(matches!(updates.last(), Some(Update::Active(None))));
        }
        state.registry_event(global(9), |n, v| binds.push((n, v)));
        assert!(state.found);
        assert_eq!(binds, [(7, 18), (9, 18)]);
        assert!(matches!(
            updates.lock().unwrap().last(),
            Some(Update::Global { version: 18 })
        ));
    }
}
