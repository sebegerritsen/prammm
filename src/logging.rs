//! File log in `%LOCALAPPDATA%\prammm\logs\prammm.log` (macOS: in `~/Library/Application
//! Support/prammm/logs`).
//! Only ids, timings, device names and errors go here: never meeting titles or transcript text.

use std::fs::{self, OpenOptions};
use std::path::PathBuf;

use anyhow::Result;
use simplelog::{ConfigBuilder, LevelFilter, WriteLogger};

pub fn log_path() -> PathBuf {
    crate::paths::local_dir().join("logs").join("prammm.log")
}

pub fn init() -> Result<()> {
    let path = log_path();
    fs::create_dir_all(path.parent().expect("log dir"))?;
    // Keep the log small: start over once it passes 5 MB.
    if fs::metadata(&path).map(|m| m.len() > 5_000_000).unwrap_or(false) {
        let _ = fs::rename(&path, path.with_extension("log.old"));
    }
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let config = ConfigBuilder::new()
        .set_time_offset_to_local()
        .unwrap_or_else(|b| b)
        .set_target_level(LevelFilter::Off)
        .add_filter_allow_str("prammm")
        .build();
    WriteLogger::init(LevelFilter::Info, config, file)?;
    Ok(())
}
