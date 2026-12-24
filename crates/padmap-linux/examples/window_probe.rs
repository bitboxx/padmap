#[cfg(target_os = "linux")]
fn main() {
    use padmap_linux::window::{self, Update};
    if let Err(e) = window::run(|update| {
        let value = match update {
            Update::Global { version } => serde_json::json!({"global": true, "version": version}),
            Update::Window { id, app_id, active } => {
                serde_json::json!({"window": id, "app_id": app_id, "active": active})
            }
            Update::Active(app_id) => serde_json::json!({"active_app": app_id}),
            Update::Unavailable => serde_json::json!({"window_source": "none"}),
        };
        println!("{value}");
    }) {
        println!("{}", serde_json::json!({"error": e.to_string()}));
        std::process::exit(1);
    }
}
#[cfg(not(target_os = "linux"))]
fn main() {}
