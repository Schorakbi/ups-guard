//! Settings: %ProgramData%\UpsGuard\config.ini, plain "key = value" lines. Created with the defaults on first start.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Hibernate,
    Shutdown,
    None,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub action: Action,
    pub dry_run: bool,
    pub after_minutes: u32,
    pub min_capacity: u32,
    pub min_runtime: u32,
    pub countdown_seconds: u32,
    pub poll_seconds: u32,
    pub notify: bool,
    pub ups_off: bool,
    pub ups_off_minutes: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            action: Action::Hibernate,
            dry_run: true,
            after_minutes: 5,
            min_capacity: 30,
            min_runtime: 5,
            countdown_seconds: 60,
            poll_seconds: 5,
            notify: true,
            ups_off: false,
            ups_off_minutes: 2,
        }
    }
}

/// The data folder; UPSGUARD_DIR can point elsewhere (for tests, without touching the real files).
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("UPSGUARD_DIR") {
        return PathBuf::from(d);
    }
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("UpsGuard")
}

pub fn path() -> PathBuf {
    dir().join("config.ini")
}

const TEMPLATE: &str = "\
# UPS Guard settings. Saved changes are picked up within a few seconds.

# What to do when the power is out for too long: hibernate (open apps come back), shutdown, or none.
action = hibernate

# true: only write in the log what would happen (for testing). false: really do it.
dry_run = true

# Act after this many minutes on battery (0 = only when the battery gets low).
after_minutes = 5

# Act when the battery falls to this charge (%), or this many minutes of runtime left, whichever comes first.
min_capacity = 30
min_runtime = 5

# Seconds of warning (with a Cancel button) before acting.
countdown_seconds = 60

# Seconds between two readings on mains power (on battery: every second).
poll_seconds = 5

# Show messages on screen (power cut, power back, countdown).
notify = true

# When the PC shuts down or hibernates for a power cut, also tell the UPS to turn its output off this many
# minutes later (1 to 10) and back on when mains power returns. Saves the battery during a long cut; with the
# BIOS set to power on after AC loss, the PC then starts again by itself.
ups_off = false
ups_off_minutes = 2
";

impl Config {
    pub fn load() -> Config {
        let p = path();
        let text = match std::fs::read_to_string(&p) {
            Ok(t) => t,
            Err(_) => {
                let _ = std::fs::create_dir_all(dir());
                let _ = std::fs::write(&p, TEMPLATE);
                TEMPLATE.to_string()
            }
        };
        Config::parse(&text)
    }

    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase());
            let n = v.parse::<u32>().ok();
            let b = match v.as_str() {
                "true" | "yes" | "on" | "1" => Some(true),
                "false" | "no" | "off" | "0" => Some(false),
                _ => None,
            };
            match k.as_str() {
                "action" => {
                    c.action = match v.as_str() {
                        "shutdown" => Action::Shutdown,
                        "none" => Action::None,
                        _ => Action::Hibernate,
                    }
                }
                "dry_run" => c.dry_run = b.unwrap_or(true),
                "after_minutes" => c.after_minutes = n.unwrap_or(c.after_minutes).min(600),
                "min_capacity" => c.min_capacity = n.unwrap_or(c.min_capacity).clamp(5, 90),
                "min_runtime" => c.min_runtime = n.unwrap_or(c.min_runtime).clamp(1, 60),
                "countdown_seconds" => c.countdown_seconds = n.unwrap_or(c.countdown_seconds).clamp(10, 600),
                "poll_seconds" => c.poll_seconds = n.unwrap_or(c.poll_seconds).clamp(1, 60),
                "notify" => c.notify = b.unwrap_or(true),
                "ups_off" => c.ups_off = b.unwrap_or(false),
                "ups_off_minutes" => c.ups_off_minutes = n.unwrap_or(c.ups_off_minutes).clamp(1, 10),
                _ => {}
            }
        }
        c
    }

    pub fn modified() -> Option<std::time::SystemTime> {
        std::fs::metadata(path()).and_then(|m| m.modified()).ok()
    }
}

impl Config {
    fn value(&self, key: &str) -> Option<String> {
        Some(match key {
            "action" => match self.action {
                Action::Hibernate => "hibernate".into(),
                Action::Shutdown => "shutdown".into(),
                Action::None => "none".into(),
            },
            "dry_run" => self.dry_run.to_string(),
            "after_minutes" => self.after_minutes.to_string(),
            "min_capacity" => self.min_capacity.to_string(),
            "min_runtime" => self.min_runtime.to_string(),
            "countdown_seconds" => self.countdown_seconds.to_string(),
            "poll_seconds" => self.poll_seconds.to_string(),
            "notify" => self.notify.to_string(),
            "ups_off" => self.ups_off.to_string(),
            "ups_off_minutes" => self.ups_off_minutes.to_string(),
            _ => return None,
        })
    }

    /// Writes the settings back (same layout and explanations as the first file).
    pub fn save(&self) -> std::io::Result<()> {
        let mut out = String::new();
        for line in TEMPLATE.lines() {
            match line.split_once('=') {
                Some((k, _)) if !line.starts_with('#') => {
                    let k = k.trim();
                    out.push_str(&format!("{k} = {}\r\n", self.value(k).unwrap_or_default()));
                }
                _ => {
                    out.push_str(line);
                    out.push_str("\r\n");
                }
            }
        }
        std::fs::create_dir_all(dir())?;
        std::fs::write(path(), out)
    }
}
