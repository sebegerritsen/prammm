//! Tells when a call is running in a meeting app, and on which devices: from WASAPI's audio
//! sessions on Windows, from Core Audio's process list on macOS. A call runs while a meeting
//! app holds a mic.

use sysinfo::{Pid, ProcessesToUpdate, System};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

/// Teams' process name (only used to find its windows).
#[cfg(windows)]
pub const TEAMS_EXE: &str = "ms-teams.exe";
#[cfg(not(windows))]
pub const TEAMS_EXE: &str = "MSTeams";

/// An app whose hold on the mic means a call.
#[derive(Debug, PartialEq, Eq)]
pub struct MeetingApp {
    /// Shown to the user ("Recording this Zoom call").
    pub name: &'static str,
    /// The name in `config.toml`'s `watch_apps`; all browsers share "Browsers".
    pub setting: &'static str,
    /// Windows: process names, compared without case.
    pub exes: &'static [&'static str],
    /// macOS: bundle id prefixes, compared without case (helpers share the prefix).
    pub bundles: &'static [&'static str],
    /// Browsers hold the mic for other things too, so Prammm only offers to record.
    pub browser: bool,
}

/// The names `watch_apps` knows, in the order the settings screen shows them.
pub const APP_SETTINGS: &[&str] = &["Teams", "Zoom", "Webex", "Slack", "Browsers"];

pub const APPS: &[MeetingApp] = &[
    MeetingApp {
        name: "Teams",
        setting: "Teams",
        exes: &["ms-teams.exe", "teams.exe"],
        bundles: &["com.microsoft.teams"],
        browser: false,
    },
    MeetingApp {
        name: "Zoom",
        setting: "Zoom",
        exes: &["zoom.exe"],
        bundles: &["us.zoom.xos"],
        browser: false,
    },
    MeetingApp {
        name: "Webex",
        setting: "Webex",
        exes: &["ciscocollabhost.exe", "webexmta.exe", "atmgr.exe", "webex.exe", "ciscowebexstart.exe"],
        bundles: &["cisco-systems.spark", "com.webex.meetingmanager", "com.cisco.webex"],
        browser: false,
    },
    MeetingApp {
        name: "Slack",
        setting: "Slack",
        exes: &["slack.exe"],
        bundles: &["com.tinyspeck.slackmacgap"],
        browser: false,
    },
    MeetingApp {
        name: "Chrome",
        setting: "Browsers",
        exes: &["chrome.exe"],
        bundles: &["com.google.chrome"],
        browser: true,
    },
    MeetingApp {
        name: "Edge",
        setting: "Browsers",
        exes: &["msedge.exe"],
        bundles: &["com.microsoft.edgemac"],
        browser: true,
    },
    MeetingApp {
        name: "Firefox",
        setting: "Browsers",
        exes: &["firefox.exe"],
        bundles: &["org.mozilla.firefox"],
        browser: true,
    },
    MeetingApp {
        name: "Brave",
        setting: "Browsers",
        exes: &["brave.exe"],
        bundles: &["com.brave.browser"],
        browser: true,
    },
    MeetingApp {
        name: "Arc",
        setting: "Browsers",
        exes: &["arc.exe"],
        bundles: &["company.thebrowser.browser"],
        browser: true,
    },
    MeetingApp {
        name: "Safari",
        setting: "Browsers",
        exes: &[],
        // Safari's pages use the mic through WebKit's GPU process.
        bundles: &["com.apple.safari", "com.apple.webkit.gpu"],
        browser: true,
    },
];

/// The meeting app a Windows process name belongs to.
pub fn app_for_exe(exe: &str) -> Option<&'static MeetingApp> {
    APPS.iter().find(|app| app.exes.iter().any(|e| e.eq_ignore_ascii_case(exe)))
}

/// The meeting app a macOS bundle id belongs to.
pub fn app_for_bundle(bundle_id: &str) -> Option<&'static MeetingApp> {
    let id = bundle_id.to_ascii_lowercase();
    APPS.iter().find(|app| app.bundles.iter().any(|b| id.starts_with(b)))
}

/// Whether `watch_apps` (from `config.toml`) includes this app.
pub fn watched(app: &MeetingApp, watch_apps: &[String]) -> bool {
    watch_apps.iter().any(|w| w.eq_ignore_ascii_case(app.setting))
}

/// The call right now, and its devices. On Windows: endpoint ids. On macOS: the mic's device
/// UID; the others are recorded from everything played, so there is no output device.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    pub mic_device_id: Option<String>,
    pub output_device_id: Option<String>,
    /// The watched app that holds a mic. A native app wins over a browser.
    pub app: Option<&'static MeetingApp>,
}

