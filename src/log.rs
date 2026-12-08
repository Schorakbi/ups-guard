//! Event log: %ProgramData%\UpsGuard\events.log, one line per event. Over 1 MB it becomes events.old.log
//! (so at most 2 MB on disk, ever). Also printed when running in a console.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static CONSOLE: AtomicBool = AtomicBool::new(false);
const MAX_BYTES: u64 = 1024 * 1024;

pub fn set_console(on: bool) {
    CONSOLE.store(on, Ordering::Relaxed);
}

pub fn now_text() -> String {
    unsafe {
        let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
}

pub fn write(msg: &str) {
    let line = format!("{} {}\r\n", now_text(), msg);
    if CONSOLE.load(Ordering::Relaxed) {
        print!("{line}");
    }
    let dir = crate::config::dir();
    let path = dir.join("events.log");
    if std::fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("events.old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}
