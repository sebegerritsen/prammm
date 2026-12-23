//! The Windows side of the tray app: a named mutex, the message loop, toasts and a message box.

use anyhow::Result;
use log::error;
use tauri_winrt_notification::Toast;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, IDYES, MB_ICONQUESTION, MB_YESNO, MSG, MessageBoxW, PM_REMOVE, PeekMessageW,
    TranslateMessage,
};
use windows::core::{HSTRING, Owned, w};

/// The installer's Start menu has "Download models".
pub const CAN_DOWNLOAD_MODELS: bool = false;

/// Held for the life of the tray: None when another tray already runs.
pub fn single_instance() -> Result<Option<Owned<HANDLE>>> {
    unsafe {
        let mutex = CreateMutexW(None, false, w!("Local\\prammm-tray"))?;
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        // SAFETY: nothing else closes the handle.
        let mutex = Owned::new(mutex);
        Ok((!exists).then_some(mutex))
    }
}

/// The installer sets up the start at logon.
pub fn init() {}

pub fn notify(message: &str) {
    let shown = Toast::new(Toast::POWERSHELL_APP_ID)
        .title("Prammm")
        .text1(message)
        .show();
    if let Err(e) = shown {
        error!("toast failed: {e}");
    }
}

pub fn confirm(question: &str) -> bool {
    let answer = unsafe {
        MessageBoxW(None, &HSTRING::from(question), w!("Prammm"), MB_YESNO | MB_ICONQUESTION)
    };
    answer == IDYES
}

pub fn models_missing() -> bool {
    false
}

pub fn download_models() {}

pub fn downloading_models() -> bool {
    false
}

/// The meetings window holds this mutex while it is open.
pub fn window_open() -> bool {
    unsafe {
        OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\prammm-ui"))
            // SAFETY: nothing else closes the handle.
            .map(|mutex| drop(Owned::new(mutex)))
            .is_ok()
    }
}

pub fn pump_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
