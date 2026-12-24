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
/// Runs until the compositor disconnects. The callback never receives titles.
pub fn run(emit: impl FnMut(Update) + Send + 'static) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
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
