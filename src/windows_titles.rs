//! Titles of Teams' visible windows. During a call the meeting window carries the meeting's
//! name, which settles which calendar event it was when two overlap. Windows only: on macOS
//! reading other apps' window titles needs the screen recording permission, and the titles
//! only matter next to the Outlook calendar, which macOS doesn't have either.

use std::collections::HashSet;

#[cfg(windows)]
use windows::Win32::Foundation::{HWND, LPARAM};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
#[cfg(windows)]
use windows::core::BOOL;

/// Titles of the visible top-level windows owned by these process ids.
#[cfg(not(windows))]
pub fn window_titles(_pids: &HashSet<u32>) -> Vec<String> {
    Vec::new()
}

/// Titles of the visible top-level windows owned by these process ids.
#[cfg(windows)]
pub fn window_titles(pids: &HashSet<u32>) -> Vec<String> {
    struct State<'a> {
        pids: &'a HashSet<u32>,
        titles: Vec<String>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the &mut State passed to EnumWindows below, alive for the call.
        let state = unsafe { &mut *(lparam.0 as *mut State) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if !state.pids.contains(&pid) {
                return BOOL(1);
            }
            let len = GetWindowTextLengthW(hwnd);
            if len > 0 {
                let mut buffer = vec![0u16; len as usize + 1];
                let read = GetWindowTextW(hwnd, &mut buffer);
                let title = String::from_utf16_lossy(&buffer[..read as usize]);
                if !title.trim().is_empty() {
                    state.titles.push(title);
                }
            }
        }
        BOOL(1)
    }
    let mut state = State {
        pids,
        titles: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut state as *mut State as isize));
    }
    state.titles
}
