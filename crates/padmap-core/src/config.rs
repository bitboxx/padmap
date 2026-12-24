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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip)]
    schema_error: bool,
    #[serde(skip)]
    aggregate: bool,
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
            message: short(message),
            expected: None,
            hint: None,
            schema_error: false,
            aggregate: false,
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
            message: short(&e.to_string()),
            expected: None,
            hint: None,
            schema_error: false,
            aggregate: false,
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
            expected: None,
            hint: None,
            schema_error: false,
            aggregate: false,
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
            expected: None,
            hint: None,
            schema_error: false,
            aggregate: false,
        });
    }
    validate_structure(&value, &schema(), &schema(), "", &mut r.errors, &r.marks);
    validate_semantics(&value, &mut r.errors, &r.marks);
    improve_errors(&value, &mut r.errors);
    if r.errors.is_empty() {
        Ok(Config(value))
    } else {
        Err(r.errors)
    }
}
// Select the relevant union branch before validating, retaining every leaf error.
fn validate_structure(
    v: &Value,
    s: &Value,
    root: &Value,
    p: &str,
    errors: &mut Vec<ConfigError>,
    marks: &BTreeMap<String, (usize, usize)>,
) {
    if let Some(reference) = s["$ref"].as_str() {
        validate_structure(
            v,
            root.pointer(&reference[1..]).unwrap(),
            root,
            p,
            errors,
            marks,
        );
        return;
    }
    for union in ["anyOf", "oneOf"] {
        if let Some(branches) = s[union].as_array() {
            // Action/curve unions have unique discriminating property names.
            if s.get("type").is_none() {
                let branch = if v.is_string() {
                    branches.iter().find(|b| b.get("const").is_some())
                } else {
                    branches.iter().find(|b| {
                        b.get("type") == Some(&json!("object"))
                            && b.get("required").is_none_or(|r| {
                                r.as_array().is_none_or(|a| {
                                    a.iter().all(|k| v.get(k.as_str().unwrap()).is_some())
                                })
                            })
                    })
                };
                if let Some(branch) = branch {
                    validate_structure(v, branch, root, p, errors, marks);
                    return;
                }
                if let Some(branch) = branches.iter().find(|b| {
                    b.get("properties")
                        .and_then(Value::as_object)
                        .is_some_and(|o| o.keys().any(|k| v.get(k).is_some()))
                }) {
                    validate_structure(v, branch, root, p, errors, marks);
                    return;
                }
            }
        }
    }
    let mut local = s.clone();
    if let Some(o) = local.as_object_mut() {
        for key in ["properties", "additionalProperties", "items", "prefixItems"] {
            o.remove(key);
        }
        o.insert("$defs".into(), root["$defs"].clone());
    }
    let validator = jsonschema::validator_for(&local).expect("schema fragment");
    for e in validator.iter_errors(v) {
        let message = if s.get("pattern").is_some() && v.is_string() {
            format!("invalid key chord {v}; use key names joined by +")
        } else if s.get("enum").is_some() {
            if p.ends_with(".mouse") {
                format!("unknown mouse button {v}")
            } else {
                format!("unknown value {v}")
            }
        } else {
            e.to_string()
        };
        add_error(errors, marks, p, &message);
        let error = errors.last_mut().unwrap();
        error.schema_error = true;
        error.aggregate = s.get("oneOf").is_some() || s.get("anyOf").is_some();
        if let Some(choices) = s["enum"].as_array() {
            suggest(
                error,
                v.as_str().unwrap_or(""),
                choices
                    .iter()
                    .map(|v| v.as_str().unwrap_or("").to_string())
                    .collect(),
            );
        }
    }
    if let Some(o) = v.as_object() {
        for (k, value) in o {
            let path = if p.is_empty() {
                k.clone()
            } else {
                format!("{p}.{k}")
            };
            if let Some(child) = s["properties"].get(k) {
                validate_structure(value, child, root, &path, errors, marks);
            } else if s["additionalProperties"] == false {
                add_error(errors, marks, &path, &format!("unknown field {k:?}"));
                suggest(
                    errors.last_mut().unwrap(),
                    k,
                    s["properties"]
                        .as_object()
                        .into_iter()
                        .flat_map(|o| o.keys().cloned())
                        .collect(),
                );
            } else if s["additionalProperties"].is_object() {
                validate_structure(
                    value,
                    &s["additionalProperties"],
                    root,
                    &path,
                    errors,
                    marks,
                );
            }
        }
    }
    if let Some(a) = v.as_array() {
        for (i, value) in a.iter().enumerate() {
            let child = s["prefixItems"].get(i).or_else(|| s.get("items"));
            if let Some(child) = child {
                validate_structure(value, child, root, &format!("{p}[{i}]"), errors, marks);
            }
        }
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
        message: short(message),
        expected: None,
        hint: None,
        schema_error: false,
        aggregate: false,
    });
}

fn short(message: &str) -> String {
    if message.chars().count() < 200 {
        message.into()
    } else {
        message.chars().take(196).chain("...".chars()).collect()
    }
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<_> = b.to_lowercase().chars().collect();
    let mut row: Vec<_> = (0..=b.len()).collect();
    for (i, a) in a.to_lowercase().chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, b) in b.iter().enumerate() {
            let old = row[j + 1];
            row[j + 1] = (diagonal + usize::from(a != *b))
                .min(row[j] + 1)
                .min(old + 1);
            diagonal = old;
        }
    }
    row[b.len()]
}

fn suggest(error: &mut ConfigError, bad: &str, mut choices: Vec<String>) {
    choices.sort_by_cached_key(|s| (distance(bad, s), s.clone()));
    choices.dedup();
    choices.truncate(20);
    if let Some(first) = choices.first()
        && distance(bad, first) <= 2
    {
        error.hint = Some(format!("did you mean {first:?}?"));
    }
    error.expected = Some(choices);
}

