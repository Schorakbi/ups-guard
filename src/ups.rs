//! Talking to the UPS: Voltronic "PI01" protocol over USB HID (the 0665:5161 Cypress bridge).
//! A command is sent as 8-byte output reports, the answer comes back as 8-byte input reports, ending with '\r'.
//! Questions (Q...) are sent freely. The only other commands that can be sent are the few in `Control`:
//! quick battery test, stop test, beeper on/off, and "turn the output off in n minutes, back on when mains returns".

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::core::GUID;

const DEVICE_MATCH: &str = "vid_0665&pid_5161";
const REPORT: usize = 9; // report ID 0 + 8 bytes

#[derive(Debug)]
pub enum Error {
    NotFound,
    Open(u32),
    Io(&'static str, u32),
    Timeout,
    Nak,
    Bad(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::NotFound => write!(f, "UPS not found (USB 0665:5161 unplugged?)"),
            Error::Open(e) => write!(f, "UPS could not be opened (error {e}; is ViewPower still running?)"),
            Error::Io(what, e) => write!(f, "USB {what} failed (error {e})"),
            Error::Timeout => write!(f, "UPS did not answer"),
            Error::Nak => write!(f, "the UPS refused it (NAK)"),
            Error::Bad(s) => write!(f, "unexpected answer: {s}"),
        }
    }
}

pub struct Device {
    handle: HANDLE,
    event: HANDLE,
}

unsafe impl Send for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
            CloseHandle(self.event);
        }
    }
}

fn find_path() -> Option<Vec<u16>> {
    unsafe {
        let mut guid: GUID = std::mem::zeroed();
        HidD_GetHidGuid(&mut guid);
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(&mut len, &guid, null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS || len < 2 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(&guid, null(), buf.as_mut_ptr(), len, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return None;
        }
        buf.split(|&c| c == 0)
            .filter(|p| !p.is_empty())
            .find(|p| String::from_utf16_lossy(p).to_lowercase().contains(DEVICE_MATCH))
            .map(|p| p.iter().copied().chain(std::iter::once(0)).collect())
    }
}

impl Device {
    pub fn open() -> Result<Device, Error> {
        let path = find_path().ok_or(Error::NotFound)?;
        unsafe {
            let handle = CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                0,
            );
            if handle == INVALID_HANDLE_VALUE {
                return Err(Error::Open(GetLastError()));
            }
            let event = CreateEventW(null(), 1, 0, null());
            Ok(Device { handle, event })
        }
    }

    fn read_report(&self, buf: &mut [u8; REPORT], timeout: Duration) -> Result<usize, Error> {
        unsafe {
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = self.event;
            ResetEvent(self.event);
            let mut n = 0u32;
            if ReadFile(self.handle, buf.as_mut_ptr(), REPORT as u32, null_mut(), &mut ov) == 0 {
                let e = GetLastError();
                if e != ERROR_IO_PENDING {
                    return Err(Error::Io("read", e));
                }
            }
            if WaitForSingleObject(self.event, timeout.as_millis() as u32) != WAIT_OBJECT_0 {
                CancelIoEx(self.handle, &ov);
                GetOverlappedResult(self.handle, &ov, &mut n, 1);
                return Err(Error::Timeout);
            }
            if GetOverlappedResult(self.handle, &ov, &mut n, 0) == 0 {
                return Err(Error::Io("read", GetLastError()));
            }
            Ok(n as usize)
        }
    }

    /// Sends one question ("QGS", "QMOD"...) and returns the answer without the leading '(' and the final '\r'.
    pub fn query(&self, cmd: &str) -> Result<String, Error> {
        assert!(cmd.starts_with('Q'), "only questions may be sent to the UPS this way");
        self.exchange(cmd)
    }

    /// Sends one of the allowed commands and checks that the UPS accepted it (ACK).
    pub fn command(&self, c: Control) -> Result<(), Error> {
        match self.exchange(&c.text())?.as_str() {
            "ACK" => Ok(()),
            other => Err(Error::Bad(other.to_string())),
        }
    }

    fn exchange(&self, cmd: &str) -> Result<String, Error> {
        unsafe {
            HidD_FlushQueue(self.handle);
        }
        let bytes: Vec<u8> = cmd.bytes().chain(std::iter::once(b'\r')).collect();
        for chunk in bytes.chunks(8) {
            let mut report = [0u8; REPORT];
            report[1..1 + chunk.len()].copy_from_slice(chunk);
            if unsafe { HidD_SetOutputReport(self.handle, report.as_ptr() as *const c_void, REPORT as u32) } == 0 {
                return Err(Error::Io("write", unsafe { GetLastError() }));
            }
        }

        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut answer = Vec::with_capacity(128);
        while !answer.contains(&b'\r') {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout);
            }
            let mut report = [0u8; REPORT];
            let n = self.read_report(&mut report, left)?;
            answer.extend(report[1..n.max(1)].iter().copied().filter(|&b| b != 0));
            if answer.len() > 512 {
                return Err(Error::Bad("answer too long".into()));
            }
        }
        let text = String::from_utf8_lossy(&answer);
        let text = text.split('\r').next().unwrap_or("").trim_start_matches('(').trim().to_string();
        if text == "NAK" {
            return Err(Error::Nak);
        }
        Ok(text)
    }
}

