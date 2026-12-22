use std::path::{Path, PathBuf};

/// `%LOCALAPPDATA%\prammm`: audio, models, queue and logs. Not synced by OneDrive.
#[cfg(windows)]
pub fn local_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA is not set");
    app_dir(&PathBuf::from(base))
}

/// `~/Library/Application Support/prammm` on macOS: audio, models, queue, logs and settings.
#[cfg(not(windows))]
pub fn local_dir() -> PathBuf {
    let base = dirs::data_local_dir().expect("no home folder");
    app_dir(&base)
}

/// `<base>\prammm`. Prammm used to be called Scribe: the first time, `<base>\scribe` is renamed
/// to it. If that fails (a file in it is open), the old folder is used until the next start.
pub fn app_dir(base: &Path) -> PathBuf {
    let new = base.join("prammm");
    let old = base.join("scribe");
    if !new.exists() && old.is_dir() && std::fs::rename(&old, &new).is_err() && !new.exists() {
        return old;
    }
    new
}

pub fn models_dir() -> PathBuf {
    local_dir().join("models")
}

pub fn audio_dir() -> PathBuf {
    local_dir().join("audio")
}

/// Left by the tray's Quit: the meetings window closes too.
pub fn ui_quit_flag() -> PathBuf {
    local_dir().join("ui-quit")
}

#[cfg(test)]
mod tests {
    use super::app_dir;

    #[test]
    fn moves_the_scribe_folder_once() {
        let base = std::env::temp_dir().join(format!("prammm-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("scribe").join("audio")).unwrap();
        assert_eq!(app_dir(&base), base.join("prammm"));
        assert!(base.join("prammm").join("audio").is_dir());
        assert!(!base.join("scribe").exists());
        // A later Scribe folder is left alone.
        std::fs::create_dir_all(base.join("scribe")).unwrap();
        assert_eq!(app_dir(&base), base.join("prammm"));
        assert!(base.join("scribe").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
