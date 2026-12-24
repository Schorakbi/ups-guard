//! UPS Guard window: live dashboard, history graphs, events and settings, and an optional tray icon. Plain Win32 +
//! GDI (no GPU, no framework), so it costs a few MB. It never talks to the UPS itself: it reads what the service
//! shares, and asks the service (over a pipe) for the few UPS commands it offers.

#![windows_subsystem = "windows"]
#![allow(unsafe_op_in_unsafe_fn)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};

use upsguard::config::{self, Action, Config};
use upsguard::share::{self, Reader};
use upsguard::{history, pipe, power, service, ups};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::ApplicationInstallationAndServicing::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Time::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

const BG: u32 = rgb(16, 19, 24);
const CARD: u32 = rgb(28, 33, 41);
const LINE: u32 = rgb(45, 52, 63);
const TEXT: u32 = rgb(236, 240, 245);
const DIM: u32 = rgb(140, 150, 165);
const GREEN: u32 = rgb(76, 201, 120);
const ORANGE: u32 = rgb(255, 165, 60);
const RED: u32 = rgb(240, 80, 80);
const ACCENT: u32 = rgb(79, 195, 247);
const BATTERY_BG: u32 = rgb(70, 50, 28);
const LOAD_PEAK: u32 = rgb(52, 90, 115);
const VOLT_BAND: u32 = rgb(45, 95, 125);

const TIMER: usize = 1;
const ID_ACTION: isize = 101;
const ID_AFTER: isize = 102;
const ID_CAPACITY: isize = 103;
const ID_RUNTIME: isize = 104;
const ID_COUNTDOWN: isize = 105;
const ID_NOTIFY: isize = 106;
const ID_DRYRUN: isize = 107;
const ID_SAVE: isize = 108;
const ID_POLL: isize = 109;
const ID_PROBLEMS: isize = 111;
const ID_EVENTS: isize = 110;
const ID_UPSOFF: isize = 112;
const ID_UPSOFF_MIN: isize = 113;
const ID_TRAY: isize = 114;
const ID_TEST: isize = 120;
const ID_STOPTEST: isize = 121;
const ID_BEEP_ON: isize = 122;
const ID_BEEP_OFF: isize = 123;
const WM_CONTROL_DONE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "UPS Guard";

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Dashboard,
    History,
    Events,
    Settings,
}

struct Fonts {
    big: HFONT,
    mid: HFONT,
    normal: HFONT,
    small: HFONT,
    bold: HFONT,
}

struct App {
    hwnd: HWND,
    dpi: u32,
    tab: Tab,
    fonts: Fonts,
    reader: Option<Reader>,
    values: Option<(i64, share::Values)>,
    service_running: bool,
    model: String,
    va: f64,
    cfg: Config,
    log_stamp: Option<std::time::SystemTime>,
    controls: Vec<(isize, HWND)>,
    events: HWND,
    status_text: String,
    problems_only: bool,
    history: Vec<history::Record>,
    history_stamp: Option<std::time::SystemTime>,
    range: u32,
    control_text: String,
    control_busy: bool,
    tray: bool,
    tray_icon: HICON,
    tray_color: u32,
    tray_tip: String,
    bg_brush: HBRUSH,
    card_brush: HBRUSH,
}

static BG_BRUSH: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static CARD_BRUSH: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

// Window messages can arrive while the app is already in use (a control asking for its colors while the app
// updates it): those handlers then skip their work instead of borrowing twice.
thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

impl App {
    fn s(&self, v: i32) -> i32 {
        v * self.dpi as i32 / 96
    }

    fn font(&self, px: i32, weight: i32) -> HFONT {
        let face = w("Segoe UI");
        unsafe {
            CreateFontW(
                -self.s(px),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                face.as_ptr(),
            )
        }
    }

    fn make_fonts(&mut self) {
        unsafe {
            for f in [self.fonts.big, self.fonts.mid, self.fonts.normal, self.fonts.small, self.fonts.bold] {
                if f != 0 {
                    DeleteObject(f);
                }
            }
        }
        self.fonts = Fonts {
            big: self.font(40, 600),
            mid: self.font(26, 600),
            normal: self.font(15, 400),
            small: self.font(13, 400),
            bold: self.font(15, 600),
        };
        for (_, h) in &self.controls {
            unsafe { SendMessageW(*h, WM_SETFONT, self.fonts.normal as usize, 1) };
        }
        if self.events != 0 {
            unsafe { SendMessageW(self.events, WM_SETFONT, self.fonts.normal as usize, 1) };
        }
    }

    fn control(&self, id: isize) -> HWND {
        self.controls.iter().find(|(i, _)| *i == id).map(|(_, h)| *h).unwrap_or(0)
    }

    fn refresh(&mut self) {
        if self.reader.is_none() {
            self.reader = Reader::open();
        }
        self.values = self.reader.as_ref().and_then(|r| r.read());
        self.service_running = matches!(service::state_of(service::NAME), Some(windows_service::service::ServiceState::Running));
        if self.tab == Tab::History {
            let stamp = history::file_stamp();
            if stamp != self.history_stamp {
                self.history_stamp = stamp;
                self.history = history::read_since(history::now_minute().saturating_sub(7 * 1440));
            }
        }
        let stamp = std::fs::metadata(config::dir().join("events.log")).and_then(|m| m.modified()).ok();
        if stamp != self.log_stamp {
            self.log_stamp = stamp;
            self.load_events();
        }
    }

    fn read_log() -> Vec<String> {
        let mut lines = Vec::new();
        for name in ["events.old.log", "events.log"] {
            if let Ok(t) = std::fs::read_to_string(config::dir().join(name)) {
                lines.extend(t.lines().map(|l| l.to_string()));
            }
        }
        lines
    }

    fn load_events(&mut self) {
        let lines = Self::read_log();
        if let Some(last) = lines.iter().rev().find(|l| l.contains("Connected to the UPS: ") || l.contains("Contact back with the UPS: ")) {
            let desc = last.split("UPS: ").nth(1).unwrap_or("").to_string();
            self.va = desc.split('(').nth(1).and_then(|r| r.split(" VA").next()).and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
            self.model = desc;
        }
        if self.events == 0 {
            return;
        }
        unsafe {
            SendMessageW(self.events, WM_SETREDRAW, 0, 0);
            SendMessageW(self.events, LB_RESETCONTENT, 0, 0);
            for l in lines.iter().rev().filter(|l| !self.problems_only || is_problem(l)).take(3000) {
                let t = w(l);
                SendMessageW(self.events, LB_ADDSTRING, 0, t.as_ptr() as isize);
            }
            SendMessageW(self.events, WM_SETREDRAW, 1, 0);
            InvalidateRect(self.events, null(), 1);
        }
    }

