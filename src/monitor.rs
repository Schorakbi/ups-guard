//! The watch loop: reads the UPS, logs events, shares the values, and hibernates / shuts down when needed.
//!
//! When it acts, on battery:
//!   - the UPS says "battery low", or the charge falls to `min_capacity`, or the runtime left to `min_runtime`;
//!   - or the power has been out for `after_minutes` (if not 0).
//! It first shows a countdown with a Cancel button. After one Cancel it only acts again if the UPS itself reports
//! "battery low"; after a second Cancel it leaves it to you until the power comes back.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use crate::config::{Action, Config};
use crate::notify::{self, Answer};
use crate::share::{self, Values, Writer};
use crate::history::Recorder;
use crate::ups::{self, Control, Device, Error, Mode, Status};
use crate::log;

/// What the loop can be told: stop, or send a command to the UPS (from the app) and answer with a sentence.
pub enum Msg {
    Stop,
    Control(Control, Sender<String>),
}

pub trait Source {
    fn read(&mut self) -> Result<Status, Error>;
    fn control(&mut self, c: Control) -> Result<(), Error>;
    /// Model description, read when contact is made.
    fn describe(&mut self) -> String;
}

/// The real UPS over USB. The device is opened again after any error (unplugged, driver reset...).
pub struct Hid {
    dev: Option<Device>,
}

impl Hid {
    pub fn new() -> Hid {
        Hid { dev: None }
    }
}

impl Source for Hid {
    fn read(&mut self) -> Result<Status, Error> {
        if self.dev.is_none() {
            self.dev = Some(Device::open()?);
        }
        let result = ups::read_status(self.dev.as_ref().unwrap());
        if result.is_err() {
            self.dev = None;
        }
        result
    }

    fn control(&mut self, c: Control) -> Result<(), Error> {
        if self.dev.is_none() {
            self.dev = Some(Device::open()?);
        }
        let result = self.dev.as_ref().unwrap().command(c);
        if matches!(result, Err(Error::Io(..)) | Err(Error::Timeout)) {
            self.dev = None;
        }
        result
    }

    fn describe(&mut self) -> String {
        match self.dev.as_ref().map(ups::read_info) {
            Some(Ok(i)) => format!("{} ({} VA, batteries {})", i.model, i.va, i.batteries),
            _ => "unknown model".into(),
        }
    }
}

/// A pretend power cut, to test the rules and the messages without unplugging anything (always a dry run):
/// 10 s on mains, then on battery with the charge falling 1 % a second, the power back after 90 s (countdown 20 s).
pub struct Simulated {
    start: Instant,
}

impl Simulated {
    pub fn new() -> Simulated {
        Simulated { start: Instant::now() }
    }
}

impl Source for Simulated {
    fn read(&mut self) -> Result<Status, Error> {
        let t = self.start.elapsed().as_secs_f64();
        let on_battery = (10.0..100.0).contains(&t);
        let mut st = Status::empty(if on_battery { Mode::Battery } else { Mode::Line });
        let used = if on_battery { t - 10.0 } else { 0.0 };
        let capacity = (100.0 - used).max(0.0);
        st.input_v = Some(if on_battery { 0.0 } else { 230.0 });
        st.input_hz = Some(if on_battery { 0.0 } else { 50.0 });
        st.output_v = Some(230.0);
        st.output_hz = Some(50.0);
        st.load_pct = Some(26.0);
        st.battery_v = Some(21.0 + 6.3 * capacity / 100.0);
        st.capacity_pct = Some(capacity);
        st.runtime_min = Some((15.0 * capacity / 100.0).round());
        st.battery_low = capacity < 20.0;
        st.warnings_read = true;
        Ok(st)
    }

    fn describe(&mut self) -> String {
        "SIMULATED UPS (test)".into()
    }

    fn control(&mut self, _c: Control) -> Result<(), Error> {
        Ok(())
    }
}

fn nan(v: Option<f64>) -> f64 {
    v.unwrap_or(f64::NAN)
}

fn opt(v: Option<f64>, unit: &str) -> String {
    v.map(|x| format!("{x:.0}{unit}")).unwrap_or_else(|| "?".into())
}

fn action_name(a: Action) -> &'static str {
    match a {
        Action::Hibernate => "hibernate",
        Action::Shutdown => "shut down",
        Action::None => "do nothing",
    }
}

fn duration_text(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 { format!("{} min {} s", s / 60, s % 60) } else { format!("{s} s") }
}

struct Countdown {
    deadline: Instant,
    answer: Option<Receiver<Answer>>,
    reason: String,
}

#[derive(Default)]
struct Outage {
    since: Option<Instant>,
    cancels: u32,
    acted: bool,
    low_logged: bool,
}

