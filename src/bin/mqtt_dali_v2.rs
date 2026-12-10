//! mqtt_dali v2, on the shared BridgeKit process runtime.
fn main() -> std::process::ExitCode {
    start_delay();
    mqtt_dali::daemon::run()
}

/// Debug-only test seam: stand in for a slow exec of a just-linked binary
/// (code-signature check, page-in) by sleeping before anything else runs.
/// A release binary never examines this variable.
#[cfg(debug_assertions)]
fn start_delay() {
    if let Some(ms) = std::env::var("MQTT_DALI_V2_TEST_START_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

#[cfg(not(debug_assertions))]
fn start_delay() {}
