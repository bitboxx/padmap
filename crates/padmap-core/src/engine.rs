//! A virtual-clock engine: timestamps are milliseconds, with no I/O or clock reads.
use crate::{
    Config,
    config::key_code,
    curve::{number, rate},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
pub struct Input {
    pub input: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}
impl Input {
    pub fn button(name: impl Into<String>, value: f64) -> Self {
        Self {
            input: name.into(),
            value,
            x: 0.0,
            y: 0.0,
        }
    }
    pub fn stick(name: impl Into<String>, x: f64, y: f64) -> Self {
        Self {
            input: name.into(),
            value: 0.0,
            x,
            y,
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Output {
    pub t_ms: f64,
    #[serde(flatten)]
    pub event: Value,
}
fn output(t: f64, event: Value) -> Output {
    Output { t_ms: t, event }
}
#[derive(Default)]
struct Motion {
    x: f64,
    y: f64,
    sx: f64,
    sy: f64,
    vx: f64,
    vy: f64,
    edge_since: Option<f64>,
}
#[derive(Default)]
struct Held {
    codes: Vec<(String, String)>,
    layer: Option<String>,
}
pub struct Engine {
    config: Config,
    app: Option<String>,
    layer: String,
    mapping: Value,
    held: BTreeMap<String, Held>,
    counts: BTreeMap<(String, String), usize>,
    switches: Vec<(String, String, f64)>,
    motion: BTreeMap<String, Motion>,
    fractions: BTreeMap<String, f64>,
    wheel: BTreeMap<String, i64>,
    last_tick: f64,
}
impl Engine {
    pub fn new(config: Config) -> Self {
        let layer = config.layer_for_app(None);
        let mapping = config.resolve_layer(&layer);
        Self {
            config,
            app: None,
            layer,
            mapping,
            held: BTreeMap::new(),
            counts: BTreeMap::new(),
            switches: vec![],
            motion: BTreeMap::new(),
            fractions: BTreeMap::new(),
            wheel: BTreeMap::new(),
            last_tick: 0.0,
        }
    }
    pub fn is_passthrough(&self) -> bool {
        self.layer == "passthrough"
    }
    pub fn active_layer(&self) -> &str {
        &self.layer
    }
    pub fn config(&self) -> &Config {
        &self.config
    }
    pub fn release_all(&mut self, t: f64) -> Vec<Output> {
        self.switches.clear();
        let layer = self.config.layer_for_app(self.app.as_deref());
        self.change(layer, t)
    }
    fn release_outputs(&mut self, t: f64) -> Vec<Output> {
        let mut out = vec![];
        let held = std::mem::take(&mut self.held);
        for (_, h) in held {
            self.release(h, t, &mut out);
        }
        self.motion.clear();
        self.fractions.clear();
        self.wheel.clear();
        self.last_tick = t;
        out
    }
    fn change(&mut self, layer: String, t: f64) -> Vec<Output> {
        let was = self.is_passthrough();
        let mut out = self.release_outputs(t);
        self.layer = layer;
        self.mapping = self.config.resolve_layer(&self.layer);
        if was != self.is_passthrough() {
            out.push(output(
                t,
                json!({"type":"grab","value":!self.is_passthrough()}),
            ));
        }
        out
    }
    pub fn set_app(&mut self, app: Option<&str>, t: f64) -> Vec<Output> {
        if self.app.as_deref() == app {
            return vec![];
        }
        self.app = app.map(str::to_owned);
        self.switches.clear();
        self.change(self.config.layer_for_app(app), t)
    }
    pub fn replace_config(&mut self, config: Config, t: f64) -> Vec<Output> {
        let was = self.is_passthrough();
        let mut out = self.release_outputs(t);
        self.config = config;
        self.switches.clear();
        self.layer = self.config.layer_for_app(self.app.as_deref());
        self.mapping = self.config.resolve_layer(&self.layer);
        if was != self.is_passthrough() {
            out.push(output(
                t,
                json!({"type":"grab","value":!self.is_passthrough()}),
            ));
        }
        out
    }
    fn release(&mut self, h: Held, t: f64, out: &mut Vec<Output>) {
        for (kind, code) in h.codes.into_iter().rev() {
            let key = (kind.clone(), code.clone());
            if let Some(n) = self.counts.get_mut(&key) {
                *n -= 1;
                if *n == 0 {
                    self.counts.remove(&key);
                    out.push(output(t, json!({"type":kind,"code":code,"value":0})));
                }
            }
        }
    }
    fn button(&mut self, id: String, a: &Value, on: bool, t: f64, out: &mut Vec<Output>) {
        if !on {
            if let Some(h) = self.held.remove(&id) {
                self.release(h, t, out);
            }
            return;
        }
        if self.held.contains_key(&id) {
            return;
        }
        let mut h = Held::default();
        if let Some(chord) = a["key"].as_str() {
            for name in chord.split('+') {
                if let Some(code) = key_code(name) {
                    h.codes.push(("key".into(), code));
                }
            }
        } else if let Some(mouse) = a["mouse"].as_str() {
            h.codes
                .push(("button".into(), format!("BTN_{}", mouse.to_uppercase())));
        } else if let Some(action) = a["kwin"].as_str() {
            out.push(output(t, json!({"type":"kwin","action":action})));
        } else if let Some(layer) = a["layer"].as_str() {
            h.layer = Some(layer.into());
        }
        for (kind, code) in &h.codes {
            let n = self.counts.entry((kind.clone(), code.clone())).or_default();
            if *n == 0 {
                out.push(output(t, json!({"type":kind,"code":code,"value":1})));
            }
            *n += 1;
        }
        self.held.insert(id, h);
    }
    fn threshold(
        &mut self,
        id: String,
        a: &Value,
        value: f64,
        threshold: f64,
        t: f64,
        out: &mut Vec<Output>,
    ) {
        let on = if self.held.contains_key(&id) {
            value >= threshold - 0.02
        } else {
            value >= threshold
        };
        if let Some(layer) = a["layer"].as_str() {
            if on && !self.switches.iter().any(|(key, _, _)| key == &id) {
                self.switches.push((id, layer.into(), threshold));
                out.extend(self.change(layer.into(), t));
            }
        } else {
            self.button(id, a, on, t, out);
        }
    }
    pub fn input(&mut self, device: &str, input: Input, t: f64) -> Vec<Output> {
        let mut out = vec![];
        let id = format!("{device}.{}", input.input);
        // Layer-switch releases must be recognized in the new layer, even if unmapped there.
        let mut removed = false;
        self.switches.retain(|(key, _, threshold)| {
            let value = if key == &id {
                Some(input.value)
            } else if let Some(direction) = key.strip_prefix(&format!("{id}.")) {
                match direction {
                    "up" => Some(-input.y),
                    "down" => Some(input.y),
                    "left" => Some(-input.x),
                    "right" => Some(input.x),
                    _ => None,
                }
            } else {
                None
            };
            let keep = value.is_none_or(|value| value >= threshold - 0.02);
            removed |= !keep;
            keep
        });
        if removed {
            let layer = self
                .switches
                .last()
                .map(|(_, l, _)| l.clone())
                .unwrap_or_else(|| self.config.layer_for_app(self.app.as_deref()));
            return self.change(layer, t);
        }
        if self.is_passthrough() {
            return out;
        }
        let kind = self.config.0["devices"][device]["kind"]
            .as_str()
            .unwrap_or("");
        if kind.is_empty() {
            return out;
        }
        let mut action = self.mapping[device].get(&input.input).cloned();
        if action.is_none() && kind == "keys" {
            // Case-insensitive evdev input names.
            if let Some(map) = self.mapping[device].as_object() {
                action = map
                    .iter()
                    .find(|(k, _)| key_code(k) == key_code(&input.input))
                    .map(|(_, a)| a.clone());
            }
            if action.is_none()
                && let Some(code) = key_code(&input.input)
            {
                action = Some(json!({"key":code}));
            }
        }
        let Some(a) = action else {
            return out;
        };
        if a.get("layer").is_some() {
            let threshold = number(&a, "threshold", 0.5);
            if input.value >= threshold && !self.switches.iter().any(|(key, _, _)| key == &id) {
                let layer = a["layer"].as_str().unwrap().to_string();
                self.switches.push((id, layer.clone(), threshold));
                return self.change(layer, t);
            }
            return out;
        }
        if a.get("pointer").is_some() || a.get("scroll").is_some() {
            // An input that wakes an idle engine starts its clock: the time spent idle produced
            // nothing, and the first tick must not count it as motion or as an edge hold.
            if !self.needs_tick() {
                self.last_tick = t;
            }
            let m = self.motion.entry(id).or_default();
            if input.input.ends_with("stick") {
                m.x = input.x.clamp(-1.0, 1.0);
                m.y = input.y.clamp(-1.0, 1.0);
            } else {
                m.x = input.value.clamp(0.0, 1.0);
            }
            // The tick stops while the stick rests, so the edge timer must end here: otherwise
            // the next push to the edge starts with the boost of the previous one.
            if let Some(e) = a.get("pointer").and_then(|p| p.get("edge"))
                && m.x.hypot(m.y).min(1.0) < number(e, "from", 0.95)
            {
                m.edge_since = None;
            }
            return out;
        }
        if let Some(d) = a.get("directions") {
            let threshold = number(d, "threshold", 0.25);
            for (name, value) in [
                ("up", -input.y),
                ("down", input.y),
                ("left", -input.x),
                ("right", input.x),
            ] {
                if let Some(a) = d.get(name) {
                    self.threshold(format!("{id}.{name}"), a, value, threshold, t, &mut out);
                }
            }
        } else {
            self.threshold(
                id,
                &a,
                input.value,
                number(&a, "threshold", 0.5),
                t,
                &mut out,
            );
        }
        out
    }
    /// Whether advancing the clock can still produce motion.
    pub fn needs_tick(&self) -> bool {
        !self.is_passthrough()
            && self.motion.iter().any(|(id, m)| {
                let Some((device, input)) = id.split_once('.') else {
                    return false;
                };
                let a = &self.mapping[device][input];
                if let Some(p) = a.get("pointer") {
                    rate(p, m.x.hypot(m.y).min(1.0)) != 0.0
                        || (number(p, "smoothing_ms", 0.0) > 0.0
                            && (m.sx.hypot(m.sy) > 1e-6 || m.x.hypot(m.y) > 1e-6))
                } else if let Some(s) = a.get("scroll") {
                    (if s["direction"].is_string() {
                        rate(s, m.x) != 0.0
                    } else {
                        axis_rate(&s["horizontal"], m.x) != 0.0
                            || axis_rate(&s["vertical"], -m.y) != 0.0
                    }) || m.vx != 0.0
                        || m.vy != 0.0
                } else {
                    false
                }
            })
    }
    /// Reset the integration origin when waking from an idle wait.
    pub fn resume_clock(&mut self, t: f64) {
        self.last_tick = t;
    }
    pub fn tick(&mut self, t: f64) -> Vec<Output> {
        let dt = (t - self.last_tick).max(0.0) / 1000.0;
        self.last_tick = t;
        if dt == 0.0 || self.is_passthrough() {
            return vec![];
        }
        let mut rates: BTreeMap<String, f64> = BTreeMap::new();
        for (id, m) in &mut self.motion {
            let Some((device, input)) = id.split_once('.') else {
                continue;
            };
            let a = &self.mapping[device][input];
            if let Some(p) = a.get("pointer") {
                let tau = number(p, "smoothing_ms", 0.0) / 1000.0;
                let alpha = if tau == 0.0 {
                    1.0
                } else {
                    1.0 - (-dt / tau).exp()
                };
                m.sx += alpha * (m.x - m.sx);
                m.sy += alpha * (m.y - m.sy);
                let norm = m.sx.hypot(m.sy);
                let mag = norm.min(1.0);
                let mut speed = rate(p, mag);
                if let Some(e) = p.get("edge") {
                    if mag >= number(e, "from", 0.95) {
                        let since = *m.edge_since.get_or_insert(t - dt * 1000.0);
                        let elapsed = (t - since - number(e, "after_ms", 300.0)).max(0.0);
                        let ramp = number(e, "ramp_ms", 1000.0);
                        let factor = if ramp == 0.0 {
                            if elapsed > 0.0 { 1.0 } else { 0.0 }
                        } else {
                            (elapsed / ramp).min(1.0)
                        };
                        speed *= 1.0 + (number(e, "max_factor", 2.0) - 1.0) * factor;
                    } else {
                        m.edge_since = None;
                    }
                }
                if norm > 0.0 {
                    *rates.entry("REL_X".into()).or_default() +=
                        speed * m.sx / norm * invert(p, "invert_x");
                    *rates.entry("REL_Y".into()).or_default() +=
                        speed * m.sy / norm * invert(p, "invert_y");
                }
            } else if let Some(s) = a.get("scroll") {
                let (vx, vy) = if let Some(dir) = s["direction"].as_str() {
                    let speed = rate(s, m.x);
                    match dir {
                        "up" => (0.0, speed),
                        "down" => (0.0, -speed),
                        "left" => (-speed, 0.0),
                        _ => (speed, 0.0),
                    }
                } else {
                    (
                        axis_rate(&s["horizontal"], m.x),
                        axis_rate(&s["vertical"], -m.y),
                    )
                };
                let glide = number(s, "glide_ms", 0.0) / 1000.0;
                m.vx = glide_rate(vx, m.vx, glide, dt);
                m.vy = glide_rate(vy, m.vy, glide, dt);
                *rates.entry("REL_HWHEEL_HI_RES".into()).or_default() += m.vx * 120.0;
                *rates.entry("REL_WHEEL_HI_RES".into()).or_default() += m.vy * 120.0;
            }
        }
        let mut out = vec![];
        for (code, v) in rates {
            let fraction = self.fractions.entry(code.clone()).or_default();
            *fraction += v * dt;
            let n = (*fraction + fraction.signum() * 1e-10).trunc() as i64;
            *fraction -= n as f64;
            if n == 0 {
                continue;
            }
            out.push(output(t, json!({"type":"rel","code":code,"value":n})));
            if code.ends_with("HI_RES") {
                let total = self.wheel.entry(code.clone()).or_default();
                *total += n;
                while total.abs() >= 120 {
                    let step = total.signum();
                    *total -= step * 120;
                    let legacy = code.trim_end_matches("_HI_RES");
                    out.push(output(t, json!({"type":"rel","code":legacy,"value":step})));
                }
            }
        }
        out
    }
}
fn invert(v: &Value, key: &str) -> f64 {
    if v[key] == true { -1.0 } else { 1.0 }
}
fn axis_rate(s: &Value, value: f64) -> f64 {
    if s.is_null() {
        0.0
    } else {
        rate(s, value.abs()) * value.signum() * invert(s, "invert")
    }
}
fn glide_rate(current: f64, previous: f64, tau: f64, dt: f64) -> f64 {
    if current != 0.0 || tau == 0.0 {
        return current;
    }
    let v = previous * (-dt / tau).exp();
    if v.abs() < 0.05 { 0.0 } else { v }
}
