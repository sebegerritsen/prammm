//! Which processes have an active WASAPI audio session, on which device.

use anyhow::Result;
use wasapi::{DeviceEnumerator, Direction, SessionState};

use super::{Call, MeetingApp, ProcessTable, app_for_exe, watched};

#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub direction: Direction,
    pub device: String,
    pub device_id: String,
    pub pid: u32,
    pub process: String,
    pub teams_tree: bool,
    pub peak: f32,
}

/// All active audio sessions on all active capture and render devices.
/// Refreshes the processes that own them in `table`.
pub fn active_sessions(table: &mut ProcessTable) -> Result<Vec<ActiveSession>> {
    let enumerator = DeviceEnumerator::new()?;
    let mut out: Vec<ActiveSession> = Vec::new();
    for direction in [Direction::Capture, Direction::Render] {
        let collection = enumerator.get_device_collection(direction)?;
        for device in &collection {
            let device = device?;
            let device_name = device.get_friendlyname().unwrap_or_default();
            let device_id = device.get_id()?;
            let manager = device.get_iaudiosessionmanager()?;
            let sessions = manager.get_audiosessionenumerator()?;
            for control in &sessions {
                let control = control?;
                if control.get_state()? != SessionState::Active {
                    continue;
                }
                let pid = control.get_process_id()?;
                let peak = control
                    .get_audiometerinformation()
                    .and_then(|m| m.get_peak_value())
                    .unwrap_or(0.0);
                out.push(ActiveSession {
                    direction,
                    device: device_name.clone(),
                    device_id: device_id.clone(),
                    pid,
                    process: String::new(),
                    teams_tree: false,
                    peak,
                });
            }
        }
    }
    // One process often owns several sessions; a repeated pid makes sysinfo drop it.
    let mut pids: Vec<u32> = out.iter().map(|s| s.pid).filter(|&p| p != 0).collect();
    pids.sort_unstable();
    pids.dedup();
    table.refresh_pids(&pids);
    if pids.iter().any(|&p| table.name(p).is_none()) {
        table.refresh();
    }
    for session in &mut out {
        session.process = match table.name(session.pid) {
            Some(name) => name,
            None if session.pid == 0 => "system".to_string(),
            None => "?".to_string(),
        };
        session.teams_tree = table.in_teams_tree(session.pid);
    }
    Ok(out)
}

impl Call {
    /// The watched app that captures a mic (a meeting app before a browser), the mic it
    /// captures, and where it plays audio. Teams' webview children only play UI sounds, and
    /// they are no meeting app, so they don't count.
    pub fn from_sessions(sessions: &[ActiveSession], watch_apps: &[String]) -> Self {
        let app_of = |s: &ActiveSession| app_for_exe(&s.process).filter(|app| watched(app, watch_apps));
        let Some(mic) = sessions
            .iter()
            .filter(|s| s.direction == Direction::Capture)
            .filter_map(|s| app_of(s).map(|app| (s, app)))
            .max_by(|(a, app_a), (b, app_b)| {
                // A meeting app wins over a browser; then the loudest.
                (!app_a.browser).cmp(&!app_b.browser).then(a.peak.total_cmp(&b.peak))
            })
        else {
            return Self::default();
        };
        let app: &'static MeetingApp = mic.1;
        let output_device_id = sessions
            .iter()
            .filter(|s| s.direction == Direction::Render && app_of(s) == Some(app))
            .max_by(|a, b| a.peak.total_cmp(&b.peak))
            .map(|s| s.device_id.clone());
        Self {
            mic_device_id: Some(mic.0.device_id.clone()),
            output_device_id,
            app: Some(app),
        }
    }
}

/// The call devices right now.
pub fn poll(table: &mut ProcessTable, watch_apps: &[String]) -> Result<Call> {
    Ok(Call::from_sessions(&active_sessions(table)?, watch_apps))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(direction: Direction, process: &str, device_id: &str, peak: f32) -> ActiveSession {
        ActiveSession {
            direction,
            device: device_id.to_string(),
            device_id: device_id.to_string(),
            pid: 1,
            process: process.to_string(),
            teams_tree: true,
            peak,
        }
    }

    fn all() -> Vec<String> {
        crate::sessions::APP_SETTINGS.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn webview_ui_sounds_are_not_a_call() {
        let call = Call::from_sessions(
            &[session(Direction::Render, "msedgewebview2.exe", "speakers", 0.5)],
            &all(),
        );
        assert!(!call.in_call());
        assert_eq!(call.output_device_id, None);
    }

    #[test]
    fn picks_teams_devices() {
        let call = Call::from_sessions(
            &[
                session(Direction::Capture, "ms-teams.exe", "mic-array", 0.1),
                session(Direction::Render, "ms-teams.exe", "speakers", 0.2),
                session(Direction::Capture, "chrome.exe", "headset", 0.9),
                session(Direction::Render, "chrome.exe", "headset", 0.9),
            ],
            &all(),
        );
        assert!(call.records_by_itself());
        assert_eq!(call.app_name(), "Teams");
        assert_eq!(call.mic_device_id.as_deref(), Some("mic-array"));
        assert_eq!(call.output_device_id.as_deref(), Some("speakers"));
    }

    #[test]
    fn zoom_and_browsers() {
        let sessions = [
            session(Direction::Capture, "Zoom.exe", "mic", 0.1),
            session(Direction::Render, "Zoom.exe", "headset", 0.2),
        ];
        let call = Call::from_sessions(&sessions, &all());
        assert_eq!(call.app_name(), "Zoom");
        assert_eq!(call.output_device_id.as_deref(), Some("headset"));
        assert!(!Call::from_sessions(&sessions, &["Teams".into()]).in_call());

        let call = Call::from_sessions(&[session(Direction::Capture, "msedge.exe", "mic", 0.1)], &all());
        assert!(call.in_browser());
        assert!(!call.records_by_itself());
        assert_eq!(call.output_device_id, None);
    }
}