pub fn run(stop: Receiver<Msg>, service: bool, mut source: Box<dyn Source>, simulated: bool) {
    let mut cfg = Config::load();
    let mut cfg_time = Config::modified();
    if simulated {
        cfg.dry_run = true;
        cfg.countdown_seconds = 20;
    }
    log::write(&format!(
        "UPS Guard started ({}): on a long power cut it will {}{}",
        if simulated { "SIMULATION" } else if service { "service" } else { "console" },
        action_name(cfg.action),
        if cfg.dry_run { " (dry run: only logged)" } else { "" }
    ));
    let share = Writer::create(service);
    if share.is_none() {
        log::write("Shared values unavailable (other apps won't see the readings)");
    }

    let mut connected = false;
    let mut ever_connected = false;
    let mut failures = 0u32;
    let mut last_mode: Option<Mode> = None;
    let mut last_warnings: Vec<usize> = Vec::new();
    let mut fault_logged = false;
    let mut outage = Outage::default();
    let mut countdown: Option<Countdown> = None;
    let mut last_loop = Instant::now();
    let mut history = Recorder::default();

    loop {
        // A long gap means Windows slept or hibernated: a new start for the outage rules.
        if last_loop.elapsed() > Duration::from_secs(60) {
            log::write("Resumed after sleep or hibernation");
            outage = Outage::default();
            countdown = None;
            last_mode = None;
        }

        if !simulated && Config::modified() != cfg_time {
            cfg = Config::load();
            cfg_time = Config::modified();
            log::write(&format!(
                "Settings reloaded: {} after {} min on battery or at {} % / {} min left{}",
                action_name(cfg.action),
                cfg.after_minutes,
                cfg.min_capacity,
                cfg.min_runtime,
                if cfg.dry_run { " (dry run)" } else { "" }
            ));
        }

        let mut on_battery = false;
        match source.read() {
            Ok(mut st) => {
                if !st.warnings_read {
                    st.warnings = last_warnings.clone();
                }
                failures = 0;
                if !simulated {
                    history.add(&st);
                }
                if !connected {
                    connected = true;
                    log::write(&format!("{} UPS: {}", if ever_connected { "Contact back with the" } else { "Connected to the" }, source.describe()));
                    ever_connected = true;
                }
                on_battery = st.mode.on_battery();
                if !service {
                    println!(
                        "  {} | in {} | out {} | load {} | battery {} {} ~{} | {}",
                        st.mode.name(),
                        opt(st.input_v, " V"),
                        opt(st.output_v, " V"),
                        opt(st.load_pct, " %"),
                        opt(st.capacity_pct, " %"),
                        st.battery_v.map(|v| format!("{v:.1} V")).unwrap_or_default(),
                        opt(st.runtime_min, " min"),
                        st.temperature_c.map(|v| format!("{v:.1} °C")).unwrap_or_default()
                    );
                }

                // Events
                if last_mode != Some(st.mode) {
                    if let Some(prev) = last_mode {
                        log::write(&format!("Mode: {} -> {}", prev.name(), st.mode.name()));
                    }
                    if on_battery && !last_mode.map(|m| m.on_battery()).unwrap_or(false) {
                        outage = Outage { since: Some(Instant::now()), ..Outage::default() };
                        let msg = format!(
                            "Power cut: the PC is running on the UPS battery ({}, about {} left, load {}).",
                            opt(st.capacity_pct, " %"),
                            opt(st.runtime_min, " min"),
                            opt(st.load_pct, " %")
                        );
                        log::write(&format!("POWER CUT: running on the UPS battery ({}, about {} left, load {})", opt(st.capacity_pct, " %"), opt(st.runtime_min, " min"), opt(st.load_pct, " %")));
                        if cfg.notify {
                            let plan = match cfg.action {
                                Action::None => String::new(),
                                a if cfg.after_minutes > 0 => format!(
                                    "\n\nIf it lasts {} min or the battery gets low, the PC will {}.",
                                    cfg.after_minutes,
                                    action_name(a)
                                ),
                                a => format!("\n\nIf the battery gets low, the PC will {}.", action_name(a)),
                            };
                            notify::info(&format!("{msg}{plan}"), true, 120);
                        }
                    } else if !on_battery && last_mode.map(|m| m.on_battery()).unwrap_or(false) {
                        let lasted = outage.since.map(|s| duration_text(s.elapsed())).unwrap_or_default();
                        log::write(&format!("Power is back (out for {lasted})"));
                        if countdown.take().is_some() {
                            log::write("Countdown stopped: power is back");
                        }
                        if cfg.notify {
                            notify::info(&format!("Power is back (it was out for {lasted})."), false, 30);
                        }
                        outage = Outage::default();
                    }
                    last_mode = Some(st.mode);
                }
                let faulty = st.mode == Mode::Fault || st.ups_failed;
                if faulty && !fault_logged {
                    log::write("UPS FAULT reported by the UPS");
                    if cfg.notify {
                        notify::info("The UPS reports a FAULT. Check its display.", true, 0);
                    }
                }
                fault_logged = faulty;
                if st.warnings != last_warnings {
                    let new: Vec<usize> = st.warnings.iter().copied().filter(|b| !last_warnings.contains(b)).collect();
                    for b in &new {
                        log::write(&format!("UPS WARNING: {}", ups::warning_text(*b)));
                    }
                    for b in last_warnings.iter().filter(|b| !st.warnings.contains(b)) {
                        log::write(&format!("UPS warning cleared: {}", ups::warning_text(*b)));
                    }
                    let shown: Vec<String> = new.iter().filter(|b| **b != 7).map(|b| format!("- {}", ups::warning_text(*b))).collect();
                    if cfg.notify && !shown.is_empty() {
                        notify::info(&format!("The UPS reports a warning:\n\n{}\n\nOpen UPS Guard to see its state.", shown.join("\n")), true, 0);
                    }
                    last_warnings = st.warnings.clone();
                }
                if on_battery && st.battery_low && !outage.low_logged {
                    outage.low_logged = true;
                    log::write(&format!("BATTERY LOW ({}, {} left)", opt(st.capacity_pct, " %"), opt(st.runtime_min, " min")));
                }

                // Rules
                if on_battery && !outage.acted && countdown.is_none() && outage.cancels < 2 {
                    let elapsed = outage.since.map(|s| s.elapsed()).unwrap_or_default();
                    let reason = if st.battery_low {
                        Some("the UPS reports battery low".to_string())
                    } else if outage.cancels > 0 {
                        None
                    } else if st.capacity_pct.is_some_and(|c| c <= cfg.min_capacity as f64) {
                        Some(format!("battery at {}", opt(st.capacity_pct, " %")))
                    } else if st.runtime_min.is_some_and(|r| r <= cfg.min_runtime as f64) {
                        Some(format!("{} of battery left", opt(st.runtime_min, " min")))
                    } else if cfg.after_minutes > 0 && elapsed >= Duration::from_secs(cfg.after_minutes as u64 * 60) {
                        Some(format!("power out for {}", duration_text(elapsed)))
                    } else {
                        None
                    };
                    if let Some(reason) = reason {
                        if cfg.action == Action::None {
                            log::write(&format!("Would act now ({reason}), but the action is set to none"));
                            outage.acted = true;
                        } else {
                            log::write(&format!("Countdown: the PC will {} in {} s ({reason})", action_name(cfg.action), cfg.countdown_seconds));
                            let answer = if cfg.notify {
                                let (tx, rx) = mpsc::channel();
                                let msg = format!(
                                    "Power cut: {reason}.\n\nThe PC will {} in {} seconds{}.\n\nOK: do it now.   Cancel: keep running.",
                                    action_name(cfg.action),
                                    cfg.countdown_seconds,
                                    if cfg.dry_run { " (TEST MODE: nothing will really happen)" } else { "" }
                                );
                                let secs = cfg.countdown_seconds;
                                std::thread::spawn(move || {
                                    let _ = tx.send(notify::countdown(&msg, secs));
                                });
                                Some(rx)
                            } else {
                                None
                            };
                            countdown = Some(Countdown {
                                deadline: Instant::now() + Duration::from_secs(cfg.countdown_seconds as u64),
                                answer,
                                reason,
                            });
                        }
                    }
                }

                share_write(&share, &st, outage.since, countdown.is_some());
            }
            Err(e) => {
                failures += 1;
                if (connected && failures == 3) || (!ever_connected && failures == 1) {
                    log::write(&format!("No contact with the UPS: {e}"));
                    if connected && cfg.notify {
                        notify::info("UPS Guard lost contact with the UPS (USB cable?). The PC is not protected until it comes back.", true, 60);
                    }
                    connected = false;
                }
                if let Some(s) = &share {
                    s.write(&Values { mode: b'?', flags: 0, numbers: [f64::NAN; 11], warnings: 0 });
                }
            }
        }

        // Countdown running: wait for the answer or the end of the delay.
        if let Some(c) = &countdown {
            let answer = match &c.answer {
                Some(rx) => match rx.try_recv() {
                    Ok(a) => Some(a),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(Answer::NoScreen),
                },
                None => None,
            };
            let go = match answer {
                Some(Answer::Cancel) => {
                    outage.cancels += 1;
                    log::write(&format!(
                        "Cancelled by the user{}",
                        if outage.cancels >= 2 { ": nothing more will be done until the power is back" } else { ": will only act again if the UPS reports battery low" }
                    ));
                    countdown = None;
                    false
                }
                Some(Answer::Now) => {
                    log::write("OK pressed: acting now");
                    true
                }
                Some(Answer::TimedOut) => {
                    log::write("No answer to the countdown: acting");
                    true
                }
                _ if Instant::now() >= c.deadline => {
                    log::write("Countdown over: acting");
                    true
                }
                _ => false,
            };
            if go {
                let reason = countdown.take().map(|c| c.reason).unwrap_or_default();
                outage.acted = true;
                act(&cfg, &reason, source.as_mut());
            }
        }

        last_loop = Instant::now();
        let wait = if !connected { 10 } else if on_battery || countdown.is_some() { 1 } else { cfg.poll_seconds as u64 };
        match stop.recv_timeout(Duration::from_secs(wait)) {
            Ok(Msg::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Msg::Control(c, reply)) => {
                let answer = match source.control(c) {
                    Ok(()) => {
                        log::write(&format!("Request from the app: {}: accepted by the UPS", c.name()));
                        format!("Done: the UPS accepted it ({}).", c.name())
                    }
                    Err(Error::Nak) => {
                        log::write(&format!("Request from the app: {}: refused by the UPS (NAK)", c.name()));
                        "The UPS refused it (NAK): it may not support this, or not right now.".into()
                    }
                    Err(e) => {
                        log::write(&format!("Request from the app: {}: FAILED ({e})", c.name()));
                        format!("Failed: {e}.")
                    }
                };
                let _ = reply.send(answer);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    log::write("UPS Guard stopped");
}

fn act(cfg: &Config, reason: &str, source: &mut dyn Source) {
    if cfg.dry_run {
        log::write(&format!(
            "DRY RUN: the PC would {} now ({reason}){}",
            action_name(cfg.action),
            if cfg.ups_off && cfg.action != Action::None { format!(", and the UPS output would go off {} min later", cfg.ups_off_minutes) } else { String::new() }
        ));
        if cfg.notify {
            notify::info(&format!("Test mode: the PC would {} now ({reason}).", action_name(cfg.action)), false, 60);
        }
        return;
    }
    let ups_off = cfg.ups_off
        && cfg.action != Action::None
        && match source.control(Control::OffThenOnWhenMainsBack(cfg.ups_off_minutes as u8)) {
            Ok(()) => {
                log::write(&format!("UPS told to turn its output off in {} min, and back on when mains power returns", cfg.ups_off_minutes));
                true
            }
            Err(e) => {
                log::write(&format!("Could not tell the UPS to turn off later ({e})"));
                false
            }
        };
    let result = match cfg.action {
        Action::Hibernate => {
            log::write(&format!("Hibernating now ({reason})"));
            crate::power::hibernate().or_else(|e| {
                log::write(&format!("Could not hibernate ({e}): shutting down instead"));
                crate::power::shutdown("UPS Guard: power cut, battery running out")
            })
        }
        Action::Shutdown => {
            log::write(&format!("Shutting down now ({reason})"));
            crate::power::shutdown("UPS Guard: power cut, battery running out")
        }
        Action::None => Ok(()),
    };
    if let Err(e) = result {
        log::write(&format!("FAILED: {e}"));
        if ups_off {
            match source.control(Control::CancelOff) {
                Ok(()) => log::write("UPS output off cancelled, since the PC is still on"),
                Err(e) => log::write(&format!("Could not cancel the UPS output off ({e}): the PC will lose power")),
            }
        }
    }
}

fn share_write(share: &Option<Writer>, st: &Status, since: Option<Instant>, pending: bool) {
    let Some(s) = share else { return };
    let mut flags = share::CONNECTED;
    if st.mode.on_battery() {
        flags |= share::ON_BATTERY;
    }
    if st.battery_low {
        flags |= share::BATTERY_LOW;
    }
    if !st.warnings.is_empty() {
        flags |= share::WARNING;
    }
    if st.mode == Mode::Fault || st.ups_failed {
        flags |= share::FAULT;
    }
    if pending {
        flags |= share::ACTION_PENDING;
    }
    s.write(&Values {
        mode: st.mode.letter(),
        flags,
        numbers: [
            nan(st.input_v),
            nan(st.input_hz),
            nan(st.output_v),
            nan(st.output_hz),
            nan(st.load_pct),
            nan(st.battery_v),
            nan(st.capacity_pct),
            nan(st.runtime_min),
            nan(st.temperature_c),
            nan(st.output_a),
            since.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0),
        ],
        warnings: ups::warning_mask(&st.warnings),
    });
}
