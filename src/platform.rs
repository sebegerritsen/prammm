//! What differs between Windows and macOS outside the audio code: program names, opening
//! files for the user, and starting helper processes quietly in the background.

use std::path::{Path, PathBuf};
use std::process::Command;

/// `prammm.exe` on Windows, `prammm` on macOS.
pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// A Prammm program in the same folder as this one (on macOS: the app's `Contents/MacOS`).
pub fn sibling_exe(name: &str) -> PathBuf {
    let file = exe_name(name);
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(&file)))
        .unwrap_or_else(|| PathBuf::from(file))
}

pub trait Background {
    /// No console window on Windows.
    fn hidden(&mut self) -> &mut Self;
    /// No console window, and below normal priority so a call or the user's work comes first.
    fn hidden_low_priority(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl Background for Command {
    fn hidden(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        self.creation_flags(CREATE_NO_WINDOW)
    }

    fn hidden_low_priority(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        self.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
    }
}

#[cfg(unix)]
impl Background for Command {
    fn hidden(&mut self) -> &mut Self {
        self
    }

    fn hidden_low_priority(&mut self) -> &mut Self {
        use std::os::unix::process::CommandExt;
        // SAFETY: setpriority is async-signal-safe and touches only the new process.
        unsafe {
            self.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                Ok(())
            })
        }
    }
}

/// Opens a file or folder with its usual app (Explorer, Finder, the markdown editor...).
pub fn open(path: &Path) {
    let program = if cfg!(windows) { "explorer" } else { "open" };
    let _ = Command::new(program).arg(path).spawn();
}

/// Shows a file selected in its folder.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("open").arg("-R").arg(path).spawn();
    }
}

/// Opens a text file (the settings, the log) in a plain text editor.
pub fn edit_text(path: &Path) -> std::io::Result<()> {
    let mut command = if cfg!(windows) {
        Command::new("notepad")
    } else {
        let mut open = Command::new("open");
        open.arg("-t");
        open
    };
    command.arg(path).spawn().map(|_| ())
}

/// The name of the PC or Mac, in the words the user sees ("this PC" / "this Mac").
pub const THIS_COMPUTER: &str = if cfg!(target_os = "macos") { "this Mac" } else { "this PC" };

/// Shows a notification. On Windows the tray uses toasts; this is the macOS version.
#[cfg(target_os = "macos")]
pub fn notify(message: &str) {
    // AppleScript strings: escape backslashes and quotes.
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let script = format!("display notification {} with title \"Prammm\"", quoted(message));
    if let Err(e) = Command::new("osascript").arg("-e").arg(script).spawn() {
        log::error!("notification failed: {e}");
    }
}