/// The only commands other than questions that UPS Guard can send (from the NUT voltronic driver's table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// "T": 10-second battery test.
    QuickTest,
    /// "CT": stop a battery test.
    StopTest,
    /// "PEA" / "PDA": the alarm setting ("a" in QFLAG). BZON/BZOFF is refused (NAK) by the WPHVT1K0.
    BeeperOn,
    BeeperOff,
    /// "S<nn>": turn the output off after n minutes (1 to 10), and back on when mains power returns.
    OffThenOnWhenMainsBack(u8),
    /// "CS": cancel that.
    CancelOff,
}

impl Control {
    fn text(self) -> String {
        match self {
            Control::QuickTest => "T".into(),
            Control::StopTest => "CT".into(),
            Control::BeeperOn => "PEA".into(),
            Control::BeeperOff => "PDA".into(),
            Control::OffThenOnWhenMainsBack(m) => format!("S{:02}", m.clamp(1, 10)),
            Control::CancelOff => "CS".into(),
        }
    }

    pub fn name(self) -> String {
        match self {
            Control::QuickTest => "quick battery test".into(),
            Control::StopTest => "stop battery test".into(),
            Control::BeeperOn => "beeper on".into(),
            Control::BeeperOff => "beeper off".into(),
            Control::OffThenOnWhenMainsBack(m) => format!("UPS output off in {} min, back on with mains", m.clamp(1, 10)),
            Control::CancelOff => "cancel UPS output off".into(),
        }
    }

    pub fn parse(s: &str) -> Option<Control> {
        match s.trim() {
            "quick_test" => Some(Control::QuickTest),
            "stop_test" => Some(Control::StopTest),
            "beeper_on" => Some(Control::BeeperOn),
            "beeper_off" => Some(Control::BeeperOff),
            _ => None,
        }
    }
}

/// UPS mode from QMOD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    PowerOn,
    Standby,
    Bypass,
    Line,
    Battery,
    BatteryTest,
    Fault,
    Eco,
    Converter,
    Shutdown,
    Unknown(u8),
}

impl Mode {
    pub fn parse(s: &str) -> Mode {
        match s.bytes().next().unwrap_or(b'?') {
            b'P' => Mode::PowerOn,
            b'S' => Mode::Standby,
            b'Y' => Mode::Bypass,
            b'L' => Mode::Line,
            b'B' => Mode::Battery,
            b'T' => Mode::BatteryTest,
            b'F' => Mode::Fault,
            b'E' => Mode::Eco,
            b'C' => Mode::Converter,
            b'D' => Mode::Shutdown,
            c => Mode::Unknown(c),
        }
    }

    pub fn letter(self) -> u8 {
        match self {
            Mode::PowerOn => b'P',
            Mode::Standby => b'S',
            Mode::Bypass => b'Y',
            Mode::Line => b'L',
            Mode::Battery => b'B',
            Mode::BatteryTest => b'T',
            Mode::Fault => b'F',
            Mode::Eco => b'E',
            Mode::Converter => b'C',
            Mode::Shutdown => b'D',
            Mode::Unknown(c) => c,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::PowerOn => "starting",
            Mode::Standby => "standby",
            Mode::Bypass => "bypass",
            Mode::Line => "on mains",
            Mode::Battery => "ON BATTERY",
            Mode::BatteryTest => "battery test",
            Mode::Fault => "FAULT",
            Mode::Eco => "eco mode",
            Mode::Converter => "converter mode",
            Mode::Shutdown => "shutting down",
            Mode::Unknown(_) => "unknown",
        }
    }

