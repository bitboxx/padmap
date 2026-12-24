//! Enumeration never opens an input node.
use std::{fs, io, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub node: PathBuf,
    pub name: String,
    pub phys: String,
    pub vendor: u16,
    pub product: u16,
    pub virtual_device: bool,
}
#[derive(Clone, Debug, Default)]
pub struct DeviceSpec {
    pub name: String,
    pub phys: Option<String>,
    pub vendor: Option<u16>,
    pub product: Option<u16>,
    pub virtual_device: bool,
}
impl DeviceSpec {
    pub fn matches(&self, d: &DeviceInfo) -> bool {
        self.name == d.name
            && self.virtual_device == d.virtual_device
            && self.vendor.is_none_or(|v| v == d.vendor)
            && self.product.is_none_or(|v| v == d.product)
            && self
                .phys
                .as_ref()
                .is_none_or(|p| glob::Pattern::new(p).is_ok_and(|p| p.matches(&d.phys)))
    }
}
pub fn list() -> io::Result<Vec<DeviceInfo>> {
    let mut devices = Vec::new();
    for entry in fs::read_dir("/sys/class/input")? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("event") {
            continue;
        }
        let path = entry.path();
        let Ok(real) = path.canonicalize() else {
            continue;
        };
        let path = path.join("device");
        let text = |file: &str| {
            fs::read_to_string(path.join(file)).map(|s| s.trim_end_matches('\n').to_owned())
        };
        let hex = |file: &str| {
            text(file)
                .ok()
                .and_then(|s| u16::from_str_radix(&s, 16).ok())
                .unwrap_or(0)
        };
        let Ok(device_name) = text("name") else {
            continue;
        };
        devices.push(DeviceInfo {
            node: PathBuf::from("/dev/input").join(name),
            name: device_name,
            phys: text("phys").unwrap_or_default(),
            vendor: hex("id/vendor"),
            product: hex("id/product"),
            virtual_device: real.starts_with("/sys/devices/virtual"),
        });
    }
    devices.sort_by(|a, b| a.node.cmp(&b.node));
    Ok(devices)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawEvent {
    pub event_type: u16,
    pub code: u16,
    pub value: i32,
}
pub struct Reader {
    device: evdev::Device,
}
impl Reader {
    /// Rejects unmatched metadata before opening; callers must use freshly enumerated metadata.
    pub fn open(info: &DeviceInfo, spec: &DeviceSpec) -> io::Result<Self> {
        if !spec.matches(info) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "device does not match",
            ));
        }
        let device = evdev::Device::open(&info.node)?;
        if device.name() != Some(info.name.as_str())
            || device.physical_path().unwrap_or_default() != info.phys
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "device changed during open",
            ));
        }
        Ok(Self { device })
    }
    /// Descriptor for blocking readiness waits; the reader retains ownership.
    pub fn raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.device.as_raw_fd()
    }
    /// Nonblocking readers service control commands even while idle.
    pub fn set_nonblocking(&self, value: bool) -> io::Result<()> {
        self.device.set_nonblocking(value)
    }
    pub fn abs_info(&self) -> io::Result<Vec<(u16, evdev::AbsInfo)>> {
        Ok(self
            .device
            .get_abs_state()?
            .into_iter()
            .enumerate()
            .map(|(code, info)| {
                (
                    code as u16,
                    evdev::AbsInfo::new(
                        info.value,
                        info.minimum,
                        info.maximum,
                        info.fuzz,
                        info.flat,
                        info.resolution,
                    ),
                )
            })
            .collect())
    }
    pub fn grab(&mut self) -> io::Result<()> {
        self.device.grab()
    }
    pub fn ungrab(&mut self) -> io::Result<()> {
        self.device.ungrab()
    }
    /// Blocking; ENODEV (raw_os_error 19) means the input device was lost.
    pub fn read(&mut self) -> io::Result<Vec<RawEvent>> {
        Ok(self
            .device
            .fetch_events()?
            .map(|e| RawEvent {
                event_type: e.event_type().0,
                code: e.code(),
                value: e.value(),
            })
            .collect())
    }
}
#[derive(Clone, Debug)]
pub enum Hotplug {
    Added(DeviceInfo),
    Removed(DeviceInfo),
}
pub struct Watcher {
    inotify: inotify::Inotify,
    specs: Vec<DeviceSpec>,
    known: Vec<DeviceInfo>,
}
impl Watcher {
    pub fn new(specs: Vec<DeviceSpec>) -> io::Result<Self> {
        let inotify = inotify::Inotify::init()?;
        inotify.watches().add(
            "/dev/input",
            inotify::WatchMask::CREATE
                | inotify::WatchMask::DELETE
                | inotify::WatchMask::ATTRIB
                | inotify::WatchMask::MOVED_TO
                | inotify::WatchMask::MOVED_FROM,
        )?;
        let known = list()?
            .into_iter()
            .filter(|d| specs.iter().any(|s| s.matches(d)))
            .collect();
        Ok(Self {
            inotify,
            specs,
            known,
        })
    }
    /// Nonblocking drain and reconciliation; call at least once per second.
    pub fn poll(&mut self) -> io::Result<Vec<Hotplug>> {
        let mut buffer = [0; 4096];
        match self.inotify.read_events(&mut buffer) {
            Ok(events) => for _ in events {},
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        let now: Vec<_> = list()?
            .into_iter()
            .filter(|d| self.specs.iter().any(|s| s.matches(d)))
            .collect();
        let mut changes = Vec::new();
        for d in &self.known {
            if !now.contains(d) {
                changes.push(Hotplug::Removed(d.clone()));
            }
        }
        for d in &now {
            if !self.known.contains(d) {
                changes.push(Hotplug::Added(d.clone()));
            }
        }
        self.known = now;
        Ok(changes)
    }
}