    fn client(&self) -> RECT {
        let mut r: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.hwnd, &mut r) };
        r
    }

    fn tab_rects(&self) -> [(Tab, &'static str, RECT); 4] {
        let r = self.client();
        let (tw, th, top) = (self.s(110), self.s(34), self.s(14));
        let right = r.right - self.s(20);
        let rect = |i: i32| RECT { left: right - (4 - i) * tw, top, right: right - (3 - i) * tw - self.s(6), bottom: top + th };
        [(Tab::Dashboard, "Dashboard", rect(0)), (Tab::History, "History", rect(1)), (Tab::Events, "Events", rect(2)), (Tab::Settings, "Settings", rect(3))]
    }

    fn range_rects(&self) -> [(u32, &'static str, RECT); 4] {
        let top = self.s(72);
        let r = |i: i32| RECT { left: self.s(20) + i * self.s(96), top, right: self.s(20) + i * self.s(96) + self.s(88), bottom: top + self.s(30) };
        [(60, "1 hour", r(0)), (360, "6 hours", r(1)), (1440, "24 hours", r(2)), (10080, "7 days", r(3))]
    }

    unsafe fn tray_add(&mut self) {
        let mut d = tray_data(self.hwnd);
        let (state, color) = overall(self);
        self.tray_icon = dot_icon(color);
        self.tray_color = color;
        self.tray_tip = tip_text(self, state);
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = self.tray_icon;
        set_tip(&mut d, &self.tray_tip);
        Shell_NotifyIconW(NIM_ADD, &d);
        self.tray = true;
    }

    unsafe fn tray_remove(&mut self) {
        if !self.tray {
            return;
        }
        let d = tray_data(self.hwnd);
        Shell_NotifyIconW(NIM_DELETE, &d);
        if self.tray_icon != 0 {
            DestroyIcon(self.tray_icon);
            self.tray_icon = 0;
        }
        self.tray = false;
    }

    unsafe fn tray_update(&mut self) {
        if !self.tray {
            return;
        }
        let (state, color) = overall(self);
        let tip = tip_text(self, state);
        if color == self.tray_color && tip == self.tray_tip {
            return;
        }
        let mut d = tray_data(self.hwnd);
        d.uFlags = NIF_TIP;
        let old = self.tray_icon;
        if color != self.tray_color {
            self.tray_icon = dot_icon(color);
            self.tray_color = color;
            d.uFlags |= NIF_ICON;
            d.hIcon = self.tray_icon;
        }
        self.tray_tip = tip;
        set_tip(&mut d, &self.tray_tip);
        Shell_NotifyIconW(NIM_MODIFY, &d);
        if old != self.tray_icon && old != 0 {
            DestroyIcon(old);
        }
    }

    fn layout(&self) {
        let r = self.client();
        let top = self.s(64);
        unsafe {
            let show = |h: HWND, on: bool| {
                ShowWindow(h, if on { SW_SHOW } else { SW_HIDE });
            };
            MoveWindow(self.events, self.s(20), top + self.s(44), r.right - self.s(40), r.bottom - top - self.s(64), 1);
            show(self.events, self.tab == Tab::Events);
            let problems = self.control(ID_PROBLEMS);
            MoveWindow(problems, self.s(22), top + self.s(10), self.s(24), self.s(24), 1);
            show(problems, self.tab == Tab::Events);

            let x = self.s(370);
            let row = |i: i32| top + self.s(24) + i * self.s(42);
            let place = |id: isize, i: i32, width: i32, height: i32| {
                let h = self.control(id);
                MoveWindow(h, x, row(i), self.s(width), self.s(height), 1);
                show(h, self.tab == Tab::Settings);
            };
            place(ID_ACTION, 0, 200, 200);
            place(ID_AFTER, 1, 80, 28);
            place(ID_CAPACITY, 2, 80, 28);
            place(ID_RUNTIME, 3, 80, 28);
            place(ID_COUNTDOWN, 4, 80, 28);
            place(ID_POLL, 5, 80, 28);
            place(ID_NOTIFY, 6, 24, 24);
            place(ID_DRYRUN, 7, 24, 24);
            place(ID_UPSOFF, 8, 24, 24);
            place(ID_UPSOFF_MIN, 9, 80, 28);
            place(ID_SAVE, 10, 140, 34);
            let rx = self.s(620);
            let put = |id: isize, x: i32, i: i32, width: i32, height: i32| {
                let h = self.control(id);
                MoveWindow(h, x, row(i), self.s(width), self.s(height), 1);
                show(h, self.tab == Tab::Settings);
            };
            put(ID_TEST, rx, 1, 155, 32);
            put(ID_STOPTEST, rx + self.s(165), 1, 155, 32);
            put(ID_BEEP_ON, rx, 2, 155, 32);
            put(ID_BEEP_OFF, rx + self.s(165), 2, 155, 32);
            put(ID_TRAY, rx, 7, 24, 24);
        }
    }

    fn settings_to_controls(&self) {
        unsafe {
            let sel = match self.cfg.action {
                Action::Shutdown => 0,
                Action::Hibernate => 1,
                Action::None => 2,
            };
            SendMessageW(self.control(ID_ACTION), CB_SETCURSEL, sel, 0);
            for (id, v) in [
                (ID_AFTER, self.cfg.after_minutes),
                (ID_CAPACITY, self.cfg.min_capacity),
                (ID_RUNTIME, self.cfg.min_runtime),
                (ID_COUNTDOWN, self.cfg.countdown_seconds),
                (ID_POLL, self.cfg.poll_seconds),
                (ID_UPSOFF_MIN, self.cfg.ups_off_minutes),
            ] {
                let t = w(&v.to_string());
                SetWindowTextW(self.control(id), t.as_ptr());
            }
            SendMessageW(self.control(ID_NOTIFY), BM_SETCHECK, self.cfg.notify as usize, 0);
            SendMessageW(self.control(ID_DRYRUN), BM_SETCHECK, self.cfg.dry_run as usize, 0);
            SendMessageW(self.control(ID_UPSOFF), BM_SETCHECK, self.cfg.ups_off as usize, 0);
            SendMessageW(self.control(ID_TRAY), BM_SETCHECK, tray_at_signin() as usize, 0);
        }
    }

    fn number(&self, id: isize) -> Option<u32> {
        let mut buf = [0u16; 16];
        let n = unsafe { GetWindowTextW(self.control(id), buf.as_mut_ptr(), 16) };
        String::from_utf16_lossy(&buf[..n as usize]).trim().parse().ok()
    }

    fn save(&mut self) {
        let mut c = self.cfg.clone();
        c.action = match unsafe { SendMessageW(self.control(ID_ACTION), CB_GETCURSEL, 0, 0) } {
            1 => Action::Hibernate,
            2 => Action::None,
            _ => Action::Shutdown,
        };
        if c.action == Action::Hibernate && !power::hibernate_available() {
            self.status_text = "Hibernation is turned off in Windows: it would shut down instead.".into();
        }
        c.after_minutes = self.number(ID_AFTER).unwrap_or(c.after_minutes).min(600);
        c.min_capacity = self.number(ID_CAPACITY).unwrap_or(c.min_capacity).clamp(5, 90);
        c.min_runtime = self.number(ID_RUNTIME).unwrap_or(c.min_runtime).clamp(1, 60);
        c.countdown_seconds = self.number(ID_COUNTDOWN).unwrap_or(c.countdown_seconds).clamp(10, 600);
        c.poll_seconds = self.number(ID_POLL).unwrap_or(c.poll_seconds).clamp(1, 60);
        c.notify = unsafe { SendMessageW(self.control(ID_NOTIFY), BM_GETCHECK, 0, 0) } == 1;
        c.dry_run = unsafe { SendMessageW(self.control(ID_DRYRUN), BM_GETCHECK, 0, 0) } == 1;
        c.ups_off = unsafe { SendMessageW(self.control(ID_UPSOFF), BM_GETCHECK, 0, 0) } == 1;
        c.ups_off_minutes = self.number(ID_UPSOFF_MIN).unwrap_or(c.ups_off_minutes).clamp(1, 10);
        match c.save() {
            Ok(()) => {
                self.cfg = c;
                if !self.status_text.starts_with("Hibernation") {
                    self.status_text = "Saved. The service applies it within a few seconds.".into();
                }
            }
            Err(e) => self.status_text = format!("Could not save: {e}"),
        }
        self.settings_to_controls();
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }
}

unsafe fn fill(dc: HDC, r: &RECT, color: u32) {
    let b = CreateSolidBrush(color);
    FillRect(dc, r, b);
    DeleteObject(b);
}

unsafe fn round(dc: HDC, r: &RECT, color: u32, radius: i32) {
    let b = CreateSolidBrush(color);
    let old_b = SelectObject(dc, b);
    let old_p = SelectObject(dc, GetStockObject(NULL_PEN));
    RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
    SelectObject(dc, old_b);
    SelectObject(dc, old_p);
    DeleteObject(b);
}

unsafe fn text(dc: HDC, s: &str, font: HFONT, color: u32, r: RECT, flags: u32) {
    if s.is_empty() {
        return; // DrawTextW reads the (dangling) pointer of an empty string
    }
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut r = r;
    SelectObject(dc, font);
    SetTextColor(dc, color);
    DrawTextW(dc, t.as_ptr(), t.len() as i32, &mut r, flags | DT_NOPREFIX);
}

const PROBLEM_WORDS: [&str; 16] = [
    "POWER CUT", "Power is back", "FAULT", "WARNING", "warning", "BATTERY LOW", "No contact", "Contact back", "Countdown", "FAILED",
    "DRY RUN", "Shutting down", "Hibernating", "Cancelled", "acting", "Could not",
];

fn is_problem(line: &str) -> bool {
    PROBLEM_WORDS.iter().any(|w| line.contains(w))
}

fn overall(app: &App) -> (&'static str, u32) {
    let (age, v) = match &app.values {
        Some((age, v)) => (*age, Some(v)),
        None => (i64::MAX, None),
    };
    let fresh = v.is_some() && age < 20_000;
    let connected = fresh && v.map(|v| v.flags & share::CONNECTED != 0).unwrap_or(false);
    let flags = if connected { v.unwrap().flags } else { 0 };
    if !app.service_running {
        ("Service not running", RED)
    } else if !fresh {
        ("No data from the service", RED)
    } else if !connected {
        ("UPS not connected", RED)
    } else if flags & share::FAULT != 0 {
        ("UPS FAULT", RED)
    } else if flags & share::ON_BATTERY != 0 {
        ("On battery", ORANGE)
    } else if v.map(|v| v.warnings != 0).unwrap_or(false) {
        ("On mains power, with a warning", ORANGE)
    } else {
        ("On mains power", GREEN)
    }
}

fn tip_text(app: &App, state: &str) -> String {
    let mut t = format!("UPS Guard: {state}");
    if let Some((age, v)) = &app.values {
        if *age < 20_000 && v.flags & share::CONNECTED != 0 {
            t.push_str(&format!("\nLoad {}  ·  battery {}", num(v.numbers[4], 0, " %"), num(v.numbers[6], 0, " %")));
        }
    }
    t
}

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut d: NOTIFYICONDATAW = std::mem::zeroed();
    d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = hwnd;
    d.uID = 1;
    d
}

