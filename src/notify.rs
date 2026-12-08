//! Messages on the signed-in user's screen. WTSSendMessage works from a service (session 0) and from a console app.

use windows_sys::Win32::System::RemoteDesktop::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn send(title: &str, msg: &str, style: MESSAGEBOX_STYLE, timeout_s: u32, wait: bool) -> Option<MESSAGEBOX_RESULT> {
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if session == u32::MAX {
            return None; // nobody signed in at the console
        }
        let (t, m) = (wide(title), wide(msg));
        let mut resp: MESSAGEBOX_RESULT = 0;
        let ok = WTSSendMessageW(
            WTS_CURRENT_SERVER_HANDLE,
            session,
            t.as_ptr(),
            (t.len() * 2) as u32,
            m.as_ptr(),
            (m.len() * 2) as u32,
            style,
            timeout_s,
            &mut resp,
            if wait { 1 } else { 0 },
        );
        if ok == 0 { None } else { Some(resp) }
    }
}

/// A message that does not wait for an answer; it closes by itself after `timeout_s` seconds.
pub fn info(msg: &str, warning: bool, timeout_s: u32) {
    let icon = if warning { MB_ICONWARNING } else { MB_ICONINFORMATION };
    send("UPS Guard", msg, MB_OK | icon | MB_TOPMOST | MB_SETFOREGROUND, timeout_s, false);
}

pub enum Answer {
    Now,
    Cancel,
    TimedOut,
    NoScreen,
}

/// Countdown question: OK = do it now, Cancel = don't, no answer within `seconds` = do it.
pub fn countdown(msg: &str, seconds: u32) -> Answer {
    match send("UPS Guard", msg, MB_OKCANCEL | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND, seconds, true) {
        None => Answer::NoScreen,
        Some(IDCANCEL) => Answer::Cancel,
        Some(IDOK) => Answer::Now,
        Some(_) => Answer::TimedOut,
    }
}
