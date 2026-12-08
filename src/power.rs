//! Hibernate or shut down Windows.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Shutdown::*;
use windows_sys::Win32::System::Threading::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn enable_shutdown_privilege() -> bool {
    unsafe {
        let mut token: HANDLE = 0;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let name = wide("SeShutdownPrivilege");
        let mut tp: TOKEN_PRIVILEGES = std::mem::zeroed();
        tp.PrivilegeCount = 1;
        tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let ok = LookupPrivilegeValueW(null(), name.as_ptr(), &mut tp.Privileges[0].Luid) != 0
            && AdjustTokenPrivileges(token, 0, &tp, 0, null_mut(), null_mut()) != 0
            && GetLastError() == ERROR_SUCCESS;
        CloseHandle(token);
        ok
    }
}

pub fn hibernate_available() -> bool {
    unsafe { IsPwrHibernateAllowed() != 0 }
}

pub fn hibernate() -> Result<(), String> {
    enable_shutdown_privilege();
    if !hibernate_available() {
        return Err("hibernation is turned off in Windows (powercfg /hibernate on)".into());
    }
    if unsafe { SetSuspendState(1, 0, 0) } == 0 {
        return Err(format!("hibernate failed (error {})", unsafe { GetLastError() }));
    }
    Ok(())
}

pub fn shutdown(reason_text: &str) -> Result<(), String> {
    enable_shutdown_privilege();
    let msg = wide(reason_text);
    let code = unsafe {
        InitiateShutdownW(
            null(),
            msg.as_ptr(),
            0,
            SHUTDOWN_POWEROFF | SHUTDOWN_FORCE_OTHERS | SHUTDOWN_FORCE_SELF,
            SHTDN_REASON_MAJOR_POWER | SHTDN_REASON_MINOR_ENVIRONMENT | SHTDN_REASON_FLAG_PLANNED,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(format!("shutdown failed (error {code})"));
    }
    Ok(())
}
