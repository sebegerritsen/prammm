//! Prammm: records calls (Windows and macOS), transcribes them locally and files the transcripts.

pub mod capture;
pub mod config;
#[cfg(target_os = "macos")]
pub mod coreaudio;
pub mod detector;
pub mod echo;
pub mod lang;
pub mod llm;
pub mod logging;
pub mod mcp;
pub mod organize;
pub mod outlook;
pub mod paths;
pub mod pipeline;
pub mod platform;
pub mod recorder;
pub mod service;
pub mod shortcut;
pub mod sessions;
pub mod summarize;
pub mod transcribe;
pub mod update;
pub mod windows_titles;
