//! Core Audio's process list (macOS 14 and later): a call runs while a meeting app records a mic.

use anyhow::Result;

use super::{Call, ProcessTable, app_for_bundle, watched};
use crate::coreaudio::{self as ca, AudioProcess};

/// The watched app that records a mic right now (a meeting app before a browser), and which mic.
pub fn poll(_table: &mut ProcessTable, watch_apps: &[String]) -> Result<Call> {
    let processes = ca::processes()?;
    let holding: Vec<(&AudioProcess, &'static super::MeetingApp)> = processes
        .iter()
        .filter(|p| p.running_input)
        .filter_map(|p| app_for_bundle(&p.bundle_id).filter(|app| watched(app, watch_apps)).map(|app| (p, app)))
        .collect();
    let Some(app) = holding
        .iter()
        .map(|(_, app)| *app)
        .min_by_key(|app| app.browser)
    else {
        return Ok(Call::default());
    };
    let mic_device_id = holding
        .iter()
        .filter(|(_, a)| *a == app)
        .flat_map(|(p, _)| p.input_devices())
        .find_map(|device| ca::uid(device).ok());
    Ok(Call {
        mic_device_id,
        output_device_id: None,
        app: Some(app),
    })
}

/// The processes that record or play audio right now, for `prammm doctor watch`.
pub fn describe() -> Result<Vec<String>> {
    Ok(ca::processes()?
        .into_iter()
        .filter(|p| p.running_input || p.running_output)
        .map(|p| {
            format!(
                "{}{} pid {:<6} {}{}",
                if p.running_input { "mic " } else { "    " },
                if p.running_output { "play" } else { "    " },
                p.pid,
                if p.bundle_id.is_empty() { "?" } else { &p.bundle_id },
                app_for_bundle(&p.bundle_id).map(|a| format!("  [{}]", a.name)).unwrap_or_default(),
            )
        })
        .collect())
}
