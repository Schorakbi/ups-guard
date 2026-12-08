//! Windows service: starts at boot (before anyone signs in), runs as SYSTEM, restarts itself if it ever crashes.
//! Installed to %ProgramFiles%\UpsGuard\upsguard.exe.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use windows_service::service::*;
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use crate::log;
use crate::monitor;

pub const NAME: &str = "UpsGuard";

define_windows_service!(ffi_service_main, service_main);

pub fn start() -> windows_service::Result<()> {
    service_dispatcher::start(NAME, ffi_service_main)
}

fn service_main(_args: Vec<OsString>) {
    if let Err(e) = run() {
        log::write(&format!("Service error: {e}"));
    }
}

fn status(state: ServiceState, accept: ServiceControlAccept) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::from_secs(5),
        process_id: None,
    }
}

fn run() -> windows_service::Result<()> {
    let (tx, rx) = mpsc::channel();
    let tx2 = tx.clone();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = tx.send(monitor::Msg::Stop);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let handle = service_control_handler::register(NAME, handler)?;
    handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN))?;
    crate::pipe::spawn(tx2);
    monitor::run(rx, true, Box::new(monitor::Hid::new()), false);
    handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty()))?;
    Ok(())
}

fn install_dir() -> PathBuf {
    let base = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    base.join("UpsGuard")
}

/// Copies the exe to Program Files, registers the service (automatic start, restart on failure) and starts it.
pub fn install() -> Result<String, String> {
    let dir = install_dir();
    let exe = dir.join("upsguard.exe");
    let _ = uninstall_service(); // an older copy: replaced
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if me != exe {
        std::fs::copy(&me, &exe).map_err(|e| format!("copy to {}: {e}", exe.display()))?;
    }
    let app = dir.join("upsguard-app.exe");
    if let Some(src) = me.parent().map(|p| p.join("upsguard-app.exe")) {
        if src != app && src.exists() {
            close_app();
            std::fs::copy(&src, &app).map_err(|e| format!("copy to {}: {e}", app.display()))?;
        }
    }
    desktop_integration(&exe, &app);

    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)
        .map_err(|e| format!("{e} (run as administrator)"))?;
    let info = ServiceInfo {
        name: NAME.into(),
        display_name: "UPS Guard".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.clone(),
        launch_arguments: vec!["service".into()],
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };
    let service = manager
        .create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS)
        .map_err(|e| e.to_string())?;
    let _ = service.set_description("Watches the UPS over USB: logs power cuts and hibernates or shuts down the PC before the battery runs out.");
    let _ = service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(5) },
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(30) },
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(60) },
        ]),
    });
    service.start::<&str>(&[]).map_err(|e| e.to_string())?;
    Ok(format!("Installed to {} and started", exe.display()))
}

const APPS_KEY: &str = r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\UpsGuard";

fn start_menu_link() -> PathBuf {
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join(r"Microsoft\Windows\Start Menu\Programs\UPS Guard.lnk")
}

fn quiet(cmd: &str, args: &[&str]) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new(cmd).args(args).creation_flags(0x0800_0000).status();
}

/// Start menu shortcut, an entry in Settings > Apps, and the settings file writable by signed-in users
/// (so the app can save without an admin prompt).
fn desktop_integration(exe: &std::path::Path, app: &std::path::Path) {
    if app.exists() {
        let script = format!(
            "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.Description='UPS Guard';$s.Save()",
            start_menu_link().display(),
            app.display()
        );
        quiet("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", &script]);
    }
    let uninstall = format!("\"{}\" uninstall", exe.display());
    let icon = if app.exists() { app.display().to_string() } else { exe.display().to_string() };
    for (name, kind, value) in [
        ("DisplayName", "REG_SZ", "UPS Guard"),
        ("DisplayVersion", "REG_SZ", env!("CARGO_PKG_VERSION")),
        ("Publisher", "REG_SZ", "UPS Guard (open source)"),
        ("URLInfoAbout", "REG_SZ", "https://github.com/Schorakbi/ups-guard"),
        ("UninstallString", "REG_SZ", uninstall.as_str()),
        ("DisplayIcon", "REG_SZ", icon.as_str()),
        ("NoModify", "REG_DWORD", "1"),
        ("NoRepair", "REG_DWORD", "1"),
    ] {
        quiet("reg.exe", &["add", APPS_KEY, "/v", name, "/t", kind, "/d", value, "/f"]);
    }
    let _ = crate::config::Config::load(); // creates the file with the defaults if missing
    let cfg = crate::config::path();
    quiet("icacls.exe", &[&cfg.display().to_string(), "/grant", "*S-1-5-11:M"]);
}

fn uninstall_service() -> Result<(), String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(|e| e.to_string())?;
    let service = manager
        .open_service(NAME, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE)
        .map_err(|e| e.to_string())?;
    if let Ok(s) = service.query_status() {
        if s.current_state != ServiceState::Stopped {
            let _ = service.stop();
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(200));
                if service.query_status().map(|s| s.current_state == ServiceState::Stopped).unwrap_or(true) {
                    break;
                }
            }
        }
    }
    service.delete().map_err(|e| e.to_string())
}

/// Closes the UPS Guard window and tray icon, so its exe can be replaced or deleted.
fn close_app() {
    quiet("taskkill.exe", &["/f", "/im", "upsguard-app.exe"]);
    std::thread::sleep(Duration::from_millis(500));
}

pub fn uninstall() -> Result<String, String> {
    uninstall_service()?;
    close_app();
    quiet("reg.exe", &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "UPS Guard", "/f"]);
    let dir = install_dir();
    let _ = std::fs::remove_file(dir.join("upsguard.exe"));
    let _ = std::fs::remove_file(dir.join("upsguard-app.exe"));
    let _ = std::fs::remove_file(start_menu_link());
    quiet("reg.exe", &["delete", APPS_KEY, "/f"]);
    let _ = std::fs::remove_dir(&dir);
    if dir.exists() {
        // Run from Settings > Apps, this exe is the installed one and can't delete itself: a hidden command does it
        // once this process has exited.
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd.exe")
            .args(["/c", &format!("ping 127.0.0.1 -n 3 > nul & rmdir /s /q \"{}\"", dir.display())])
            .current_dir(std::env::temp_dir())
            .creation_flags(0x0800_0000)
            .spawn();
    }
    Ok("Service removed (settings and log kept in %ProgramData%\\UpsGuard)".into())
}

/// State of another Windows service ("upsMonitor" = ViewPower), if it exists.
pub fn state_of(name: &str) -> Option<ServiceState> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
    let service = manager.open_service(name, ServiceAccess::QUERY_STATUS).ok()?;
    service.query_status().ok().map(|s| s.current_state)
}