fn key_choices() -> Vec<String> {
    crate::key_names::KEY_NAMES
        .iter()
        .copied()
        .chain(["CTRL", "SHIFT", "ALT", "META"])
        .map(|s| {
            let mut s = s.to_lowercase();
            s[..1].make_ascii_uppercase();
            s
        })
        .collect()
}

fn at_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = v;
    for part in path.split(['.', '[', ']']).filter(|p| !p.is_empty()) {
        current = if current.is_array() {
            current.get(part.parse::<usize>().ok()?)?
        } else {
            current.get(part)?
        };
    }
    Some(current)
}

fn improve_errors(v: &Value, errors: &mut Vec<ConfigError>) {
    let keep: Vec<_> = errors
        .iter()
        .map(|e| {
            !e.schema_error
                || !errors.iter().any(|other| {
                    !std::ptr::eq(e, other)
                        && ((!other.schema_error && e.path == other.path)
                            || (e.aggregate
                                && (other.path.starts_with(&format!("{}.", e.path))
                                    || other.path.starts_with(&format!("{}[", e.path)))))
                })
        })
        .collect();
    let mut i = 0;
    errors.retain(|_| {
        let retain = keep[i];
        i += 1;
        retain
    });
    for e in errors.iter_mut() {
        let value = at_path(v, &e.path).and_then(Value::as_str).unwrap_or("");
        let field = e.path.rsplit('.').next().unwrap_or("");
        let (bad, choices) = match e.message.as_str() {
            "unknown layer" | "unknown parent layer" => (value.to_string(), v["layers"].as_object().into_iter().flat_map(|o| o.keys().cloned()).chain((e.message == "unknown layer").then(|| "passthrough".into())).collect()),
            "unknown device" => (field.to_string(), v["devices"].as_object().into_iter().flat_map(|o| o.keys().cloned()).collect()),
            "unknown gamepad input" => (field.to_string(), "a b x y lb rb back start guide ls rs dpad_up dpad_down dpad_left dpad_right lt rt left_stick right_stick".split_whitespace().map(str::to_string).collect()),
            "unknown evdev key" => (field.to_string(), key_choices()),
            m if m.starts_with("unknown key name ") => (value.split('+').find(|k| key_code(k).is_none()).unwrap_or(value).to_string(), key_choices()),
            _ => continue,
        };
        if !e.message.starts_with("unknown key name ") {
            e.message = short(&format!("{} {bad:?}", e.message));
        }
        suggest(e, &bad, choices);
    }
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
        || crate::key_names::KEY_NAMES.contains(&s)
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
    let Some(layers) = v["layers"].as_object() else {
        return;
    };
    let empty = serde_json::Map::new();
    let devices = v["devices"].as_object().unwrap_or(&empty);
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
        for (dev, inputs) in layer.as_object().unwrap_or(&empty) {
            if dev == "extends" {
                continue;
            }
            let p = format!("layers.{name}.{dev}");
            let Some(device) = devices.get(dev) else {
                err(&p, "unknown device");
                continue;
            };
            for (input, action) in inputs.as_object().unwrap_or(&empty) {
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
        if !exists(rule["layer"].as_str().unwrap_or("")) {
            err(&format!("apps[{i}].layer"), "unknown layer");
        }
        if glob::Pattern::new(rule["app"].as_str().unwrap_or("")).is_err() {
            err(&format!("apps[{i}].app"), "invalid glob");
        }
    }
    fn walk(v: &Value, p: &str, err: &mut impl FnMut(&str, &str), exists: &impl Fn(&str) -> bool) {
        if let Some(o) = v.as_object() {
            if let Some(k) = o.get("key").and_then(Value::as_str) {
                for name in k.split('+') {
                    if key_code(name).is_none() {
                        err(
                            &format!("{p}.key"),
                            &format!("unknown key name {name:?} in chord {k:?}"),
                        );
                    }
                }
            }
            if let Some(l) = o.get("layer").and_then(Value::as_str)
                && !exists(l)
            {
                err(&format!("{p}.layer"), "unknown layer");
            }
            if let Some(points) = o.get("points").and_then(Value::as_array) {
                let mut prev = -1.0;
                for (i, pt) in points.iter().enumerate() {
                    let Some(x) = pt.get(0).and_then(Value::as_f64) else {
                        continue;
                    };
                    if x <= prev {
                        err(
                            &format!("{p}.points[{i}][0]"),
                            "point x must increase strictly",
                        );
                    }
                    prev = x;
                }
            }
            if crate::curve::number(v, "dead_zone", 0.0)
                + crate::curve::number(v, "outer_dead_zone", 0.0)
                >= 1.0
            {
                err(p, "dead zones must sum to less than one");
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
                if glob::Pattern::new(rule["app"].as_str().unwrap_or(""))
                    .is_ok_and(|p| p.matches(app))
                {
                    return rule["layer"].as_str().unwrap_or("").into();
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
    let names = crate::key_names::KEY_NAMES
        .iter()
        .copied()
        .chain(["CTRL", "SHIFT", "ALT", "META"]);
    let alternatives: Vec<String> = names
        .map(|name| {
            name.chars()
                .map(|c| {
                    if c.is_ascii_alphabetic() {
                        format!("[{}{}]", c.to_ascii_lowercase(), c)
                    } else {
                        c.to_string()
                    }
                })
                .collect()
        })
        .collect();
    let key =
        json!({"type":"string","pattern":format!("^({0})(\\+({0}))*$",alternatives.join("|"))});
    let button_props = json!({"key":key,"mouse":{"enum":["left","right","middle","side","extra"]},"kwin":string,"layer":string,"threshold":unit});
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