impl Call {
    /// A watched app holds a mic.
    pub fn in_call(&self) -> bool {
        self.app.is_some()
    }

    /// A meeting app (not a browser) holds a mic: Prammm records by itself.
    pub fn records_by_itself(&self) -> bool {
        self.app.is_some_and(|app| !app.browser)
    }

    /// A browser holds a mic: Prammm offers to record.
    pub fn in_browser(&self) -> bool {
        self.app.is_some_and(|app| app.browser)
    }

    pub fn app_name(&self) -> &'static str {
        self.app.map_or("", |app| app.name)
    }
}

pub struct ProcessTable {
    sys: System,
}

impl Default for ProcessTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessTable {
    pub fn new() -> Self {
        Self { sys: System::new() }
    }

    pub fn refresh(&mut self) {
        self.sys.refresh_processes(ProcessesToUpdate::All, true);
    }

    /// Refreshes only these processes: cheap enough to run every poll.
    pub fn refresh_pids(&mut self, pids: &[u32]) {
        let pids: Vec<Pid> = pids.iter().map(|p| Pid::from_u32(*p)).collect();
        self.sys.refresh_processes(ProcessesToUpdate::Some(&pids), true);
    }

    pub fn name(&self, pid: u32) -> Option<String> {
        self.sys
            .process(Pid::from_u32(pid))
            .map(|p| p.name().to_string_lossy().into_owned())
    }

    /// True when `pid` is ms-teams.exe or a descendant of it (webview children, media hosts).
    pub fn in_teams_tree(&self, pid: u32) -> bool {
        let mut current = Pid::from_u32(pid);
        for _ in 0..6 {
            let Some(process) = self.sys.process(current) else {
                return false;
            };
            if process.name().eq_ignore_ascii_case(TEAMS_EXE) {
                return true;
            }
            match process.parent() {
                Some(parent) => current = parent,
                None => return false,
            }
        }
        false
    }

    /// Known ms-teams.exe process ids (the owners of Teams' windows).
    pub fn teams_pids(&self) -> std::collections::HashSet<u32> {
        self.pids_named(&[TEAMS_EXE])
    }

    /// The ids of the processes with one of these names (an app's windows' owners).
    pub fn pids_named(&self, names: &[&str]) -> std::collections::HashSet<u32> {
        self.sys
            .processes()
            .values()
            .filter(|p| names.iter().any(|n| p.name().eq_ignore_ascii_case(n)))
            .map(|p| p.pid().as_u32())
            .collect()
    }

    /// The top ms-teams.exe process: the one whose parent is not ms-teams.exe.
    /// Process loopback with `include_tree` must target this one.
    pub fn teams_root_pid(&self) -> Option<u32> {
        self.sys
            .processes()
            .values()
            .filter(|p| p.name().eq_ignore_ascii_case(TEAMS_EXE))
            .find(|p| {
                p.parent()
                    .and_then(|parent| self.sys.process(parent))
                    .is_none_or(|parent| !parent.name().eq_ignore_ascii_case(TEAMS_EXE))
            })
            .map(|p| p.pid().as_u32())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_by_exe_and_bundle() {
        assert_eq!(app_for_exe("MS-Teams.exe").map(|a| a.name), Some("Teams"));
        assert_eq!(app_for_exe("Zoom.exe").map(|a| a.name), Some("Zoom"));
        assert!(app_for_exe("chrome.exe").is_some_and(|a| a.browser));
        assert_eq!(app_for_exe("msedgewebview2.exe"), None);
        assert_eq!(app_for_bundle("com.microsoft.teams2.helper").map(|a| a.name), Some("Teams"));
        assert_eq!(app_for_bundle("us.zoom.xos").map(|a| a.name), Some("Zoom"));
        assert_eq!(app_for_bundle("com.google.Chrome.helper").map(|a| a.name), Some("Chrome"));
        assert_eq!(app_for_bundle("com.microsoft.Outlook"), None);
    }

    #[test]
    fn every_app_has_a_setting() {
        for app in APPS {
            assert!(APP_SETTINGS.contains(&app.setting), "{}", app.name);
        }
    }

    #[test]
    fn watch_list() {
        let zoom = app_for_exe("zoom.exe").unwrap();
        assert!(watched(zoom, &["teams".into(), "Zoom".into()]));
        assert!(!watched(zoom, &["Teams".into()]));
        let chrome = app_for_exe("chrome.exe").unwrap();
        assert!(watched(chrome, &["Browsers".into()]));
    }
}
