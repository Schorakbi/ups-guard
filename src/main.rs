//! UPS Guard command line and service entry.

use upsguard::{log, monitor, service, ups};

use std::sync::mpsc;

const HELP: &str = "\
UPS Guard - watches the UPS over USB, hibernates or shuts down the PC before its battery runs out.

  upsguard status      read the UPS once and print everything
  upsguard run         watch in this window (Ctrl+C to stop)
  upsguard simulate    pretend power cut (3 minutes, always a dry run) to test the rules and messages
  upsguard install     install and start the Windows service (administrator)
  upsguard uninstall   remove the service (administrator)

Settings: %ProgramData%\\UpsGuard\\config.ini   Log: %ProgramData%\\UpsGuard\\events.log";

fn warn_viewpower() -> bool {
    use windows_service::service::ServiceState;
    if matches!(service::state_of("upsMonitor"), Some(ServiceState::Running | ServiceState::StartPending)) {
        eprintln!("ViewPower (service upsMonitor) is running: stop it first, two programs can't talk to the UPS at once.");
        return true;
    }
    false
}

fn status() -> i32 {
    if warn_viewpower() {
        return 2;
    }
    let dev = match ups::Device::open() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match ups::read_info(&dev) {
        Ok(i) => println!("Model        {}  {} VA  batteries {}", i.model, i.va, i.batteries),
        Err(e) => println!("Model        ? ({e})"),
    }
    match ups::read_status(&dev) {
        Ok(st) => {
            let f = |v: Option<f64>, d: usize, u: &str| v.map(|x| format!("{x:.d$} {u}")).unwrap_or_else(|| "?".into());
            println!("Mode         {}", st.mode.name());
            println!("Input        {}  {}", f(st.input_v, 1, "V"), f(st.input_hz, 1, "Hz"));
            println!("Output       {}  {}  {}", f(st.output_v, 1, "V"), f(st.output_hz, 1, "Hz"), f(st.output_a, 1, "A"));
            println!("Load         {}", f(st.load_pct, 0, "%"));
            println!("Battery      {}  {}  about {} left", f(st.capacity_pct, 0, "%"), f(st.battery_v, 1, "V"), f(st.runtime_min, 0, "min"));
            println!("Temperature  {}", f(st.temperature_c, 1, "°C"));
            println!("Battery low  {}", if st.battery_low { "YES" } else { "no" });
            println!("UPS fault    {}", if st.ups_failed { "YES" } else { "no" });
            println!("Warnings     {}", if st.warnings.is_empty() { "none".to_string() } else { st.warnings.iter().map(|b| ups::warning_text(*b)).collect::<Vec<_>>().join(", ") });
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    let code = match arg.as_str() {
        "service" => match service::start() {
            Ok(()) => 0,
            Err(e) => {
                log::write(&format!("Could not start as a service: {e} (use 'upsguard run' in a console)"));
                1
            }
        },
        "status" => status(),
        "run" | "simulate" => {
            let simulated = arg == "simulate";
            if !simulated && warn_viewpower() {
                std::process::exit(2);
            }
            log::set_console(true);
            let (_keep, rx) = mpsc::channel::<monitor::Msg>();
            let source: Box<dyn monitor::Source> = if simulated { Box::new(monitor::Simulated::new()) } else { Box::new(monitor::Hid::new()) };
            monitor::run(rx, false, source, simulated);
            0
        }
        "install" | "uninstall" => {
            let r = if arg == "install" { service::install() } else { service::uninstall() };
            match r {
                Ok(m) => {
                    println!("{m}");
                    0
                }
                Err(e) => {
                    eprintln!("Failed: {e}");
                    1
                }
            }
        }
        _ => {
            println!("{HELP}");
            0
        }
    };
    std::process::exit(code);
}