    pub fn on_battery(self) -> bool {
        matches!(self, Mode::Battery)
    }
}

/// One full reading of the UPS.
#[derive(Clone, Debug)]
pub struct Status {
    pub mode: Mode,
    pub input_v: Option<f64>,
    pub input_hz: Option<f64>,
    pub output_v: Option<f64>,
    pub output_hz: Option<f64>,
    pub output_a: Option<f64>,
    pub load_pct: Option<f64>,
    pub battery_v: Option<f64>,
    pub temperature_c: Option<f64>,
    pub battery_low: bool,
    pub ups_failed: bool,
    pub capacity_pct: Option<f64>,
    pub runtime_min: Option<f64>,
    /// Indexes of the QWS warning flags that are on (0 = none).
    pub warnings: Vec<usize>,
    pub warnings_read: bool,
}

fn num(s: Option<&&str>) -> Option<f64> {
    s.and_then(|v| v.parse::<f64>().ok())
}

/// QGS: input V, input Hz, output V, output Hz, output A, load %, +bus V, -bus V, +battery V, -battery V, temperature, flags.
/// Flags (12 bits): 2 bits UPS type, utility fail, battery low, bypass/boost, UPS failed, EPO, test, shutdown active,
/// beeper silenced, battery test failed, battery test OK (as read by the NUT voltronic driver).
pub fn parse_qgs(s: &str, st: &mut Status) -> Result<(), Error> {
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() < 12 {
        return Err(Error::Bad(format!("QGS {s}")));
    }
    st.input_v = num(f.first());
    st.input_hz = num(f.get(1));
    st.output_v = num(f.get(2));
    st.output_hz = num(f.get(3));
    st.output_a = num(f.get(4));
    st.load_pct = num(f.get(5));
    st.battery_v = num(f.get(8));
    st.temperature_c = num(f.get(10));
    let bits = f[11].as_bytes();
    let bit = |i: usize| bits.get(i) == Some(&b'1');
    st.battery_low = bit(3);
    st.ups_failed = bit(5);
    Ok(())
}

/// QBV: battery V, number of batteries, groups, capacity %, runtime left (minutes).
pub fn parse_qbv(s: &str, st: &mut Status) -> Result<(), Error> {
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() < 5 {
        return Err(Error::Bad(format!("QBV {s}")));
    }
    if st.battery_v.is_none() {
        st.battery_v = num(f.first());
    }
    st.capacity_pct = num(f.get(3));
    st.runtime_min = num(f.get(4));
    Ok(())
}

/// QWS: a string of 0/1 warning flags.
pub fn parse_qws(s: &str) -> Vec<usize> {
    s.bytes().enumerate().filter(|(_, b)| *b == b'1').map(|(i, _)| i).collect()
}

