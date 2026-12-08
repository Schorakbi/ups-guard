//! Requests from the app to the service (which alone talks to the UPS), over the pipe \\.\pipe\UpsGuard.
//! One short text per connection: "quick_test", "stop_test", "beeper_on" or "beeper_off". The answer is a
//! sentence for the app to show. Signed-in users may send these; nothing else is accepted.

#![allow(unsafe_op_in_unsafe_fn)]

use std::ptr::null_mut;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Pipes::*;

use crate::monitor::Msg;
use crate::ups::Control;

const NAME: &str = r"\\.\pipe\UpsGuard";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Starts the listening thread (service only).
pub fn spawn(to_monitor: Sender<Msg>) {
    std::thread::spawn(move || unsafe { serve(to_monitor) });
}

unsafe fn serve(to_monitor: Sender<Msg>) {
    // SYSTEM and admins: full access. Signed-in users: read and write data, but not create pipe instances.
    let sddl = wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x12008b;;;AU)");
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) == 0 {
        return;
    }
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
    let name = wide(NAME);
    loop {
        let pipe = CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            512,
            512,
            0,
            &sa,
        );
        if pipe == INVALID_HANDLE_VALUE {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        }
        if ConnectNamedPipe(pipe, null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED {
            let mut buf = [0u8; 64];
            let mut n = 0u32;
            let answer = if ReadFile(pipe, buf.as_mut_ptr(), buf.len() as u32, &mut n, null_mut()) != 0 {
                let text = String::from_utf8_lossy(&buf[..n as usize]).to_string();
                match Control::parse(&text) {
                    Some(c) => {
                        let (tx, rx) = mpsc::channel();
                        if to_monitor.send(Msg::Control(c, tx)).is_err() {
                            "The service is stopping.".to_string()
                        } else {
                            rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| "No answer from the service.".into())
                        }
                    }
                    None => "Unknown request.".into(),
                }
            } else {
                String::new()
            };
            if !answer.is_empty() {
                let mut written = 0u32;
                WriteFile(pipe, answer.as_ptr(), answer.len() as u32, &mut written, null_mut());
                FlushFileBuffers(pipe);
            }
            DisconnectNamedPipe(pipe);
        }
        CloseHandle(pipe);
    }
}

/// App side: sends one request and returns the service's answer.
pub fn request(what: &str) -> String {
    let name = wide(NAME);
    unsafe {
        // Only read and write data: the pipe grants signed-in users nothing more (CallNamedPipe asks for more and is refused).
        let mut pipe = INVALID_HANDLE_VALUE;
        for _ in 0..3 {
            pipe = CreateFileW(name.as_ptr(), GENERIC_READ | FILE_WRITE_DATA, 0, std::ptr::null(), OPEN_EXISTING, 0, 0);
            if pipe != INVALID_HANDLE_VALUE || GetLastError() != ERROR_PIPE_BUSY {
                break;
            }
            WaitNamedPipeW(name.as_ptr(), 5_000);
        }
        if pipe == INVALID_HANDLE_VALUE {
            return format!("Could not reach the UPS Guard service (error {}). Is it running?", GetLastError());
        }
        let mut written = 0u32;
        let mut out = [0u8; 512];
        let mut n = 0u32;
        let ok = WriteFile(pipe, what.as_ptr(), what.len() as u32, &mut written, null_mut()) != 0
            && ReadFile(pipe, out.as_mut_ptr(), out.len() as u32, &mut n, null_mut()) != 0;
        CloseHandle(pipe);
        if !ok {
            return "The UPS Guard service did not answer.".into();
        }
        String::from_utf8_lossy(&out[..n as usize]).to_string()
    }
}
