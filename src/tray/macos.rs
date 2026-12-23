//! The macOS side of the tray app: a menu bar app without a Dock icon, started at login,
//! that downloads its models the first time.

use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use log::{info, warn};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSEventMask};
use objc2_foundation::NSDefaultRunLoopMode;

use prammm::update::app_bundle;
use prammm::{paths, tr};

pub const CAN_DOWNLOAD_MODELS: bool = true;

/// Held for the life of the tray: None when another tray already runs.
pub fn single_instance() -> Result<Option<File>> {
    let dir = paths::local_dir();
    std::fs::create_dir_all(&dir)?;
    let file = File::create(dir.join("tray.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Sets up the app on the main thread before the menu bar icon is made, and starts Prammm at
/// login when it runs from an app bundle.
pub fn init() {
    let mtm = MainThreadMarker::new().expect("the tray runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    if let Some(bundle) = app_bundle()
        && let Err(e) = start_at_login(&bundle)
    {
        warn!("cannot set up the start at login: {e:#}");
    }
}

/// Handles the events waiting for the menu bar icon and its menu, without blocking.
pub fn pump_messages() {
    let mtm = MainThreadMarker::new().expect("the tray runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    loop {
        // SAFETY: the main-thread run loop mode, valid for the life of the process.
        let mode = unsafe { NSDefaultRunLoopMode };
        let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(NSEventMask::Any, None, mode, true);
        match event {
            Some(event) => app.sendEvent(&event),
            None => break,
        }
    }
}

pub fn notify(message: &str) {
    prammm::platform::notify(message);
}

pub fn confirm(question: &str) -> bool {
    let (yes, no) = (tr!("Yes", "Ja"), tr!("No", "Nee"));
    rfd::MessageDialog::new()
        .set_title("Prammm")
        .set_description(question)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(yes.clone(), no))
        .set_level(rfd::MessageLevel::Warning)
        .show()
        == rfd::MessageDialogResult::Custom(yes)
}

/// A LaunchAgent that opens the app at login. Rewritten when the app moved.
fn start_at_login(bundle: &std::path::Path) -> Result<()> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home folder"))?;
    let agents = home.join("Library").join("LaunchAgents");
    let path = agents.join("com.prammm.tray.plist");
    let escaped = bundle
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.prammm.tray</string>
    <key>ProgramArguments</key>
    <array>
        <string>/usr/bin/open</string>
        <string>-g</string>
        <string>{escaped}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
</dict>
</plist>
"#
    );
    if std::fs::read_to_string(&path).ok().as_deref() == Some(plist.as_str()) {
        return Ok(());
    }
    std::fs::create_dir_all(&agents)?;
    std::fs::write(&path, plist)?;
    info!("Prammm starts at login ({})", path.display());
    Ok(())
}

/// The speech model is the one transcription can't do without.
pub fn models_missing() -> bool {
    !paths::models_dir()
        .join("parakeet-tdt-0.6b-v3")
        .join("encoder.int8.onnx")
        .is_file()
}

/// The download script runs from the app, and a second one next to it would damage the files.
pub fn downloading_models() -> bool {
    DOWNLOADING.load(Ordering::SeqCst)
}

/// The meetings window holds this lock while it is open.
pub fn window_open() -> bool {
    File::options()
        .write(true)
        .open(paths::local_dir().join("ui.lock"))
        .is_ok_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

static DOWNLOADING: AtomicBool = AtomicBool::new(false);

/// Runs `fetch-models.sh` (in the app's Resources) in the background, with its output in
/// the logs folder, and says when it is done. Running it again resumes the download.
pub fn download_models() {
    let script = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("Resources").join("fetch-models.sh")))
        .filter(|s| s.is_file());
    let Some(script) = script else {
        notify(&tr!("The download script is missing; install Prammm again.", "Het downloadscript ontbreekt; installeer Prammm opnieuw."));
        return;
    };
    if DOWNLOADING.swap(true, Ordering::SeqCst) {
        notify(&tr!("The models are already being downloaded.", "De modellen worden al gedownload."));
        return;
    }
    let log_path = paths::local_dir().join("logs").join("models-download.log");
    let spawned = log_path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| File::create(&log_path))
        .and_then(|log| {
            std::process::Command::new("/bin/bash")
                .arg(&script)
                .stdin(std::process::Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()
        });
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            DOWNLOADING.store(false, Ordering::SeqCst);
            warn!("cannot start the model download: {e}");
            notify(&tr!("Could not start the model download (see the log).", "De download van de modellen is niet gestart (zie het logboek)."));
            return;
        }
    };
    info!("downloading the models; progress in {}", log_path.display());
    std::thread::spawn(move || {
        let ok = child.wait().is_ok_and(|s| s.success());
        DOWNLOADING.store(false, Ordering::SeqCst);
        if ok {
            info!("models downloaded");
            notify(&tr!("Prammm's models are ready.", "De modellen van Prammm zijn klaar."));
        } else {
            warn!("the model download failed; see {}", log_path.display());
            notify(&tr!("The model download stopped. Choose Download models in Prammm's menu to resume.", "De download is gestopt. Kies Modellen downloaden in het Prammm-menu om verder te gaan."));
        }
    });
}
