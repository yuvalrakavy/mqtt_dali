//! mqtt_dali v2, on the shared BridgeKit process runtime.
fn main() -> std::process::ExitCode {
    start_delay();
    mqtt_dali::daemon::run()
}

/// Debug-only test seam: a delay before daemon initialization, to reproduce a
/// delayed start of the process.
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
