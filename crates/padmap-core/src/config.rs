use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use yaml_rust2::{
    parser::{Event, MarkedEventReceiver, Parser},
    scanner::{Marker, TScalarStyle},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Config(pub Value);
#[derive(Clone, Debug, Serialize)]
pub struct ConfigError {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}
#[derive(Default)]
struct Tree {
    events: Vec<(Event, Marker)>,
}
impl MarkedEventReceiver for Tree {
    fn on_event(&mut self, e: Event, m: Marker) {
        self.events.push((e, m));
    }
}
struct Reader {
    events: Vec<(Event, Marker)>,
    index: usize,
    marks: BTreeMap<String, (usize, usize)>,
    errors: Vec<ConfigError>,
}
impl Reader {
    fn error(&mut self, path: &str, m: Marker, message: &str) {
        self.errors.push(ConfigError {
            path: path.into(),
            line: m.line(),
            column: m.col() + 1,
            message: message.into(),
        });
    }
    fn node(&mut self, path: String) -> Value {
        let (e, m) = self.events[self.index].clone();
        self.index += 1;
        self.marks.insert(path.clone(), (m.line(), m.col() + 1));
        match e {
            Event::Scalar(s, style, _, tag) => {
                if tag.is_some() {
                    self.error(&path, m, "explicit YAML tags are not supported");
                }
                if style != TScalarStyle::Plain {
                    return Value::String(s);
                }
                match s.as_str() {
                    "true" => json!(true),
                    "false" => json!(false),
                    "null" | "~" | "" => Value::Null,
                    _ => s
                        .parse::<i64>()
                        .map(Value::from)
                        .or_else(|_| s.parse::<f64>().map(Value::from))
                        .unwrap_or(Value::String(s)),
                }
            }
            Event::MappingStart(_, _) => {
                let mut map = serde_json::Map::new();
                while !matches!(self.events[self.index].0, Event::MappingEnd) {
                    let (ke, km) = self.events[self.index].clone();
                    self.index += 1;
                    let key = if let Event::Scalar(s, _, _, _) = ke {
                        s
                    } else {
                        self.error(&path, km, "mapping keys must be strings");
                        return Value::Null;
                    };
                    let p = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    let v = self.node(p.clone());
                    self.marks.insert(p.clone(), (km.line(), km.col() + 1));
                    if map.insert(key, v).is_some() {
                        self.error(&p, km, "duplicate key");
                    }
                }
                self.index += 1;
                Value::Object(map)
            }
            Event::SequenceStart(_, _) => {
                let mut a = vec![];
                while !matches!(self.events[self.index].0, Event::SequenceEnd) {
                    a.push(self.node(format!("{path}[{}]", a.len())));
                }
                self.index += 1;
                Value::Array(a)
            }
            _ => {
                self.error(&path, m, "aliases and non-value nodes are not supported");
                Value::Null
            }
        }
    }
}

pub fn parse(text: &str) -> Result<Config, Vec<ConfigError>> {
    let mut tree = Tree::default();
    if let Err(e) = Parser::new_from_str(text).load(&mut tree, true) {
        return Err(vec![ConfigError {
            path: "$".into(),
            line: e.marker().line(),
            column: e.marker().col() + 1,
            message: e.to_string(),
        }]);
    }
    let mut r = Reader {
        events: tree.events,
        index: 2,
        marks: BTreeMap::new(),
        errors: vec![],
    };
    if r.events.len() < 5 {
        return Err(vec![ConfigError {
            path: "$".into(),
            line: 1,
            column: 1,
            message: "expected one YAML mapping".into(),
        }]);
    }
    let value = r.node(String::new());
    if r.events
        .iter()
        .filter(|(e, _)| matches!(e, Event::DocumentStart))
        .count()
        != 1
    {
        r.errors.push(ConfigError {
            path: "$".into(),
            line: 1,
            column: 1,
            message: "expected exactly one YAML document".into(),
        });
    }
    let validator = jsonschema::validator_for(&schema()).expect("built-in schema");
    for e in validator.iter_errors(&value) {
        let ptr = e.instance_path().to_string();
        let mut path = String::new();
        for part in ptr.split('/').skip(1) {
            let part = part.replace("~1", "/").replace("~0", "~");
            if part.parse::<usize>().is_ok() {
                path.push_str(&format!("[{part}]"));
            } else {
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(&part);
            }
        }
        // additionalProperties errors point to their parent; attach the offending key.
        if let jsonschema::error::ValidationErrorKind::AdditionalProperties { unexpected } =
            e.kind()
        {
            for k in unexpected {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                add_error(&mut r.errors, &r.marks, &p, &e.to_string());
            }
        } else {
            add_error(&mut r.errors, &r.marks, &path, &e.to_string());
        }
    }
    if r.errors.is_empty() {
        validate_semantics(&value, &mut r.errors, &r.marks);
    }
    if r.errors.is_empty() {
        Ok(Config(value))
    } else {
        Err(r.errors)
    }
}
fn add_error(
    errors: &mut Vec<ConfigError>,
    marks: &BTreeMap<String, (usize, usize)>,
    path: &str,
    message: &str,
) {
    let mut parent = path.to_string();
    let pos = loop {
        if let Some(p) = marks.get(&parent) {
            break *p;
        }
        if let Some(i) = parent.rfind(['.', '[']) {
            parent.truncate(i);
        } else {
            break (1, 1);
        }
    };
    errors.push(ConfigError {
        path: if path.is_empty() {
            "$".into()
        } else {
            path.into()
        },
        line: pos.0,
        column: pos.1,
        message: message.into(),
    });
}
pub fn key_code(s: &str) -> Option<String> {
    let s = s.to_uppercase();
    let s = s.strip_prefix("KEY_").unwrap_or(&s);
    let s = match s {
        "CTRL" => "LEFTCTRL",
        "SHIFT" => "LEFTSHIFT",
        "ALT" => "LEFTALT",
        "META" => "LEFTMETA",
        _ => s,
    };
    let known = "ESC 1 2 3 4 5 6 7 8 9 0 MINUS EQUAL BACKSPACE TAB Q W E R T Y U I O P LEFTBRACE RIGHTBRACE ENTER LEFTCTRL A S D F G H J K L SEMICOLON APOSTROPHE GRAVE LEFTSHIFT BACKSLASH Z X C V B N M COMMA DOT SLASH RIGHTSHIFT KPASTERISK LEFTALT SPACE CAPSLOCK NUMLOCK SCROLLLOCK KP7 KP8 KP9 KPMINUS KP4 KP5 KP6 KPPLUS KP1 KP2 KP3 KP0 KPDOT ZENKAKUHANKAKU 102ND RO KATAKANA HIRAGANA HENKAN KATAKANAHIRAGANA MUHENKAN KPJPCOMMA KPENTER RIGHTCTRL KPSLASH SYSRQ RIGHTALT LINEFEED HOME UP PAGEUP LEFT RIGHT END DOWN PAGEDOWN INSERT DELETE MACRO MUTE VOLUMEDOWN VOLUMEUP POWER KPEQUAL KPPLUSMINUS PAUSE SCALE KPCOMMA HANGEUL HANJA YEN LEFTMETA RIGHTMETA COMPOSE STOP AGAIN PROPS UNDO FRONT COPY OPEN PASTE FIND CUT HELP MENU CALC SLEEP WAKEUP FILE SENDFILE DELETEFILE XFER PROG1 PROG2 WWW MSDOS COFFEE ROTATE_DISPLAY CYCLEWINDOWS MAIL BOOKMARKS COMPUTER BACK FORWARD CLOSECD EJECTCD EJECTCLOSECD NEXTSONG PLAYPAUSE PREVIOUSSONG STOPCD RECORD REWIND PHONE CONFIG HOMEPAGE REFRESH EXIT MOVE EDIT SCROLLUP SCROLLDOWN NEW REDO PLAYCD PAUSECD ALL_APPLICATIONS SUSPEND CLOSE PLAY FASTFORWARD BASSBOOST PRINT HP CAMERA SOUND QUESTION EMAIL CHAT SEARCH CONNECT FINANCE SPORT SHOP ALTERASE CANCEL BRIGHTNESSDOWN BRIGHTNESSUP MEDIA SWITCHVIDEOMODE KBDILLUMTOGGLE KBDILLUMDOWN KBDILLUMUP SEND REPLY FORWARDMAIL SAVE DOCUMENTS BATTERY BLUETOOTH WLAN UWB UNKNOWN VIDEO_NEXT VIDEO_PREV BRIGHTNESS_CYCLE BRIGHTNESS_AUTO DISPLAY_OFF WWAN RFKILL MICMUTE";
    if known.split_whitespace().any(|k| k == s)
        || s.strip_prefix('F')
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=24).contains(&n))
    {
        Some(format!("KEY_{s}"))
    } else {
        None
    }
}
fn validate_semantics(
    v: &Value,
    errors: &mut Vec<ConfigError>,
    marks: &BTreeMap<String, (usize, usize)>,
) {
    let layers = v["layers"].as_object().unwrap();
    let devices = v["devices"].as_object().unwrap();
    let mut err = |p: &str, m: &str| add_error(errors, marks, p, m);
    let exists = |s: &str| s == "passthrough" || layers.contains_key(s);
    let default = v["default_layer"].as_str().unwrap_or("base");
    if !exists(default) {
        err("default_layer", "unknown layer");
    }
    if layers.contains_key("passthrough") {
        err("layers.passthrough", "reserved layer name");
    }
    for (name, layer) in layers {
        let mut seen = BTreeSet::new();
        let mut current = name.as_str();
        while let Some(parent) = layers.get(current).and_then(|l| l["extends"].as_str()) {
            if !seen.insert(current) {
                err(&format!("layers.{name}.extends"), "extends cycle");
                break;
            }
            if !layers.contains_key(parent) {
                err(&format!("layers.{current}.extends"), "unknown parent layer");
                break;
            }
            current = parent;
        }
        for (dev, inputs) in layer.as_object().unwrap() {
            if dev == "extends" {
                continue;
            }
            let p = format!("layers.{name}.{dev}");
            let Some(device) = devices.get(dev) else {
                err(&p, "unknown device");
                continue;
            };
            for (input, action) in inputs.as_object().unwrap() {
                let p = format!("{p}.{input}");
                let stick = input == "left_stick" || input == "right_stick";
                let trigger = input == "lt" || input == "rt";
                if device["kind"] == "gamepad" {
                    if !stick&&!trigger&&!"a b x y lb rb back start guide ls rs dpad_up dpad_down dpad_left dpad_right".split_whitespace().any(|i|i==input){err(&p,"unknown gamepad input");}
                    if stick
                        && !(action.get("pointer").is_some()
                            || action.get("scroll").is_some()
                            || action.get("directions").is_some())
                    {
                        err(&p, "stick requires pointer, scroll or directions");
                    }
                    if !stick
                        && (action.get("pointer").is_some()
                            || action.get("directions").is_some()
                            || (!trigger && action.get("scroll").is_some()))
                    {
                        err(&p, "action incompatible with input");
                    }
                    if action.get("scroll").is_some() {
                        let s = &action["scroll"];
                        if stick && s.get("direction").is_some() {
                            err(&format!("{p}.scroll"), "stick scroll requires axes");
                        }
                        if trigger && s.get("direction").is_none() {
                            err(&format!("{p}.scroll"), "trigger scroll requires direction");
                        }
                    }
                } else {
                    if key_code(input).is_none() {
                        err(&p, "unknown evdev key");
                    }
                    if action.get("pointer").is_some()
                        || action.get("scroll").is_some()
                        || action.get("directions").is_some()
                        || action.get("threshold").is_some()
                    {
                        err(&p, "keys inputs require button actions");
                    }
                }
            }
        }
    }
    for (i, rule) in v["apps"].as_array().into_iter().flatten().enumerate() {
        if !exists(rule["layer"].as_str().unwrap()) {
            err(&format!("apps[{i}].layer"), "unknown layer");
        }
        if glob::Pattern::new(rule["app"].as_str().unwrap()).is_err() {
            err(&format!("apps[{i}].app"), "invalid glob");
        }
    }
    fn walk(v: &Value, p: &str, err: &mut impl FnMut(&str, &str), exists: &impl Fn(&str) -> bool) {
        if let Some(o) = v.as_object() {
            if let Some(k) = o.get("key").and_then(Value::as_str) {
                for k in k.split('+') {
                    if key_code(k).is_none() {
                        err(&format!("{p}.key"), "unknown evdev key in chord");
                    }
                }
            }
            if let Some(l) = o.get("layer").and_then(Value::as_str) {
                if !exists(l) {
                    err(&format!("{p}.layer"), "unknown layer");
                }
            }
            if let Some(points) = o.get("points").and_then(Value::as_array) {
                let mut prev = -1.0;
                for (i, pt) in points.iter().enumerate() {
                    let x = pt[0].as_f64().unwrap();
                    if x <= prev {
                        err(
                            &format!("{p}.points[{i}][0]"),
                            "point x must increase strictly",
                        );
                    }
                    prev = x;
                }
            }
            if o.contains_key("dead_zone") || o.contains_key("outer_dead_zone") {
                if crate::curve::number(v, "dead_zone", 0.0)
                    + crate::curve::number(v, "outer_dead_zone", 0.0)
                    >= 1.0
                {
                    err(p, "dead zones must sum to less than one");
                }
            }
            for (k, v) in o {
                walk(v, &format!("{p}.{k}"), err, exists);
            }
        }
    }
    walk(&v["layers"], "layers", &mut err, &exists);
}
impl Config {
    pub fn tick_hz(&self) -> f64 {
        self.0["tick_hz"].as_f64().unwrap_or(250.0)
    }
    pub fn layer_for_app(&self, app: Option<&str>) -> String {
        if let Some(app) = app {
            for rule in self.0["apps"].as_array().into_iter().flatten() {
                if glob::Pattern::new(rule["app"].as_str().unwrap()).is_ok_and(|p| p.matches(app)) {
                    return rule["layer"].as_str().unwrap().into();
                }
            }
        }
        self.0["default_layer"].as_str().unwrap_or("base").into()
    }
    pub fn resolve_layer(&self, name: &str) -> Value {
        if name == "passthrough" {
            return json!({"passthrough":true});
        }
        let layer = &self.0["layers"][name];
        let mut result = layer
            .get("extends")
            .and_then(Value::as_str)
            .map(|p| self.resolve_layer(p))
            .unwrap_or(json!({}));
        if let Some(o) = layer.as_object() {
            for (dev, inputs) in o {
                if dev == "extends" {
                    continue;
                }
                if result.get(dev).is_none() {
                    result[dev] = json!({});
                }
                for (input, action) in inputs.as_object().unwrap() {
                    result[dev][input] = action.clone();
                }
            }
        }
        result
    }
    pub fn resolve(&self, app: Option<&str>) -> Value {
        self.resolve_layer(&self.layer_for_app(app))
    }
    pub fn curve(&self, path: &str, x: f64) -> Option<f64> {
        let mut v = &self.0["layers"];
        for p in path.split('.') {
            v = v.get(p)?;
        }
        let s = v.get("pointer").or_else(|| v.get("scroll"))?;
        if s.get("curve_px_per_s").is_none() && s.get("curve_notches_per_s").is_none() {
            return None;
        }
        Some(crate::curve::rate(s, x))
    }
}

