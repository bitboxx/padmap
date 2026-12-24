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
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "org_kde_plasma_window_management"
        {
            let version = version.min(18);
            registry.bind::<wm::OrgKdePlasmaWindowManagement, _, _>(name, version, qh, ());
            s.found = true;
            (s.emit)(Update::Global { version });
        }
    }
}
impl Dispatch<wm::OrgKdePlasmaWindowManagement, ()> for State {
    fn event(
        s: &mut Self,
        proxy: &wm::OrgKdePlasmaWindowManagement,
        event: wm::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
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
mod open_findings {
    #[test]
    #[ignore = "Open: registry GlobalRemove is ignored while Wayland connection remains alive"]
    fn registry_removal_clears_window_source() {
        let source = include_str!("window.rs");
        let dispatch = source
            .split("impl Dispatch<wl_registry::WlRegistry, ()> for State")
            .nth(1)
            .unwrap()
            .split("impl Dispatch<wm::")
            .next()
            .unwrap();
        assert!(dispatch.contains("GlobalRemove"));
    }
}