fn set_tip(d: &mut NOTIFYICONDATAW, tip: &str) {
    let t: Vec<u16> = tip.encode_utf16().take(127).collect();
    d.szTip = [0; 128];
    d.szTip[..t.len()].copy_from_slice(&t);
}

/// A small round icon of one color, for the tray.
unsafe fn dot_icon(color: u32) -> HICON {
    let size = GetSystemMetrics(SM_CXSMICON).max(16);
    let screen = GetDC(0);
    let dc = CreateCompatibleDC(screen);
    let mask = CreateBitmap(size, size, 1, 1, null());
    let image = CreateCompatibleBitmap(screen, size, size);
    let old = SelectObject(dc, mask);
    PatBlt(dc, 0, 0, size, size, WHITENESS);
    SelectObject(dc, GetStockObject(BLACK_BRUSH));
    SelectObject(dc, GetStockObject(BLACK_PEN));
    Ellipse(dc, 1, 1, size - 1, size - 1);
    SelectObject(dc, image);
    PatBlt(dc, 0, 0, size, size, BLACKNESS);
    let brush = CreateSolidBrush(color);
    SelectObject(dc, brush);
    SelectObject(dc, GetStockObject(NULL_PEN));
    Ellipse(dc, 1, 1, size, size);
    SelectObject(dc, old);
    DeleteObject(brush);
    DeleteDC(dc);
    ReleaseDC(0, screen);
    let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: image };
    let icon = CreateIconIndirect(&info);
    DeleteObject(mask);
    DeleteObject(image);
    icon
}

fn tray_at_signin() -> bool {
    let (k, v) = (w(RUN_KEY), w(RUN_VALUE));
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0 }
}

fn set_tray_at_signin(on: bool) -> bool {
    let (k, v) = (w(RUN_KEY), w(RUN_VALUE));
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return false };
            let cmd = w(&format!("\"{}\" --tray", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr(), REG_SZ, cmd.as_ptr() as *const c_void, (cmd.len() * 2) as u32) == 0
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr());
            r == 0 || r == ERROR_FILE_NOT_FOUND
        }
    }
}

unsafe fn show_main(hwnd: HWND) {
    ShowWindow(hwnd, SW_SHOW);
    if IsIconic(hwnd) != 0 {
        ShowWindow(hwnd, SW_RESTORE);
    }
    SetForegroundWindow(hwnd);
    PostMessageW(hwnd, WM_TIMER, TIMER, 0);
}

fn local(minute: u32) -> SYSTEMTIME {
    unsafe {
        let v: u64 = (minute as u64 * 60 + 11_644_473_600) * 10_000_000;
        let ft = FILETIME { dwLowDateTime: v as u32, dwHighDateTime: (v >> 32) as u32 };
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut loc: SYSTEMTIME = std::mem::zeroed();
        FileTimeToSystemTime(&ft, &mut utc);
        SystemTimeToTzSpecificLocalTime(null(), &utc, &mut loc);
        loc
    }
}

fn time_label(minute: u32, with_day: bool) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let t = local(minute);
    if with_day {
        format!("{} {:02}:{:02}", DAYS[t.wDayOfWeek as usize % 7], t.wHour, t.wMinute)
    } else {
        format!("{:02}:{:02}", t.wHour, t.wMinute)
    }
}

struct Series {
    get: fn(&history::Record) -> f32,
    color: u32,
    width: i32,
}

type Band = (fn(&history::Record) -> f32, fn(&history::Record) -> f32, u32);