pub fn schema() -> Value {
    fn obj(props: Value, required: &[&str]) -> Value {
        json!({"type":"object","properties":props,"required":required,"additionalProperties":false})
    }
    let unit = json!({"type":"number","minimum":0,"maximum":1});
    let positive = json!({"type":"number","exclusiveMinimum":0});
    let nonnegative = json!({"type":"number","minimum":0});
    let boolean = json!({"type":"boolean"});
    let string = json!({"type":"string","minLength":1});
    let curve = json!({"oneOf":[
        obj(json!({"points":{"type":"array","minItems":2,"items":{"type":"array","prefixItems":[unit,nonnegative],"items":false,"minItems":2,"maxItems":2}}}), &["points"]),
        obj(json!({"expo":unit,"max":nonnegative}), &["expo","max"]),
        obj(json!({"power":positive,"min":nonnegative,"max":nonnegative}), &["power","min","max"])
    ]});
    let axis = obj(
        json!({"dead_zone":unit,"outer_dead_zone":unit,"curve_notches_per_s":{"$ref":"#/$defs/curve"},"invert":boolean}),
        &["curve_notches_per_s"],
    );
    let edge = obj(
        json!({"from":unit,"after_ms":nonnegative,"ramp_ms":nonnegative,"max_factor":{"type":"number","minimum":1}}),
        &["from", "after_ms", "ramp_ms", "max_factor"],
    );
    let pointer = obj(
        json!({"dead_zone":unit,"outer_dead_zone":unit,"curve_px_per_s":{"$ref":"#/$defs/curve"},"invert_x":boolean,"invert_y":boolean,"smoothing_ms":nonnegative,"edge":edge}),
        &["curve_px_per_s"],
    );
    let scroll = json!({"oneOf":[
        obj(json!({"direction":{"enum":["up","down","left","right"]},"dead_zone":unit,"outer_dead_zone":unit,"curve_notches_per_s":{"$ref":"#/$defs/curve"},"glide_ms":nonnegative}), &["direction","curve_notches_per_s"]),
        {"type":"object","properties":{"vertical":{"$ref":"#/$defs/axis"},"horizontal":{"$ref":"#/$defs/axis"},"glide_ms":nonnegative},"additionalProperties":false,"anyOf":[{"required":["vertical"]},{"required":["horizontal"]}]}
    ]});
    let button_props = json!({"key":string,"mouse":{"enum":["left","right","middle","side","extra"]},"kwin":string,"layer":string,"threshold":unit});
    let mut button = obj(button_props.clone(), &[]);
    button["oneOf"] = json!([{"required":["key"]},{"required":["mouse"]},{"required":["kwin"]},{"required":["layer"]}]);
    let button = json!({"oneOf":[{"const":"none"},button]});
    let directions = obj(
        json!({"threshold":unit,"up":{"$ref":"#/$defs/button"},"down":{"$ref":"#/$defs/button"},"left":{"$ref":"#/$defs/button"},"right":{"$ref":"#/$defs/button"}}),
        &[],
    );
    let mut action_props = button_props;
    let o = action_props.as_object_mut().unwrap();
    o.insert("pointer".into(), pointer);
    o.insert("scroll".into(), scroll);
    o.insert("directions".into(), directions);
    let mut action = obj(action_props, &[]);
    action["oneOf"] = json!([{"required":["key"]},{"required":["mouse"]},{"required":["kwin"]},{"required":["layer"]},{"required":["pointer"]},{"required":["scroll"]},{"required":["directions"]}]);
    let action = json!({"anyOf":[{"const":"none"},action]});
    let matcher = obj(
        json!({"name":string,"phys":string,"vendor":{"type":"integer","minimum":0,"maximum":65535},"product":{"type":"integer","minimum":0,"maximum":65535},"virtual":boolean}),
        &[],
    );
    let device = obj(
        json!({"kind":{"enum":["gamepad","keys"]},"match":matcher}),
        &["kind", "match"],
    );
    let layer = json!({"type":"object","properties":{"extends":string},"additionalProperties":{"type":"object","additionalProperties":{"$ref":"#/$defs/action"}}});
    let app = obj(json!({"app":string,"layer":string}), &["app", "layer"]);
    let mut root = obj(
        json!({"version":{"const":1},"tick_hz":{"type":"integer","minimum":1,"maximum":10000},"devices":{"type":"object","minProperties":1,"additionalProperties":device},"default_layer":string,"layers":{"type":"object","minProperties":1,"additionalProperties":layer},"apps":{"type":"array","items":app}}),
        &["version", "devices", "layers"],
    );
    root["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    root["$defs"] = json!({"curve":curve,"axis":axis,"button":button,"action":action});
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn c1_example() {
        assert!(parse(include_str!("../../../examples/gpd-win-mini.yaml")).is_ok());
    }
    #[test]
    fn c4_curves() {
        let c =
            json!({"dead_zone":0.1,"outer_dead_zone":0.1,"curve_px_per_s":{"expo":0.6,"max":100}});
        assert!((crate::curve::rate(&c, 0.5) - 27.5).abs() < 1e-10);
        let c = json!({"dead_zone":0.1,"curve_px_per_s":{"power":2,"min":1,"max":10}});
        assert!((crate::curve::rate(&c, 0.55) - 3.25).abs() < 1e-10);
        let p = [(0.0, 0.0), (0.5, 1.0), (0.8, 100.0), (1.0, 101.0)];
        let mut prev = 0.0;
        for i in 0..=10000 {
            let y = crate::curve::points(&p, i as f64 / 10000.0);
            assert!((prev..=101.0).contains(&y));
            prev = y;
        }
    }
}
