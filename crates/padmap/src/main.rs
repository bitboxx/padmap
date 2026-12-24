use clap::{Parser, Subcommand};
use padmap_core::{Config, Engine, Input};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead},
    path::PathBuf,
};
#[derive(Parser)]
#[command(name = "padmap", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    Check {
        file: Option<PathBuf>,
    },
    Resolve {
        #[arg(long)]
        app: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    Curve {
        #[arg(long)]
        input: String,
        #[arg(long, allow_hyphen_values = true)]
        at: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    Simulate {
        #[arg(long)]
        app: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    Schema,
    Start {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        foreground: bool,
    },
    Stop,
    Enable,
    Disable,
    Reload,
    Status,
    Devices,
}
fn print(v: Value) {
    println!("{v}");
}
fn fail(code: i32, v: Value) -> ! {
    print(v);
    std::process::exit(code)
}
fn default_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("padmap/config.yaml")
}
fn load(path: Option<PathBuf>) -> Config {
    let path = path.unwrap_or_else(default_path);
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| fail(1, json!({"ok":false,"error":e.to_string()})));
    padmap_core::parse(&text).unwrap_or_else(|errors| fail(2, json!({"ok":false,"errors":errors})))
}
#[cfg(target_os = "linux")]
mod daemon;
fn main() {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                print(json!({"ok":true,"message":e.to_string()}));
                return;
            }
            fail(1, json!({"ok":false,"error":e.to_string()}));
        }
    };
    match cli.command {
        Some(Command::Schema) => print(padmap_core::schema()),
        Some(Command::Check { file }) => {
            load(file);
            print(json!({"ok":true}));
        }
        Some(Command::Resolve { app, config }) => print(load(config).resolve(Some(&app))),
        Some(Command::Curve { input, at, config }) => {
            let c = load(config);
            let mut values = vec![];
            for s in at.split(',') {
                let x=s.parse::<f64>().ok().filter(|x|x.is_finite()&&(0.0..=1.0).contains(x)).unwrap_or_else(||fail(1,json!({"ok":false,"error":"--at values must be finite numbers in 0..1"})));
                let v = c.curve(&input, x).unwrap_or_else(|| {
                    fail(
                        1,
                        json!({"ok":false,"error":"input path does not name a curve"}),
                    )
                });
                values.push(json!({"input":x,"rate":v}));
            }
            print(json!({"input":input,"values":values}));
        }
        Some(Command::Simulate { app, config }) => simulate(load(config), &app),
        command => {
            #[cfg(target_os = "linux")]
            daemon::cli(command);
            #[cfg(not(target_os = "linux"))]
            {
                let _ = command;
                fail(1, json!({"ok":false,"error":"daemon requires Linux"}));
            }
        }
    }
}
fn emit(events: Vec<padmap_core::Output>) {
    for e in events {
        println!("{}", serde_json::to_string(&e).unwrap());
    }
}
fn bad_line(line: usize, message: &str) -> ! {
    fail(
        1,
        json!({"ok":false,"error":message,"path":format!("stdin[{line}]"),"line":line,"column":1}),
    )
}
fn simulate(config: Config, app: &str) {
    // Validate the complete virtual timeline before emitting anything.
    let mut events = vec![];
    let mut previous = 0.0;
    let mut ended = false;
    for (i, line) in io::stdin().lock().lines().enumerate() {
        let n = i + 1;
        let line = line.unwrap_or_else(|_| bad_line(n, "cannot read stdin"));
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| bad_line(n, "invalid JSON"));
        let t = v["t_ms"]
            .as_f64()
            .filter(|t| t.is_finite() && *t >= previous)
            .unwrap_or_else(|| bad_line(n, "t_ms must be nonnegative and nondecreasing"));
        previous = t;
        if ended {
            bad_line(n, "events after end");
        }
        let Some(o) = v.as_object() else {
            bad_line(n, "expected object");
        };
        let allowed = if v.get("app").is_some() {
            vec!["t_ms", "app"]
        } else if v.get("end").is_some() {
            vec!["t_ms", "end"]
        } else {
            vec!["t_ms", "device", "input", "value", "x", "y"]
        };
        if o.keys().any(|k| !allowed.contains(&k.as_str())) {
            bad_line(n, "unknown event field");
        }
        if v.get("app").is_some() {
            if !v["app"].is_string() && !v["app"].is_null() {
                bad_line(n, "app must be string or null");
            }
        } else if v.get("end").is_some() {
            if v["end"] != true {
                bad_line(n, "end must be true");
            }
            ended = true;
        } else {
            let device = v["device"]
                .as_str()
                .unwrap_or_else(|| bad_line(n, "device must be a string"));
            let kind = config.0["devices"][device]["kind"]
                .as_str()
                .unwrap_or_else(|| bad_line(n, "unknown device"));
            let input = v["input"]
                .as_str()
                .unwrap_or_else(|| bad_line(n, "input must be a string"));
            if kind=="gamepad"&&!"a b x y lb rb back start guide ls rs dpad_up dpad_down dpad_left dpad_right lt rt left_stick right_stick".split_whitespace().any(|s|s==input){bad_line(n,"unknown gamepad input");}
            if kind == "keys" && padmap_core::config::key_code(input).is_none() {
                bad_line(n, "unknown evdev key");
            }
            let stick = kind == "gamepad" && input.ends_with("stick");
            if stick {
                for k in ["x", "y"] {
                    if !v[k].as_f64().is_some_and(|x| (-1.0..=1.0).contains(&x)) {
                        bad_line(n, "stick axes must be in -1..1");
                    }
                }
                if v.get("value").is_some() {
                    bad_line(n, "stick cannot have value");
                }
            } else {
                let x = v["value"]
                    .as_f64()
                    .unwrap_or_else(|| bad_line(n, "value is required"));
                if !(0.0..=1.0).contains(&x)
                    || (!(kind == "gamepad" && (input == "lt" || input == "rt"))
                        && x != 0.0
                        && x != 1.0)
                {
                    bad_line(n, "invalid input value");
                }
                if v.get("x").is_some() || v.get("y").is_some() {
                    bad_line(n, "non-stick cannot have axes");
                }
            }
        }
        events.push(v);
    }
    let end = if ended { previous } else { previous + 1000.0 };
    let hz = config.tick_hz();
    let mut engine = Engine::new(config);
    emit(engine.set_app(Some(app), 0.0));
    let mut tick = 1_u64;
    for e in events {
        let t = e["t_ms"].as_f64().unwrap();
        // At a shared timestamp, integrate the preceding interval before applying the input.
        while tick as f64 * 1000.0 / hz <= t {
            emit(engine.tick(tick as f64 * 1000.0 / hz));
            tick += 1;
        }
        if e.get("app").is_some() {
            emit(engine.set_app(e["app"].as_str(), t));
        } else if e.get("end").is_none() {
            let input: Input = serde_json::from_value(e.clone()).unwrap();
            emit(engine.input(e["device"].as_str().unwrap(), input, t));
        }
    }
    while tick as f64 * 1000.0 / hz <= end {
        emit(engine.tick(tick as f64 * 1000.0 / hz));
        tick += 1;
    }
    emit(engine.release_all(end));
}