/// Meaning of each QWS bit, as decoded by the NUT voltronic driver (nutdrv_qx_voltronic.c, voltronic_warning).
const WARNINGS: [&str; 62] = [
    "Battery disconnected",
    "Neutral not connected",
    "Site fault (wiring)",
    "Phase sequence incorrect",
    "Phase sequence incorrect in bypass",
    "Input frequency unstable in bypass",
    "Battery overcharged",
    "Low battery",
    "Overload",
    "Fan alarm",
    "Emergency power off (EPO) enabled",
    "Unable to turn on the UPS",
    "Over temperature",
    "Charger alarm",
    "Remote auto shutdown",
    "L1 input fuse not working",
    "L2 input fuse not working",
    "L3 input fuse not working",
    "Positive PFC abnormal in L1",
    "Negative PFC abnormal in L1",
    "Positive PFC abnormal in L2",
    "Negative PFC abnormal in L2",
    "Positive PFC abnormal in L3",
    "Negative PFC abnormal in L3",
    "CAN-bus communication abnormal",
    "Synchronous signal circuit abnormal",
    "Synchronous pulse signal circuit abnormal",
    "Host signal circuit abnormal",
    "Parallel cable: male connector not connected well",
    "Parallel cable: female connector not connected well",
    "Parallel cable not connected well",
    "Parallel systems: battery connection not consistent",
    "Parallel systems: AC connection not consistent",
    "Parallel systems: bypass connection not consistent",
    "Parallel systems: UPS models not consistent",
    "Parallel systems: capacities not consistent",
    "Parallel systems: auto restart setting not consistent",
    "Battery cell overcharge",
    "Parallel systems: battery protection setting not consistent",
    "Parallel systems: battery detection setting not consistent",
    "Parallel systems: bypass-not-allowed setting not consistent",
    "Parallel systems: converter setting not consistent",
    "Parallel systems: bypass high frequency loss point not consistent",
    "Parallel systems: bypass low frequency loss point not consistent",
    "Parallel systems: bypass high voltage loss point not consistent",
    "Parallel systems: bypass low voltage loss point not consistent",
    "Parallel systems: AC high frequency loss point not consistent",
    "Parallel systems: AC low frequency loss point not consistent",
    "Parallel systems: AC high voltage loss point not consistent",
    "Parallel systems: AC low voltage loss point not consistent",
    "Locked in bypass after 3 overloads within 30 min",
    "Three-phase AC input current unbalance",
    "Three-phase input current unbalance in battery mode",
    "Inverter inter-current unbalance",
    "Programmable outlets cut off pre-alarm",
    "Battery needs replacing",
    "Input phase angle abnormal",
    "Cover of the maintenance switch is open",
    "",
    "",
    "",
    "EEPROM operation error",
];

/// Plain-words name of a QWS warning bit.
pub fn warning_text(bit: usize) -> String {
    match WARNINGS.get(bit) {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => format!("Unknown warning (bit {})", bit + 1),
    }
}

/// Warnings that mean the UPS or its battery needs attention now (shown in red).
pub fn warning_serious(bit: usize) -> bool {
    matches!(bit, 0 | 6 | 8 | 9 | 11 | 12 | 13 | 37 | 50 | 55 | 61)
}

/// The QWS bits as a mask (bits 0..63), for the shared memory.
pub fn warning_mask(bits: &[usize]) -> u64 {
    bits.iter().filter(|b| **b < 64).fold(0u64, |m, b| m | 1u64 << b)
}

impl Status {
    pub fn empty(mode: Mode) -> Status {
        Status {
            mode,
            input_v: None,
            input_hz: None,
            output_v: None,
            output_hz: None,
            output_a: None,
            load_pct: None,
            battery_v: None,
            temperature_c: None,
            battery_low: false,
            ups_failed: false,
            capacity_pct: None,
            runtime_min: None,
            warnings: Vec::new(),
            warnings_read: false,
        }
    }
}

/// Model information (QMD) and ratings (QRI), read once.
pub struct Info {
    pub model: String,
    pub va: String,
    pub batteries: String,
}

pub fn read_info(dev: &Device) -> Result<Info, Error> {
    let qmd = dev.query("QMD")?;
    let f: Vec<&str> = qmd.split_whitespace().collect();
    Ok(Info {
        model: f.first().map(|m| m.trim_matches('#').to_string()).unwrap_or_default(),
        va: f.get(1).map(|v| v.trim_matches('#').trim_start_matches('0').to_string()).unwrap_or_default(),
        batteries: match (f.get(6), f.get(7)) {
            (Some(n), Some(v)) => format!("{} x {} V", n.trim_start_matches('0'), v),
            _ => String::new(),
        },
    })
}

/// Reads mode, status, battery and warnings. A failed warnings read leaves `warnings_read` false.
pub fn read_status(dev: &Device) -> Result<Status, Error> {
    let mode = Mode::parse(&dev.query("QMOD")?);
    let mut st = Status::empty(mode);
    parse_qgs(&dev.query("QGS")?, &mut st)?;
    parse_qbv(&dev.query("QBV")?, &mut st)?;
    if let Ok(s) = dev.query("QWS") {
        if !s.is_empty() && s.bytes().all(|b| b == b'0' || b == b'1') {
            st.warnings = parse_qws(&s);
            st.warnings_read = true;
        }
    }
    Ok(st)
}
