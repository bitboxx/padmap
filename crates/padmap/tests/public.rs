use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};
const EXAMPLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../examples/gpd-win-mini.yaml"
);
const ENGINE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/engine.yaml");
fn run(args: &[&str], input: &[Value]) -> (i32, Vec<Value>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_padmap"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for v in input {
            writeln!(stdin, "{v}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    (
        out.status.code().unwrap(),
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("non-JSON stdout: {l}")))
            .collect(),
    )
}
fn cli(args: &[&str]) -> Value {
    let (code, v) = run(args, &[]);
    assert_eq!(code, 0, "{v:?}");
    assert_eq!(v.len(), 1);
    v[0].clone()
}
fn sim(app: &str, events: &[Value]) -> Vec<Value> {
    let (code, v) = run(&["simulate", "--app", app, "--config", ENGINE], events);
    assert_eq!(code, 0, "{v:?}");
    v
}
fn button(t: u64, name: &str, value: f64) -> Value {
    json!({"t_ms":t,"device":"pad","input":name,"value":value})
}
fn stick(t: u64, name: &str, x: f64, y: f64) -> Value {
    json!({"t_ms":t,"device":"pad","input":name,"x":x,"y":y})
}
fn end(t: u64) -> Value {
    json!({"t_ms":t,"end":true})
}
fn total(events: &[Value], code: &str) -> i64 {
    events
        .iter()
        .filter(|v| v["code"] == code)
        .map(|v| v["value"].as_i64().unwrap())
        .sum()
}
#[test]
fn c1_check() {
    assert_eq!(cli(&["check", EXAMPLE]), json!({"ok":true}));
    for fixture in [
        "broken-fields.yaml",
        "broken-types.yaml",
        "broken-semantic.yaml",
    ] {
        let path = format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        let errors = padmap_core::parse(&text).unwrap_err();
        assert!(errors.len() >= 4, "{errors:?}");
        let (code, v) = run(&["check", &path], &[]);
        assert_eq!(code, 2);
        let a = v[0]["errors"].as_array().unwrap();
        assert_eq!(a.len(), errors.len());
        for e in a {
            assert!(!e["path"].as_str().unwrap().is_empty());
            assert!(e["line"].as_u64().unwrap() > 0);
            assert!(e["column"].as_u64().unwrap() > 0);
        }
        if fixture == "broken-fields.yaml" {
            for p in ["layers.base.pad.x.kye", "surprise", "tick_hz"] {
                assert!(a.iter().any(|e| e["path"] == p), "{a:?}");
            }
        }
    }
}
#[test]
fn c2_schema() {
    let s = cli(&["schema"]);
    assert_eq!(s["$schema"], "https://json-schema.org/draft/2020-12/schema");
    let validator = jsonschema::validator_for(&s).unwrap();
    let example = padmap_core::parse(&std::fs::read_to_string(EXAMPLE).unwrap()).unwrap();
    assert!(validator.is_valid(&example.0));
    fn decode(y: &yaml_rust2::Yaml) -> Value {
        use yaml_rust2::Yaml;
        match y {
            Yaml::Hash(h) => Value::Object(
                h.iter()
                    .map(|(k, v)| (k.as_str().unwrap().into(), decode(v)))
                    .collect(),
            ),
            Yaml::Array(a) => Value::Array(a.iter().map(decode).collect()),
            Yaml::String(s) => json!(s),
            Yaml::Integer(n) => json!(n),
            Yaml::Real(s) => json!(s.parse::<f64>().unwrap()),
            Yaml::Boolean(b) => json!(b),
            _ => Value::Null,
        }
    }
    for fixture in [
        "broken-fields.yaml",
        "broken-types.yaml",
        "broken-semantic.yaml",
    ] {
        let text = std::fs::read_to_string(format!(
            "{}/tests/fixtures/{fixture}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let yaml = yaml_rust2::YamlLoader::load_from_str(&text).unwrap();
        assert!(!validator.is_valid(&decode(&yaml[0])), "{fixture}");
    }
}
#[test]
fn c3_resolve() {
    let base = cli(&["resolve", "--app", "unknown", "--config", EXAMPLE]);
    let close = cli(&["resolve", "--app", "systemsettings", "--config", EXAMPLE]);
    assert_eq!(base["pad"]["a"], close["pad"]["a"]);
    assert_eq!(close["pad"]["x"], json!({"kwin":"Window Close"}));
    // X closes the window through KWin in any app, and the tab in apps with tabs.
    assert_eq!(base["pad"]["x"], json!({"kwin":"Window Close"}));
    for app in [
        "chromium",
        "firefox",
        "vivaldi-stable",
        "org.kde.dolphin",
        "com.microsoft.VSCode",
        "code",
    ] {
        let tabs = cli(&["resolve", "--app", app, "--config", EXAMPLE]);
        assert_eq!(tabs["pad"]["x"], json!({"key":"Ctrl+W"}), "{app}");
    }
    let konsole = cli(&["resolve", "--app", "org.kde.konsole", "--config", EXAMPLE]);
    assert_eq!(konsole["pad"]["x"], json!({"key":"Ctrl+Shift+W"}));
    assert_eq!(
        cli(&["resolve", "--app", "steam_app_526870", "--config", EXAMPLE])["pad"]["a"],
        json!({"key":"E"})
    );
    assert_eq!(
        cli(&["resolve", "--app", "steam_app_1", "--config", EXAMPLE]),
        json!({"passthrough":true})
    );
}
#[test]
fn c4_curve() {
    let c = padmap_core::parse(&std::fs::read_to_string(EXAMPLE).unwrap()).unwrap();
    for (path, at) in [
        ("base.pad.lt", "0,0.02,0.5,0.9,1"),
        ("satisfactory.pad.right_stick", "0,0.244,0.5,1"),
    ] {
        let v = cli(&["curve", "--input", path, "--at", at, "--config", EXAMPLE]);
        for p in v["values"].as_array().unwrap() {
            assert_eq!(
                Some(p["rate"].as_f64().unwrap()),
                c.curve(path, p["input"].as_f64().unwrap())
            );
        }
    }
}
#[test]
fn c5_measured() {
    // The 24 Dec 2026 curve, 6x + 115x^3 + 329x^9 + 250x^10 px/s, sampled every 5%.
    let expected = [
        0.3, 0.7, 1.3, 2.1, 3.3, 4.9, 7.1, 9.9, 13.5, 18.2, 24.6, 33.2, 45.6, 64.0, 91.8, 135.0,
        201.0, 304.0, 461.0, 700.0,
    ];
    let at: Vec<String> = (1..=20)
        .map(|i| format!("{:.2}", i as f64 * 0.05))
        .collect();
    let v = cli(&[
        "curve",
        "--input",
        "base.pad.right_stick",
        "--at",
        &at.join(","),
        "--config",
        EXAMPLE,
    ]);
    let rates: Vec<f64> = v["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["rate"].as_f64().unwrap())
        .collect();
    assert_eq!(rates.len(), expected.len());
    for (r, e) in rates.iter().zip(expected) {
        assert!((r - e).abs() <= e * 0.01 + 1e-10, "{r} against {e}");
    }
    // No knee: each 5% step is at most 1.6 times steeper than the step before it.
    for w in rates.windows(3) {
        let (before, after) = (w[1] - w[0], w[2] - w[1]);
        assert!(after <= before * 1.6, "knee: step {before} then {after}");
    }
}
#[test]
fn e1_buttons() {
    let v = sim(
        "base",
        &[
            button(0, "a", 1.0),
            button(1, "b", 1.0),
            button(2, "x", 1.0),
            button(3, "x", 1.0),
            button(4, "a", 0.0),
            button(5, "b", 0.0),
            end(8),
        ],
    );
    let codes: Vec<_> = v
        .iter()
        .filter(|v| v["type"] == "key")
        .map(|v| (v["code"].as_str().unwrap(), v["value"].as_i64().unwrap()))
        .collect();
    assert_eq!(
        codes,
        [
            ("KEY_LEFTCTRL", 1),
            ("KEY_W", 1),
            ("KEY_W", 0),
            ("KEY_LEFTCTRL", 0)
        ]
    );
    assert_eq!(v.iter().filter(|v| v["type"] == "kwin").count(), 1);
    assert_eq!(
        v.iter()
            .filter(|v| v["code"] == "BTN_LEFT")
            .map(|v| v["value"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1, 0]
    );
    assert_eq!(v[0]["t_ms"], 0.0);
}
#[test]
fn e2_layers() {
    let v = sim(
        "base",
        &[
            button(0, "a", 1.0),
            button(10, "y", 1.0),
            button(20, "a", 1.0),
            button(30, "y", 0.0),
            button(40, "a", 1.0),
            json!({"t_ms":50,"app":"different"}),
            end(60),
        ],
    );
    let keys: Vec<_> = v
        .iter()
        .map(|v| (v["code"].as_str().unwrap(), v["value"].as_i64().unwrap()))
        .collect();
    assert_eq!(
        keys,
        [
            ("KEY_LEFTCTRL", 1),
            ("KEY_W", 1),
            ("KEY_W", 0),
            ("KEY_LEFTCTRL", 0),
            ("KEY_E", 1),
            ("KEY_E", 0),
            ("KEY_LEFTCTRL", 1),
            ("KEY_W", 1),
            ("KEY_W", 0),
            ("KEY_LEFTCTRL", 0)
        ]
    );
}
#[test]
fn e3_trigger_second() {
    let v = sim("base", &[button(0, "rt", 0.5), end(1000)]);
    assert!((total(&v, "REL_WHEEL_HI_RES") - 600).abs() <= 1);
    assert_eq!(total(&v, "REL_WHEEL"), 5);
    assert!(
        v.iter()
            .filter(|v| v["code"] == "REL_WHEEL_HI_RES")
            .all(|v| v["t_ms"].as_f64().unwrap() % 4.0 == 0.0)
    );
    assert_eq!(
        v.iter().filter(|v| v["code"] == "REL_WHEEL_HI_RES").count(),
        250
    );
}
#[test]
fn e4_radial_second() {
    let straight = sim("base", &[stick(0, "right_stick", 0.5, 0.0), end(1000)]);
    let diagonal = sim("base", &[stick(0, "right_stick", 0.3, 0.4), end(1000)]);
    assert_eq!(total(&straight, "REL_X"), 50);
    let x = total(&diagonal, "REL_X") as f64;
    let y = total(&diagonal, "REL_Y") as f64;
    assert!((x.hypot(y) - 50.0).abs() <= 0.5);
}
#[test]
fn e5_axis_scroll() {
    let v = sim("scroll", &[stick(0, "left_stick", 0.2, -0.55), end(1000)]);
    assert_eq!(total(&v, "REL_HWHEEL_HI_RES"), 0);
    assert_eq!(total(&v, "REL_WHEEL_HI_RES"), 600);
    let v = sim("scroll", &[stick(0, "left_stick", 1.0, 0.05), end(1000)]);
    assert_eq!(total(&v, "REL_HWHEEL_HI_RES"), -1200);
    assert_eq!(total(&v, "REL_WHEEL_HI_RES"), 0);
}
#[test]
fn e6_thresholds() {
    let v = sim(
        "base",
        &[
            button(0, "lt", 0.499),
            button(1, "lt", 0.5),
            button(2, "lt", 0.48),
            button(3, "lt", 0.479),
            stick(4, "left_stick", 0.25, -0.25),
            stick(5, "left_stick", 0.24, -0.24),
            stick(6, "left_stick", 0.229, -0.229),
            end(10),
        ],
    );
    let times: Vec<_> = v
        .iter()
        .filter(|v| v["code"] == "KEY_SPACE")
        .map(|v| v["t_ms"].as_f64().unwrap())
        .collect();
    assert_eq!(times, [1.0, 3.0]);
    for k in ["KEY_W", "KEY_D"] {
        let a: Vec<_> = v
            .iter()
            .filter(|v| v["code"] == k)
            .map(|v| (v["t_ms"].as_f64().unwrap(), v["value"].as_i64().unwrap()))
            .collect();
        assert_eq!(a, [(4.0, 1), (6.0, 0)]);
    }
}
#[test]
fn e7_effects() {
    let events = [button(0, "rt", 1.0), button(100, "rt", 0.0), end(1000)];
    let off = sim("base", &events);
    let on = sim("effects", &events);
    assert_eq!(total(&off, "REL_WHEEL_HI_RES"), 120);
    assert!((total(&on, "REL_WHEEL_HI_RES") - 237).abs() < 4);
    let on = sim("effects", &[stick(0, "right_stick", 1.0, 0.0), end(1000)]);
    let off = sim("base", &[stick(0, "right_stick", 1.0, 0.0), end(1000)]);
    assert_eq!(total(&off, "REL_X"), 100);
    let early: i64 = on
        .iter()
        .filter(|v| v["code"] == "REL_X" && v["t_ms"].as_f64().unwrap() <= 100.0)
        .map(|v| v["value"].as_i64().unwrap())
        .sum();
    assert!(early < 10);
    assert!(total(&on, "REL_X") > 130);
}
#[test]
fn e8_passthrough() {
    let v = sim(
        "base",
        &[
            button(0, "a", 1.0),
            json!({"t_ms":10,"app":"game"}),
            button(11, "b", 1.0),
            json!({"t_ms":20,"app":"base"}),
            end(30),
        ],
    );
    assert_eq!(v.len(), 6);
    assert_eq!(v[2]["code"], "KEY_W");
    assert_eq!(v[2]["value"], 0);
    assert_eq!(v[4]["type"], "grab");
    assert_eq!(v[4]["value"], false);
    assert_eq!(v[5]["value"], true);
}
#[test]
fn forwarding_and_stubs() {
    let v = sim(
        "base",
        &[
            json!({"t_ms":0,"device":"back","input":"pause","value":1}),
            button(1, "guide", 1.0),
            json!({"t_ms":2,"device":"back","input":"pause","value":0}),
            end(4),
        ],
    );
    assert_eq!(v.len(), 2);
    assert_eq!(v[0]["code"], "KEY_PAUSE");
    #[cfg(not(target_os = "linux"))]
    for cmd in [
        vec![],
        vec!["start"],
        vec!["stop"],
        vec!["enable"],
        vec!["disable"],
        vec!["reload"],
        vec!["status"],
        vec!["devices"],
    ] {
        let (c, v) = run(&cmd, &[]);
        assert_eq!(c, 1);
        assert_eq!(v, [json!({"ok":false,"error":"daemon requires Linux"})]);
    }
}

#[test]
fn layer_threshold_hysteresis_regression() {
    let mut c = padmap_core::parse(&std::fs::read_to_string(ENGINE).unwrap()).unwrap();
    c.0["layers"]["base"]["pad"]["lt"] = json!({"layer":"other","threshold":0.5});
    let mut engine = padmap_core::Engine::new(c);
    engine.input("pad", padmap_core::Input::button("lt", 0.5), 0.0);
    assert_eq!(engine.active_layer(), "other");
    engine.input("pad", padmap_core::Input::button("lt", 0.48), 1.0);
    assert_eq!(engine.active_layer(), "other");
    engine.input("pad", padmap_core::Input::button("lt", 0.479), 2.0);
    assert_eq!(engine.active_layer(), "base");
}
#[test]
fn directions_layer_regression() {
    let mut c = padmap_core::parse(&std::fs::read_to_string(ENGINE).unwrap()).unwrap();
    c.0["layers"]["base"]["pad"]["left_stick"]["directions"]["up"] = json!({"layer":"other"});
    let mut engine = padmap_core::Engine::new(c);
    engine.input(
        "pad",
        padmap_core::Input::stick("left_stick", 0.0, -0.5),
        0.0,
    );
    assert_eq!(engine.active_layer(), "other");
    engine.input(
        "pad",
        padmap_core::Input::stick("left_stick", 0.0, 0.0),
        1.0,
    );
    assert_eq!(engine.active_layer(), "base");
}
#[test]
fn c1_mixed_semantic_and_structural() {
    let text = std::fs::read_to_string(ENGINE)
        .unwrap()
        .replace("mouse: left", "mouse: unknown")
        .replace("key: E", "key: Nonexistent");
    let e = padmap_core::parse(&text).unwrap_err();
    assert!(e.iter().any(|e| e.path == "layers.base.pad.b.mouse"));
    assert!(e.iter().any(|e| e.path == "layers.other.pad.a.key"));
}
#[test]
fn replace_config_releases_and_counts() {
    let mut c = padmap_core::parse(&std::fs::read_to_string(ENGINE).unwrap()).unwrap();
    c.0["layers"]["base"]["pad"]["b"] = json!({"key":"Ctrl+E"});
    let mut engine = padmap_core::Engine::new(c.clone());
    let a = engine.input("pad", padmap_core::Input::button("a", 1.0), 0.0);
    assert_eq!(a.len(), 2);
    let b = engine.input("pad", padmap_core::Input::button("b", 1.0), 1.0);
    assert_eq!(b.len(), 1);
    let releases = engine.replace_config(c, 2.0);
    assert_eq!(releases.len(), 3);
    assert!(releases.iter().all(|e| e.event["value"] == 0));
    assert!(engine.release_all(3.0).is_empty());
}
#[test]
fn c1_complex_key_regression() {
    let text = "version: 1\ndevices: {pad: {kind: gamepad, match: {name: x}}}\nlayers: {base: {}}\n? [a, b]\n: value\n";
    assert!(
        std::panic::catch_unwind(|| padmap_core::parse(text))
            .unwrap()
            .is_err()
    );
}
#[test]
fn c1_evdev_extended_names_regression() {
    let text = std::fs::read_to_string(ENGINE)
        .unwrap()
        .replace("key: E", "key: Assistant");
    assert!(padmap_core::parse(&text).is_ok());
}

#[test]
fn c6_errors() {
    for (fixture, paths, choice, hint) in [
        (
            "broken",
            vec![
                "apps[1].layer",
                "layers.base.pad.dpad_up.key",
                "layers.base.pad.x.kye",
            ],
            "",
            "",
        ),
        (
            "error-unknown-field",
            vec!["layers.base.pad.x.kye"],
            "key",
            "key",
        ),
        (
            "error-unknown-layer",
            vec!["layers.base.pad.x.layer"],
            "base",
            "base",
        ),
        (
            "error-unknown-key",
            vec!["layers.base.pad.x.key"],
            "Up",
            "Up",
        ),
        (
            "error-unknown-mouse",
            vec!["layers.base.pad.x.mouse"],
            "left",
            "left",
        ),
        (
            "error-unknown-input",
            vec!["layers.base.pad.dpad_upp"],
            "dpad_up",
            "dpad_up",
        ),
        ("error-wrong-type", vec!["layers.base.pad.x.key"], "", ""),
        (
            "error-curve-order",
            vec!["layers.base.pad.right_stick.pointer.curve_px_per_s.points[1][0]"],
            "",
            "",
        ),
    ] {
        let file = format!(
            "{}/tests/fixtures/{fixture}.yaml",
            env!("CARGO_MANIFEST_DIR")
        );
        let (code, output) = run(&["check", &file], &[]);
        assert_eq!(code, 2);
        let errors = output[0]["errors"].as_array().unwrap();
        assert_eq!(errors.len(), paths.len(), "{fixture}: {errors:?}");
        for path in paths {
            let e = errors.iter().find(|e| e["path"] == path).unwrap();
            assert!(
                e["message"].as_str().unwrap().chars().count() < 200,
                "{fixture}"
            );
            assert!(e["line"].as_u64().unwrap() > 0);
            assert!(e["column"].as_u64().unwrap() > 0);
            if !choice.is_empty() {
                let expected = e["expected"].as_array().unwrap();
                assert!(expected.len() <= 20);
                assert_eq!(expected[0], choice);
                assert_eq!(e["hint"], format!("did you mean {hint:?}?"));
            }
        }
        if fixture == "broken" {
            for (path, line, column, bad, best) in [
                ("layers.base.pad.x.kye", 23, 11, "kye", "key"),
                ("layers.base.pad.dpad_up.key", 29, 17, "Upp", "Up"),
                ("apps[1].layer", 94, 29, "satisfactroy", "satisfactory"),
            ] {
                let e = errors.iter().find(|e| e["path"] == path).unwrap();
                assert_eq!(e["line"], line);
                assert_eq!(e["column"], column);
                assert!(e["message"].as_str().unwrap().contains(bad));
                assert_eq!(e["expected"][0], best);
                assert_eq!(e["hint"], format!("did you mean {best:?}?"));
            }
        }
        if fixture == "error-unknown-key" {
            assert_eq!(
                errors[0]["message"],
                "unknown key name \"Upp\" in chord \"Upp\""
            );
        }
    }
}

#[test]
fn release_all_cancels_held_layer() {
    let c = padmap_core::parse(&std::fs::read_to_string(ENGINE).unwrap()).unwrap();
    let mut engine = padmap_core::Engine::new(c);
    engine.input("pad", padmap_core::Input::button("y", 1.0), 0.0);
    assert_eq!(engine.active_layer(), "other");
    // Disable or device loss discards the eventual physical release.
    engine.release_all(1.0);
    assert_eq!(engine.active_layer(), "base");
    engine.input("pad", padmap_core::Input::button("a", 1.0), 2.0);
    assert!(
        engine
            .release_all(3.0)
            .iter()
            .any(|e| e.event["code"] == "KEY_W")
    );
}

#[test]
fn idle_motion_does_not_need_ticks() {
    let c = padmap_core::parse(&std::fs::read_to_string(ENGINE).unwrap()).unwrap();
    let mut e = padmap_core::Engine::new(c);
    assert!(!e.needs_tick());
    e.input(
        "pad",
        padmap_core::Input::stick("right_stick", 0.5, 0.0),
        0.0,
    );
    assert!(e.needs_tick());
    e.tick(4.0);
    e.input(
        "pad",
        padmap_core::Input::stick("right_stick", 0.0, 0.0),
        4.0,
    );
    assert!(!e.needs_tick());
    e.set_app(Some("effects"), 4.0);
    e.input("pad", padmap_core::Input::button("rt", 1.0), 4.0);
    e.tick(8.0);
    e.input("pad", padmap_core::Input::button("rt", 0.0), 8.0);
    assert!(e.needs_tick());
    for t in (12..3000).step_by(4) {
        e.tick(f64::from(t));
    }
    assert!(!e.needs_tick());
}

#[test]
fn workspace_members_inherit_metadata() {
    for member in ["padmap", "padmap-core", "padmap-linux"] {
        let manifest = std::fs::read_to_string(format!(
            "{}/../{member}/Cargo.toml",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        assert!(manifest.contains("repository.workspace = true"));
        assert!(manifest.contains("rust-version.workspace = true"));
    }
}

#[test]
fn legacy_wheel_crosses_each_120_units_across_ticks() {
    for (app, events) in [
        ("base", vec![button(0, "rt", 0.13), end(2000)]),
        ("scroll", vec![stick(0, "left_stick", 0.61, 0.0), end(2000)]),
    ] {
        let output = sim(app, &events);
        let horizontal = app == "scroll";
        let hi = if horizontal {
            "REL_HWHEEL_HI_RES"
        } else {
            "REL_WHEEL_HI_RES"
        };
        let lo = if horizontal {
            "REL_HWHEEL"
        } else {
            "REL_WHEEL"
        };
        let mut accumulated = 0_i64;
        let mut steps = 0_i64;
        for event in output {
            if event["code"] == hi {
                accumulated += event["value"].as_i64().unwrap();
            }
            if event["code"] == lo {
                steps += event["value"].as_i64().unwrap();
                assert_eq!(steps, accumulated / 120);
            }
        }
        assert_eq!(steps, accumulated / 120);
    }
}

/// Drives the engine the way the daemon does: no tick while `needs_tick` is false, and the clock
/// resumes from the wake time.
fn daemon_ticks(engine: &mut padmap_core::Engine, from: f64, to: f64) -> i64 {
    let mut moved = 0;
    let mut t = from;
    while t < to {
        t += 4.0;
        if !engine.needs_tick() {
            engine.resume_clock(t);
            continue;
        }
        for o in engine.tick(t) {
            if o.event["code"] == "REL_X" {
                moved += o.event["value"].as_i64().unwrap();
            }
        }
    }
    moved
}

#[test]
fn edge_timer_restarts_after_rest_without_ticks() {
    let mut c = padmap_core::parse(&std::fs::read_to_string(ENGINE).unwrap()).unwrap();
    c.0["layers"]["base"]["pad"]["right_stick"] = json!({"pointer":{
        "curve_px_per_s":{"power":1,"min":0,"max":100},
        "edge":{"from":0.9,"after_ms":100,"ramp_ms":200,"max_factor":2}}});
    let mut engine = padmap_core::Engine::new(c);
    let stick = |x| padmap_core::Input::stick("right_stick", x, 0.0);
    engine.input("pad", stick(1.0), 0.0);
    // Held at the edge for a second: the boost is fully on (200 px/s).
    assert!(daemon_ticks(&mut engine, 0.0, 1000.0) > 150);
    engine.input("pad", stick(0.0), 1000.0);
    assert_eq!(daemon_ticks(&mut engine, 1000.0, 2000.0), 0);
    // A new push to the edge waits `after_ms` again: 80 ms at 100 px/s is 8 px, not 16.
    engine.input("pad", stick(1.0), 2000.0);
    let early = daemon_ticks(&mut engine, 2000.0, 2080.0);
    assert!(
        early <= 9,
        "boost carried over from the previous push: {early} px in 80 ms"
    );
}

#[test]
fn first_tick_after_idle_counts_from_the_input() {
    // The daemon resumes the clock before it waits, and an idle wait lasts up to a second.
    let mut c = padmap_core::parse(&std::fs::read_to_string(ENGINE).unwrap()).unwrap();
    c.0["layers"]["base"]["pad"]["right_stick"] = json!({"pointer":{
        "curve_px_per_s":{"power":1,"min":0,"max":100},
        "edge":{"from":0.9,"after_ms":100,"ramp_ms":200,"max_factor":2}}});
    let mut engine = padmap_core::Engine::new(c);
    let stick = |x| padmap_core::Input::stick("right_stick", x, 0.0);
    let moved = |engine: &mut padmap_core::Engine, from: f64, to: f64| {
        let mut moved = 0;
        let mut t = from;
        while t < to {
            t += 4.0;
            for o in engine.tick(t) {
                if o.event["code"] == "REL_X" {
                    moved += o.event["value"].as_i64().unwrap();
                }
            }
        }
        moved
    };
    engine.resume_clock(0.0);
    assert!(!engine.needs_tick());
    engine.input("pad", stick(0.5), 900.0);
    // 100 ms at 50 px/s is 5 px; counting from the last wake would give 50.
    let half = moved(&mut engine, 900.0, 1000.0);
    assert!(half <= 6, "{half} px in the first 100 ms at half tilt");
    engine.input("pad", stick(0.0), 1000.0);
    engine.resume_clock(1000.0);
    engine.input("pad", stick(1.0), 1900.0);
    // 80 ms at 100 px/s, before the edge boost starts.
    let full = moved(&mut engine, 1900.0, 1980.0);
    assert!(full <= 9, "{full} px in the first 80 ms at full tilt");
}
