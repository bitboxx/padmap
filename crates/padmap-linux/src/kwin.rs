use zbus::blocking::{Connection, Proxy};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub struct KWin {
    connection: Connection,
}
impl KWin {
    pub fn connect() -> Result<Self> {
        Ok(Self {
            connection: Connection::session()?,
        })
    }
    fn shortcuts(&self) -> Result<Proxy<'_>> {
        Ok(Proxy::new(
            &self.connection,
            "org.kde.kglobalaccel",
            "/component/kwin",
            "org.kde.kglobalaccel.Component",
        )?)
    }
    pub fn shortcut_names(&self) -> Result<Vec<String>> {
        Ok(self.shortcuts()?.call("shortcutNames", &())?)
    }
    pub fn invoke_shortcut(&self, name: &str) -> Result<()> {
        Ok(self.shortcuts()?.call("invokeShortcut", &(name,))?)
    }
    pub fn device(&self, name: &str) -> Result<String> {
        let root = Proxy::new(
            &self.connection,
            "org.kde.KWin",
            "/org/kde/KWin/InputDevice",
            "org.freedesktop.DBus.Introspectable",
        )?;
        let xml: String = root.call("Introspect", &())?;
        for part in xml.split("<node name=\"").skip(1) {
            let Some(id) = part.split('"').next() else {
                continue;
            };
            let path = format!("/org/kde/KWin/InputDevice/{id}");
            if self.input(&path)?.get_property::<String>("name")? == name {
                return Ok(path);
            }
        }
        Err(format!("KWin input device not found: {name}").into())
    }
    fn input<'a>(&'a self, path: &'a str) -> Result<Proxy<'a>> {
        Ok(Proxy::new(
            &self.connection,
            "org.kde.KWin",
            path,
            "org.kde.KWin.InputDevice",
        )?)
    }
    pub fn enabled(&self, path: &str) -> Result<bool> {
        Ok(self.input(path)?.get_property("enabled")?)
    }
    pub fn set_enabled(&self, path: &str, value: bool) -> Result<()> {
        self.input(path)?.set_property("enabled", value)?;
        if self.enabled(path)? != value {
            return Err("enabled readback mismatch".into());
        }
        Ok(())
    }
    pub fn flat(&self, path: &str) -> Result<bool> {
        Ok(self
            .input(path)?
            .get_property("pointerAccelerationProfileFlat")?)
    }
    pub fn set_flat(&self, path: &str, value: bool) -> Result<()> {
        self.input(path)?
            .set_property("pointerAccelerationProfileFlat", value)?;
        if self.flat(path)? != value {
            return Err("flat profile readback mismatch".into());
        }
        Ok(())
    }
}