#[allow(clippy::too_many_arguments)]
unsafe fn chart(app: &App, dc: HDC, rc: RECT, title: &str, now_text: &str, recs: &[&history::Record], since: u32, span: u32, lo: f32, hi: f32, unit: &str, band: Option<Band>, lines: &[Series]) {
    let s = |v: i32| app.s(v);
    round(dc, &rc, CARD, s(14));
    text(dc, title, app.fonts.small, DIM, RECT { left: rc.left + s(18), top: rc.top + s(12), right: rc.right - s(220), bottom: rc.top + s(30) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
    text(dc, now_text, app.fonts.bold, TEXT, RECT { left: rc.right - s(320), top: rc.top + s(10), right: rc.right - s(18), bottom: rc.top + s(30) }, DT_RIGHT | DT_SINGLELINE);
    let p = RECT { left: rc.left + s(56), top: rc.top + s(38), right: rc.right - s(18), bottom: rc.bottom - s(26) };
    let pw = (p.right - p.left).max(1);
    let ph = (p.bottom - p.top).max(1);
    let span = span.max(1);
    let y_of = |v: f32| p.bottom - (((v - lo) / (hi - lo)).clamp(0.0, 1.0) * ph as f32) as i32;
    let x_of = |m: u32| p.left + (m.saturating_sub(since) as f64 * pw as f64 / span as f64) as i32;

    for v in [lo, (lo + hi) / 2.0, hi] {
        let y = y_of(v);
        fill(dc, &RECT { left: p.left, top: y, right: p.right, bottom: y + 1 }, LINE);
        text(dc, &format!("{v:.0}{unit}"), app.fonts.small, DIM, RECT { left: rc.left + s(4), top: y - s(9), right: p.left - s(8), bottom: y + s(9) }, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
    }
    for r in recs.iter().filter(|r| r.flags & history::ON_BATTERY != 0) {
        let x0 = x_of(r.minute);
        let x1 = x_of(r.minute + 1).max(x0 + 1).min(p.right);
        fill(dc, &RECT { left: x0, top: p.top, right: x1, bottom: p.bottom }, BATTERY_BG);
    }

    let n = (pw as u32).min(span).max(1) as usize;
    let bucket = |m: u32| ((m.saturating_sub(since) as u64 * n as u64 / span as u64) as usize).min(n - 1);
    let bx = |i: usize| p.left + ((i as f64 + 0.5) * pw as f64 / n as f64) as i32;
    if let Some((low, high, color)) = band {
        let mut mins = vec![f32::NAN; n];
        let mut maxs = vec![f32::NAN; n];
        for r in recs {
            let i = bucket(r.minute);
            let (a, b) = (low(r), high(r));
            if a.is_finite() {
                mins[i] = if mins[i].is_nan() { a } else { mins[i].min(a) };
            }
            if b.is_finite() {
                maxs[i] = if maxs[i].is_nan() { b } else { maxs[i].max(b) };
            }
        }
        let width = (pw / n as i32).max(1);
        for i in 0..n {
            if mins[i].is_finite() && maxs[i].is_finite() {
                let x = bx(i) - width / 2;
                let (y0, y1) = (y_of(maxs[i]), y_of(mins[i]));
                fill(dc, &RECT { left: x, top: y0, right: x + width, bottom: (y1 + 1).max(y0 + 2) }, color);
            }
        }
    }
    for line in lines {
        let mut sum = vec![0f64; n];
        let mut count = vec![0u32; n];
        for r in recs {
            let v = (line.get)(r);
            if v.is_finite() {
                let i = bucket(r.minute);
                sum[i] += v as f64;
                count[i] += 1;
            }
        }
        let pen = CreatePen(PS_SOLID, s(line.width).max(1), line.color);
        let old = SelectObject(dc, pen);
        let draw = |pts: &mut Vec<POINT>| {
            if pts.len() == 1 {
                let p0 = pts[0];
                pts.push(POINT { x: p0.x + 1, y: p0.y });
            }
            if pts.len() >= 2 {
                Polyline(dc, pts.as_ptr(), pts.len() as i32);
            }
            pts.clear();
        };
        let mut pts: Vec<POINT> = Vec::new();
        for i in 0..n {
            if count[i] > 0 {
                pts.push(POINT { x: bx(i), y: y_of((sum[i] / count[i] as f64) as f32) });
            } else {
                draw(&mut pts);
            }
        }
        draw(&mut pts);
        SelectObject(dc, old);
        DeleteObject(pen);
    }

    let with_day = span > 1440;
    for k in 0..=4u32 {
        let m = since + span * k / 4;
        let x = x_of(m);
        let half = s(60);
        let (l, r2, f) = if k == 0 { (x, x + 2 * half, DT_LEFT) } else if k == 4 { (x - 2 * half, x, DT_RIGHT) } else { (x - half, x + half, DT_CENTER) };
        text(dc, &time_label(m, with_day), app.fonts.small, DIM, RECT { left: l, top: p.bottom + s(6), right: r2, bottom: p.bottom + s(24) }, f | DT_SINGLELINE);
    }
}

unsafe fn paint_history(app: &App, dc: HDC, r: RECT) {
    let s = |v: i32| app.s(v);
    let ranges = app.range_rects();
    for (mins, name, rc) in ranges {
        let on = mins == app.range;
        round(dc, &rc, if on { ACCENT } else { CARD }, s(8));
        text(dc, name, app.fonts.bold, if on { BG } else { DIM }, rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    let now = history::now_minute();
    let span = app.range;
    let since = now.saturating_sub(span);
    let recs: Vec<&history::Record> = app.history.iter().filter(|x| x.minute >= since && x.minute <= now).collect();
    let (mut cuts, mut on_battery) = (0u32, 0u32);
    let mut prev: Option<(u32, bool)> = None;
    for x in &recs {
        let b = x.flags & history::ON_BATTERY != 0;
        if b {
            on_battery += 1;
            if !matches!(prev, Some((m, true)) if x.minute <= m + 2) {
                cuts += 1;
            }
        }
        prev = Some((x.minute, b));
    }
    let summary = if recs.is_empty() {
        "No history for this period yet: the service saves one point a minute.".to_string()
    } else if cuts == 0 {
        "No power cut in this period".to_string()
    } else {
        format!("{cuts} power cut{} in this period, {on_battery} min on battery in total (orange)", if cuts > 1 { "s" } else { "" })
    };
    let pr = ranges[0].2;
    text(dc, &summary, app.fonts.normal, DIM, RECT { left: ranges[3].2.right + s(20), top: pr.top, right: r.right - s(20), bottom: pr.bottom }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    let area_top = pr.bottom + s(12);
    let area_bottom = r.bottom - s(16);
    let gap = s(12);
    let h = ((area_bottom - area_top - 2 * gap) / 3).max(s(80));
    let card = |i: i32| RECT { left: s(20), top: area_top + i * (h + gap), right: r.right - s(20), bottom: area_top + i * (h + gap) + h };
    let last = recs.last();
    let lastv = |f: fn(&history::Record) -> f32, unit: &str| last.map(|x| num(f(x) as f64, 0, unit)).unwrap_or_else(|| "–".into());
    chart(
        app,
        dc,
        card(0),
        "LOAD (average, and the peak of each minute)",
        &format!("now {}", lastv(|x| x.load_avg, " %")),
        &recs,
        since,
        span,
        0.0,
        100.0,
        " %",
        None,
        &[Series { get: |x| x.load_max, color: LOAD_PEAK, width: 1 }, Series { get: |x| x.load_avg, color: ACCENT, width: 2 }],
    );
    chart(
        app,
        dc,
        card(1),
        "BATTERY CHARGE",
        &format!("now {}", lastv(|x| x.capacity, " %")),
        &recs,
        since,
        span,
        0.0,
        100.0,
        " %",
        None,
        &[Series { get: |x| x.capacity, color: GREEN, width: 2 }],
    );
    let (mut vmin, mut vmax) = (f32::MAX, f32::MIN);
    for x in &recs {
        for v in [x.input_min, x.input_max, x.output_avg] {
            if v.is_finite() && v > 50.0 {
                vmin = vmin.min(v);
                vmax = vmax.max(v);
            }
        }
    }
    let (lo, hi) = if vmin <= vmax { (((vmin - 5.0) / 10.0).floor() * 10.0, ((vmax + 5.0) / 10.0).ceil() * 10.0) } else { (200.0, 250.0) };
    chart(
        app,
        dc,
        card(2),
        "VOLTAGE: wall input (blue band, lowest to highest), output to the PC (green)",
        &format!("in {}  ·  out {}", lastv(|x| x.input_max, " V"), lastv(|x| x.output_avg, " V")),
        &recs,
        since,
        span,
        lo,
        hi,
        " V",
        Some((|x| x.input_min, |x| x.input_max, VOLT_BAND)),
        &[Series { get: |x| x.output_avg, color: GREEN, width: 2 }],
    );
}

fn num(v: f64, digits: usize, unit: &str) -> String {
    if v.is_nan() { "–".into() } else { format!("{v:.digits$}{unit}") }
}

fn action_text(c: &Config) -> String {
    let what = match c.action {
        Action::Shutdown => "shut down",
        Action::Hibernate => "hibernate",
        Action::None => return "Protection off (action: do nothing)".into(),
    };
    let after = if c.after_minutes > 0 { format!("after {} min on battery, or ", c.after_minutes) } else { String::new() };
    format!("Will {what} {after}at {} % / {} min of battery left", c.min_capacity, c.min_runtime)
}

unsafe fn paint(app: &App, dc: HDC) {
    let r = app.client();
    fill(dc, &r, BG);
    SetBkMode(dc, TRANSPARENT as i32);
    let s = |v: i32| app.s(v);

    text(dc, "UPS Guard", app.fonts.mid, TEXT, RECT { left: s(20), top: s(14), right: s(400), bottom: s(50) }, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    for (tab, name, tr) in app.tab_rects() {
        let on = tab == app.tab;
        round(dc, &tr, if on { ACCENT } else { CARD }, s(8));
        text(dc, name, app.fonts.bold, if on { BG } else { DIM }, tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    let top = s(64);
    match app.tab {
        Tab::Dashboard => paint_dashboard(app, dc, r, top),
        Tab::History => paint_history(app, dc, r),
        Tab::Events => {
            text(dc, "Problems only (warnings, faults, power cuts, actions)", app.fonts.normal, TEXT, RECT { left: s(54), top: top + s(10), right: r.right - s(20), bottom: top + s(34) }, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        }
        Tab::Settings => {
            let labels = [
                ("When the power is out too long", "Hibernate keeps your open apps (needs hibernation on)"),
                ("After this long on battery (min)", "0 = only when the battery gets low"),
                ("Or when the charge falls to (%)", ""),
                ("Or when runtime left falls to (min)", ""),
                ("Warning before acting (s)", "With OK (now) and Cancel buttons"),
                ("Check the UPS every (s)", "1 to 60. On battery it always checks every second"),
                ("Show messages on screen", "Power cut, power back, countdown"),
                ("Test mode (dry run)", "Only writes what it would do in the log"),
                ("Then also turn the UPS off", "Saves the battery; back on when mains returns"),
                ("UPS turns off after (min)", "1 to 10: time for Windows to finish"),
            ];
            let row = |i: i32| top + s(24) + i * s(42);
            for (i, (l, hint)) in labels.iter().enumerate() {
                let y = row(i as i32);
                text(dc, l, app.fonts.normal, TEXT, RECT { left: s(24), top: y, right: s(360), bottom: y + s(20) }, DT_LEFT | DT_SINGLELINE);
                text(dc, hint, app.fonts.small, DIM, RECT { left: s(24), top: y + s(19), right: s(360), bottom: y + s(38) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            let y = row(10) + s(42);
            text(dc, &app.status_text, app.fonts.normal, GREEN, RECT { left: s(24), top: y, right: s(600), bottom: y + s(24) }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            let y = y + s(28);
            text(dc, &format!("Settings file: {}", config::path().display()), app.fonts.small, DIM, RECT { left: s(24), top: y, right: s(600), bottom: y + s(20) }, DT_LEFT | DT_SINGLELINE);

            let rx = s(620);
            let rr = r.right - s(20);
            text(dc, "UPS CONTROLS", app.fonts.small, DIM, RECT { left: rx, top: row(0), right: rr, bottom: row(0) + s(18) }, DT_LEFT | DT_SINGLELINE);
            text(dc, "Sent to the UPS by the service; the answer shows below", app.fonts.small, DIM, RECT { left: rx, top: row(0) + s(19), right: rr, bottom: row(0) + s(38) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            text(dc, &app.control_text, app.fonts.normal, TEXT, RECT { left: rx, top: row(3) + s(4), right: rr, bottom: row(5) + s(30) }, DT_LEFT | DT_WORDBREAK);
            text(dc, "TRAY ICON", app.fonts.small, DIM, RECT { left: rx, top: row(6) + s(10), right: rr, bottom: row(6) + s(30) }, DT_LEFT | DT_SINGLELINE);
            text(dc, "Show in the tray, start at sign-in", app.fonts.normal, TEXT, RECT { left: rx + s(32), top: row(7), right: rr, bottom: row(7) + s(20) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            text(dc, "Green OK, orange battery or warning, red problem", app.fonts.small, DIM, RECT { left: rx + s(32), top: row(7) + s(19), right: rr, bottom: row(7) + s(38) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }
}

unsafe fn paint_dashboard(app: &App, dc: HDC, r: RECT, top: i32) {
    let s = |v: i32| app.s(v);
    let m = s(20);
    let gap = s(14);
    let width = r.right - 2 * m;

    let (age, v) = match &app.values {
        Some((age, v)) => (*age, Some(v)),
        None => (i64::MAX, None),
    };
    let fresh = v.is_some() && age < 20_000;
    let connected = fresh && v.map(|v| v.flags & share::CONNECTED != 0).unwrap_or(false);
    let n = |i: usize| if connected { v.unwrap().numbers[i] } else { f64::NAN };
    let flags = if connected { v.unwrap().flags } else { 0 };

    let (state, color) = overall(app);

    // Status card
    let card = RECT { left: m, top: top + s(6), right: r.right - m, bottom: top + s(116) };
    round(dc, &card, CARD, s(14));
    let dot = RECT { left: card.left + s(22), top: card.top + s(30), right: card.left + s(40), bottom: card.top + s(48) };
    let b = CreateSolidBrush(color);
    let ob = SelectObject(dc, b);
    let op = SelectObject(dc, GetStockObject(NULL_PEN));
    Ellipse(dc, dot.left, dot.top, dot.right, dot.bottom);
    SelectObject(dc, ob);
    SelectObject(dc, op);
    DeleteObject(b);
    text(dc, state, app.fonts.mid, color, RECT { left: card.left + s(52), top: card.top + s(18), right: card.right - s(20), bottom: card.top + s(60) }, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    let mut sub = if app.model.is_empty() { "UPS".to_string() } else { app.model.clone() };
    if flags & share::ON_BATTERY != 0 {
        let secs = n(10);
        if !secs.is_nan() {
            sub = format!("{sub}  ·  on battery for {} min {} s", secs as u64 / 60, secs as u64 % 60);
        }
    }
    if flags & share::ACTION_PENDING != 0 {
        sub = format!("{sub}  ·  COUNTDOWN RUNNING");
    }
    text(dc, &sub, app.fonts.normal, DIM, RECT { left: card.left + s(52), top: card.top + s(58), right: card.right - s(20), bottom: card.top + s(80) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
    let mut prot = action_text(&app.cfg);
    if app.cfg.dry_run {
        prot = format!("TEST MODE  ·  {prot}");
    }
    text(dc, &prot, app.fonts.small, if app.cfg.dry_run { ORANGE } else { DIM }, RECT { left: card.left + s(52), top: card.top + s(80), right: card.right - s(20), bottom: card.top + s(100) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);

    // Value cards
    let row = |y: i32, h: i32, count: i32, i: i32| {
        let cw = (width - gap * (count - 1)) / count;
        RECT { left: m + i * (cw + gap), top: y, right: m + i * (cw + gap) + cw, bottom: y + h }
    };
    let value_card = |rc: RECT, title: &str, value: String, sub: String, bar: Option<(f64, u32)>| {
        round(dc, &rc, CARD, s(14));
        text(dc, title, app.fonts.small, DIM, RECT { left: rc.left + s(18), top: rc.top + s(14), right: rc.right - s(14), bottom: rc.top + s(32) }, DT_LEFT | DT_SINGLELINE);
        text(dc, &value, app.fonts.big, TEXT, RECT { left: rc.left + s(16), top: rc.top + s(32), right: rc.right - s(14), bottom: rc.top + s(84) }, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        text(dc, &sub, app.fonts.small, DIM, RECT { left: rc.left + s(18), top: rc.top + s(84), right: rc.right - s(14), bottom: rc.top + s(102) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        if let Some((frac, c)) = bar {
            let track = RECT { left: rc.left + s(18), top: rc.bottom - s(18), right: rc.right - s(18), bottom: rc.bottom - s(12) };
            round(dc, &track, LINE, s(6));
            if !frac.is_nan() {
                let f = frac.clamp(0.0, 1.0);
                let fillr = RECT { right: track.left + ((track.right - track.left) as f64 * f) as i32, ..track };
                if fillr.right > fillr.left {
                    round(dc, &fillr, c, s(6));
                }
            }
        }
    };

    let y1 = card.bottom + gap;
    let load = n(4);
    let watts = if app.va > 0.0 && !load.is_nan() { format!("about {:.0} W of {:.0} W", load / 100.0 * app.va * 0.9, app.va * 0.9) } else { String::new() };
    let load_color = if load > 80.0 { RED } else if load > 60.0 { ORANGE } else { ACCENT };
    value_card(row(y1, s(132), 4, 0), "LOAD", num(load, 0, " %"), watts, Some((load / 100.0, load_color)));
    let cap = n(6);
    let cap_color = if cap < 30.0 { RED } else if cap < 60.0 { ORANGE } else { GREEN };
    value_card(row(y1, s(132), 4, 1), "BATTERY", num(cap, 0, " %"), format!("{} {}", num(n(5), 1, " V"), if flags & share::BATTERY_LOW != 0 { " ·  LOW" } else { "" }), Some((cap / 100.0, cap_color)));
    value_card(row(y1, s(132), 4, 2), "RUNTIME LEFT", num(n(7), 0, " min"), "at the current load".into(), None);
    value_card(row(y1, s(132), 4, 3), "UPS TEMPERATURE", num(n(8), 1, " °C"), String::new(), None);

    let y2 = y1 + s(132) + gap;
    value_card(row(y2, s(112), 2, 0), "INPUT (WALL)", num(n(0), 1, " V"), num(n(1), 1, " Hz"), None);
    value_card(row(y2, s(112), 2, 1), "OUTPUT (TO THE PC)", num(n(2), 1, " V"), format!("{}  ·  {}", num(n(3), 1, " Hz"), num(n(9), 1, " A")), None);

    let y3 = y2 + s(112) + gap;
    let hc = RECT { left: m, top: y3, right: r.right - m, bottom: y3 + s(118) };
    round(dc, &hc, CARD, s(14));
    text(dc, "HEALTH", app.fonts.small, DIM, RECT { left: hc.left + s(18), top: hc.top + s(14), right: hc.right - s(14), bottom: hc.top + s(32) }, DT_LEFT | DT_SINGLELINE);
    let mut problems: Vec<(String, u32)> = Vec::new();
    if connected {
        let mode = v.map(|v| v.mode).unwrap_or(b'?');
        if flags & share::FAULT != 0 {
            problems.push(("The UPS reports a fault: check its display".into(), RED));
        }
        if flags & share::BATTERY_LOW != 0 {
            problems.push(("Battery low".into(), RED));
        }
        if mode == b'Y' {
            problems.push(("Bypass mode: the PC gets wall power directly, not through the inverter".into(), ORANGE));
        }
        if mode == b'T' {
            problems.push(("Battery self-test running".into(), ACCENT));
        }
        let mask = v.map(|v| v.warnings).unwrap_or(0);
        for bit in 0..64usize {
            if mask & (1u64 << bit) != 0 && !(bit == 7 && flags & share::BATTERY_LOW != 0) {
                problems.push((ups::warning_text(bit), if ups::warning_serious(bit) { RED } else { ORANGE }));
            }
        }
    }
    let lines: Vec<(String, u32)> = if !connected {
        vec![("Unknown: no data from the UPS".into(), DIM)]
    } else if problems.is_empty() {
        vec![("No problems: no fault, no warning from the UPS".into(), GREEN)]
    } else if problems.len() > 6 {
        let more = problems.len() - 5;
        problems.into_iter().take(5).chain(std::iter::once((format!("+{more} more (see Events)"), DIM))).collect()
    } else {
        problems
    };
    let col_w = (hc.right - hc.left - s(36)) / 2;
    for (i, (t, c)) in lines.iter().enumerate() {
        let (col, rowi) = ((i / 3) as i32, (i % 3) as i32);
        let x = hc.left + s(18) + col * col_w;
        let y = hc.top + s(38) + rowi * s(24);
        let b = CreateSolidBrush(*c);
        let ob = SelectObject(dc, b);
        let op = SelectObject(dc, GetStockObject(NULL_PEN));
        Ellipse(dc, x, y + s(6), x + s(10), y + s(16));
        SelectObject(dc, ob);
        SelectObject(dc, op);
        DeleteObject(b);
        text(dc, t, app.fonts.normal, TEXT, RECT { left: x + s(18), top: y, right: x + col_w - s(10), bottom: y + s(22) }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }

    let foot = if fresh { format!("Updated {:.0} s ago", age as f64 / 1000.0) } else { "Waiting for the service…".into() };
    text(dc, &foot, app.fonts.small, DIM, RECT { left: m, top: r.bottom - s(28), right: r.right - m, bottom: r.bottom - s(8) }, DT_RIGHT | DT_SINGLELINE);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            APP.with(|a| {
                if let Some(app) = a.try_borrow().ok().as_deref().and_then(|o| o.as_ref()) {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let dc = BeginPaint(hwnd, &mut ps);
                    let r = app.client();
                    let mem = CreateCompatibleDC(dc);
                    let bmp = CreateCompatibleBitmap(dc, r.right.max(1), r.bottom.max(1));
                    let old = SelectObject(mem, bmp);
                    paint(app, mem);
                    BitBlt(dc, 0, 0, r.right, r.bottom, mem, 0, 0, SRCCOPY);
                    SelectObject(mem, old);
                    DeleteObject(bmp);
                    DeleteDC(mem);
                    EndPaint(hwnd, &ps);
                } else {
                    ValidateRect(hwnd, null());
                }
            });
            0
        }
        WM_ERASEBKGND => 1,
        WM_TIMER => {
            APP.with(|a| {
                if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                    if app.tray && IsWindowVisible(hwnd) == 0 {
                        if app.reader.is_none() {
                            app.reader = Reader::open();
                        }
                        app.values = app.reader.as_ref().and_then(|r| r.read());
                    } else {
                        app.refresh();
                        if matches!(app.tab, Tab::Dashboard | Tab::History) {
                            InvalidateRect(hwnd, null(), 0);
                        }
                    }
                    app.tray_update();
                }
            });
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            APP.with(|a| {
                if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                    for (tab, _, r) in app.tab_rects() {
                        if x >= r.left && x < r.right && y >= r.top && y < r.bottom && app.tab != tab {
                            app.tab = tab;
                            app.status_text.clear();
                            if tab == Tab::Settings {
                                app.cfg = Config::load();
                                app.settings_to_controls();
                            }
                            if tab == Tab::History {
                                app.history_stamp = None;
                                app.refresh();
                            }
                            app.layout();
                            InvalidateRect(hwnd, null(), 0);
                        }
                    }
                    if app.tab == Tab::History {
                        for (mins, _, r) in app.range_rects() {
                            if x >= r.left && x < r.right && y >= r.top && y < r.bottom && app.range != mins {
                                app.range = mins;
                                InvalidateRect(hwnd, null(), 0);
                            }
                        }
                    }
                }
            });
            0
        }
        WM_COMMAND => {
            let id = (wp & 0xFFFF) as isize;
            let request = match id {
                ID_TEST => Some("quick_test"),
                ID_STOPTEST => Some("stop_test"),
                ID_BEEP_ON => Some("beeper_on"),
                ID_BEEP_OFF => Some("beeper_off"),
                _ => None,
            };
            if let Some(req) = request {
                if id == ID_TEST {
                    let (t, c) = (w("Run a quick battery test now?\n\nThe UPS runs on its battery for about 10 seconds. The PC stays powered."), w("UPS Guard"));
                    if MessageBoxW(hwnd, t.as_ptr(), c.as_ptr(), MB_OKCANCEL | MB_ICONQUESTION) != IDOK {
                        return 0;
                    }
                }
                let start = APP.with(|a| {
                    if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                        if app.control_busy {
                            return false;
                        }
                        app.control_busy = true;
                        app.control_text = "Asking the UPS…".into();
                        InvalidateRect(hwnd, null(), 0);
                        true
                    } else {
                        false
                    }
                });
                if start {
                    std::thread::spawn(move || {
                        let answer = pipe::request(req);
                        unsafe { PostMessageW(hwnd, WM_CONTROL_DONE, 0, Box::into_raw(Box::new(answer)) as isize) };
                    });
                }
                return 0;
            }
            if id == ID_TRAY {
                APP.with(|a| {
                    if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                        let on = SendMessageW(app.control(ID_TRAY), BM_GETCHECK, 0, 0) == 1;
                        if set_tray_at_signin(on) {
                            if on && !app.tray {
                                app.tray_add();
                            }
                            if !on {
                                app.tray_remove();
                            }
                            app.status_text = if on { "Tray icon on. It also starts when you sign in; closing the window keeps it in the tray." } else { "Tray icon off." }.into();
                        } else {
                            app.status_text = "Could not change the sign-in setting.".into();
                            SendMessageW(app.control(ID_TRAY), BM_SETCHECK, (!on) as usize, 0);
                        }
                        InvalidateRect(hwnd, null(), 0);
                    }
                });
                return 0;
            }
            if id == ID_SAVE || id == ID_PROBLEMS {
                APP.with(|a| {
                    if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                        if id == ID_SAVE {
                            app.save();
                        } else {
                            app.problems_only = SendMessageW(app.control(ID_PROBLEMS), BM_GETCHECK, 0, 0) == 1;
                            app.load_events();
                        }
                    }
                });
            }
            0
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let dc = wp as HDC;
            let brush = if msg == WM_CTLCOLORBTN || msg == WM_CTLCOLORSTATIC { BG_BRUSH.load(std::sync::atomic::Ordering::Relaxed) } else { CARD_BRUSH.load(std::sync::atomic::Ordering::Relaxed) };
            SetTextColor(dc, TEXT);
            SetBkColor(dc, if msg == WM_CTLCOLORBTN || msg == WM_CTLCOLORSTATIC { BG } else { CARD });
            brush
        }
        WM_SIZE => {
            APP.with(|a| {
                if let Some(app) = a.try_borrow().ok().as_deref().and_then(|o| o.as_ref()) {
                    app.layout();
                    InvalidateRect(hwnd, null(), 0);
                }
            });
            0
        }
        WM_DPICHANGED => {
            let r = &*(lp as *const RECT);
            APP.with(|a| {
                if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                    app.dpi = (wp & 0xFFFF) as u32;
                    app.make_fonts();
                }
            });
            SetWindowPos(hwnd, 0, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            0
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lp as *mut MINMAXINFO);
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            info.ptMinTrackSize = POINT { x: 980 * dpi / 96, y: 700 * dpi / 96 };
            0
        }
        WM_CONTROL_DONE => {
            let answer = *Box::from_raw(lp as *mut String);
            APP.with(|a| {
                if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                    app.control_text = answer;
                    app.control_busy = false;
                    InvalidateRect(hwnd, null(), 0);
                }
            });
            0
        }
        WM_TRAY => {
            let event = (lp & 0xFFFF) as u32;
            if event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK {
                show_main(hwnd);
            } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                let menu = CreatePopupMenu();
                let (open, exit) = (w("Open UPS Guard"), w("Exit (the tray icon comes back at next sign-in)"));
                AppendMenuW(menu, MF_STRING, 1, open.as_ptr());
                AppendMenuW(menu, MF_STRING, 2, exit.as_ptr());
                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
                DestroyMenu(menu);
                if cmd == 1 {
                    show_main(hwnd);
                } else if cmd == 2 {
                    APP.with(|a| {
                        if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                            app.tray_remove();
                        }
                    });
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_CLOSE => {
            let tray = APP.with(|a| a.try_borrow().ok().map(|o| o.as_ref().map(|app| app.tray).unwrap_or(false)).unwrap_or(false));
            if tray {
                ShowWindow(hwnd, SW_HIDE);
            } else {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            APP.with(|a| {
                if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                    app.tray_remove();
                }
            });
            PostQuitMessage(0);
            0
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            APP.with(|a| {
                if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                    if app.tray {
                        app.tray = false;
                        app.tray_add();
                    }
                }
            });
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Modern-looking buttons, boxes and lists (common controls 6), without an embedded manifest.
unsafe fn enable_visual_styles() {
    let source = w("shell32.dll");
    let ctx = ACTCTXW {
        cbSize: size_of::<ACTCTXW>() as u32,
        dwFlags: 8, // ACTCTX_FLAG_RESOURCE_NAME_VALID
        lpSource: source.as_ptr(),
        wProcessorArchitecture: 0,
        wLangId: 0,
        lpAssemblyDirectory: null(),
        lpResourceName: 124 as *const u16,
        lpApplicationName: null(),
        hModule: 0,
    };
    let h = CreateActCtxW(&ctx);
    if h != INVALID_HANDLE_VALUE {
        let mut cookie = 0usize;
        ActivateActCtx(h, &mut cookie);
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let _ = std::fs::write(std::env::temp_dir().join("upsguard-app-crash.txt"), info.to_string());
    }));
    unsafe {
        // One window only: bring the open one to the front (a second tray start does nothing).
        let tray_mode = std::env::args().any(|a| a == "--tray");
        let class = w("UpsGuardApp");
        let existing = FindWindowW(class.as_ptr(), null());
        if existing != 0 {
            if !tray_mode {
                show_main(existing);
            }
            return;
        }
        let taskbar = w("TaskbarCreated");
        TASKBAR_CREATED.store(RegisterWindowMessageW(taskbar.as_ptr()), Ordering::Relaxed);

        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        enable_visual_styles();
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as *const u16),
            hCursor: LoadCursorW(0, IDC_ARROW),
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: LoadImageW(instance, 1 as *const u16, IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), 0) as HICON,
        };
        RegisterClassExW(&wc);

        let title = w("UPS Guard");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            0,
            0,
            instance,
            null(),
        );
        let dark: i32 = 1;
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark as *const i32 as *const c_void, 4);
        let dpi = GetDpiForWindow(hwnd).max(96);

        let child = |class: &str, style: u32, id: isize| -> HWND {
            let c = w(class);
            CreateWindowExW(0, c.as_ptr(), null(), WS_CHILD | style, 0, 0, 10, 10, hwnd, id, instance, null())
        };
        let dark_theme = |h: HWND, name: &str| {
            let n = w(name);
            SetWindowTheme(h, n.as_ptr(), null());
        };
        let combo = child("COMBOBOX", (CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL, ID_ACTION);
        for item in ["Shut down", "Hibernate", "Do nothing (only notify)"] {
            let t = w(item);
            SendMessageW(combo, CB_ADDSTRING, 0, t.as_ptr() as isize);
        }
        dark_theme(combo, "DarkMode_CFD");
        let mut controls = vec![(ID_ACTION, combo)];
        for id in [ID_AFTER, ID_CAPACITY, ID_RUNTIME, ID_COUNTDOWN, ID_POLL, ID_UPSOFF_MIN] {
            let e = child("EDIT", (ES_NUMBER as u32) | WS_BORDER | WS_TABSTOP, id);
            dark_theme(e, "DarkMode_CFD");
            controls.push((id, e));
        }
        for id in [ID_NOTIFY, ID_DRYRUN, ID_PROBLEMS, ID_UPSOFF, ID_TRAY] {
            let cb = child("BUTTON", (BS_AUTOCHECKBOX as u32) | WS_TABSTOP, id);
            dark_theme(cb, "DarkMode_Explorer");
            controls.push((id, cb));
        }
        let save = child("BUTTON", (BS_PUSHBUTTON as u32) | WS_TABSTOP, ID_SAVE);
        let st = w("Save");
        SetWindowTextW(save, st.as_ptr());
        dark_theme(save, "DarkMode_Explorer");
        controls.push((ID_SAVE, save));
        for (id, label) in [(ID_TEST, "Quick battery test"), (ID_STOPTEST, "Stop the test"), (ID_BEEP_ON, "Beeper sound on"), (ID_BEEP_OFF, "Beeper sound off")] {
            let b = child("BUTTON", (BS_PUSHBUTTON as u32) | WS_TABSTOP, id);
            let t = w(label);
            SetWindowTextW(b, t.as_ptr());
            dark_theme(b, "DarkMode_Explorer");
            controls.push((id, b));
        }
        let events = child("LISTBOX", (LBS_NOINTEGRALHEIGHT as u32) | (LBS_NOSEL as u32) | WS_VSCROLL, ID_EVENTS);
        dark_theme(events, "DarkMode_Explorer");

        let mut app = App {
            hwnd,
            dpi,
            tab: Tab::Dashboard,
            fonts: Fonts { big: 0, mid: 0, normal: 0, small: 0, bold: 0 },
            reader: None,
            values: None,
            service_running: false,
            model: String::new(),
            va: 0.0,
            cfg: Config::load(),
            log_stamp: None,
            controls,
            events,
            status_text: String::new(),
            problems_only: false,
            history: Vec::new(),
            history_stamp: None,
            range: 1440,
            control_text: String::new(),
            control_busy: false,
            tray: false,
            tray_icon: 0,
            tray_color: 0,
            tray_tip: String::new(),
            bg_brush: CreateSolidBrush(BG),
            card_brush: CreateSolidBrush(CARD),
        };
        BG_BRUSH.store(app.bg_brush, std::sync::atomic::Ordering::Relaxed);
        CARD_BRUSH.store(app.card_brush, std::sync::atomic::Ordering::Relaxed);
        app.make_fonts();
        app.refresh();
        app.settings_to_controls();
        let (width, height) = (app.s(1000), app.s(720));
        APP.with(|a| *a.borrow_mut() = Some(app));

        SetWindowPos(hwnd, 0, 0, 0, width, height, SWP_NOMOVE | SWP_NOZORDER);
        APP.with(|a| {
            if let Some(app) = a.try_borrow().ok().as_deref().and_then(|o| o.as_ref()) {
                app.layout();
            }
        });
        if tray_mode || tray_at_signin() {
            APP.with(|a| {
                if let Some(app) = a.try_borrow_mut().ok().as_deref_mut().and_then(|o| o.as_mut()) {
                    app.tray_add();
                }
            });
        }
        if !tray_mode {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetTimer(hwnd, TIMER, 1000, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
