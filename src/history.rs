//! One record per minute, for the graphs: %ProgramData%\UpsGuard\history.bin (and history.old.bin before it).
//! A file holds up to 7 days (10080 records of 40 bytes, about 400 KB); then it becomes history.old.bin.
//!
//! Record (little endian, 40 bytes): u32 Unix minute | u8 mode letter | u8 flags (1 on battery during the minute,
//! 2 warning) | u16 samples | f32 load avg, load max, capacity %, runtime min, input V min, input V max,
//! output V avg, temperature °C (NaN = unknown).

use std::io::Write;

use crate::config;
use crate::ups::Status;

pub const RECORD: usize = 40;
const PER_FILE: u64 = 7 * 24 * 60;

pub const ON_BATTERY: u8 = 1;
pub const WARNING: u8 = 2;

#[derive(Clone, Copy, Debug)]
pub struct Record {
    pub minute: u32,
    pub mode: u8,
    pub flags: u8,
    pub load_avg: f32,
    pub load_max: f32,
    pub capacity: f32,
    pub runtime: f32,
    pub input_min: f32,
    pub input_max: f32,
    pub output_avg: f32,
    pub temperature: f32,
}

impl Record {
    fn to_bytes(self) -> [u8; RECORD] {
        let mut b = [0u8; RECORD];
        b[0..4].copy_from_slice(&self.minute.to_le_bytes());
        b[4] = self.mode;
        b[5] = self.flags;
        let values = [
            self.load_avg,
            self.load_max,
            self.capacity,
            self.runtime,
            self.input_min,
            self.input_max,
            self.output_avg,
            self.temperature,
        ];
        for (i, v) in values.iter().enumerate() {
            b[8 + i * 4..12 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    fn from_bytes(b: &[u8]) -> Record {
        let f = |i: usize| f32::from_le_bytes([b[8 + i * 4], b[9 + i * 4], b[10 + i * 4], b[11 + i * 4]]);
        Record {
            minute: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            mode: b[4],
            flags: b[5],
            load_avg: f(0),
            load_max: f(1),
            capacity: f(2),
            runtime: f(3),
            input_min: f(4),
            input_max: f(5),
            output_avg: f(6),
            temperature: f(7),
        }
    }
}

fn unix_minute() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| (d.as_secs() / 60) as u32).unwrap_or(0)
}

#[derive(Default)]
struct Sum {
    total: f64,
    count: u32,
    min: f64,
    max: f64,
}

impl Sum {
    fn add(&mut self, v: Option<f64>) {
        let Some(v) = v.filter(|v| v.is_finite()) else { return };
        if self.count == 0 {
            self.min = v;
            self.max = v;
        }
        self.total += v;
        self.count += 1;
        self.min = self.min.min(v);
        self.max = self.max.max(v);
    }

    fn avg(&self) -> f32 {
        if self.count == 0 { f32::NAN } else { (self.total / self.count as f64) as f32 }
    }

    fn min(&self) -> f32 {
        if self.count == 0 { f32::NAN } else { self.min as f32 }
    }

    fn max(&self) -> f32 {
        if self.count == 0 { f32::NAN } else { self.max as f32 }
    }
}

/// Collects the readings of the current minute and appends one record when the minute changes.
#[derive(Default)]
pub struct Recorder {
    minute: u32,
    samples: u16,
    flags: u8,
    mode: u8,
    load: Sum,
    input: Sum,
    output: Sum,
    capacity: f32,
    runtime: f32,
    temperature: f32,
}

impl Recorder {
    pub fn add(&mut self, st: &Status) {
        let now = unix_minute();
        if now != self.minute {
            self.flush();
            self.minute = now;
            self.samples = 0;
            self.flags = 0;
            self.load = Sum::default();
            self.input = Sum::default();
            self.output = Sum::default();
            self.capacity = f32::NAN;
            self.runtime = f32::NAN;
            self.temperature = f32::NAN;
        }
        self.samples = self.samples.saturating_add(1);
        self.mode = st.mode.letter();
        if st.mode.on_battery() {
            self.flags |= ON_BATTERY;
        }
        if !st.warnings.is_empty() {
            self.flags |= WARNING;
        }
        self.load.add(st.load_pct);
        self.input.add(st.input_v);
        self.output.add(st.output_v);
        let last = |v: Option<f64>, old: f32| v.filter(|v| v.is_finite()).map(|v| v as f32).unwrap_or(old);
        self.capacity = last(st.capacity_pct, self.capacity);
        self.runtime = last(st.runtime_min, self.runtime);
        self.temperature = last(st.temperature_c, self.temperature);
    }

    fn flush(&self) {
        if self.samples == 0 || self.minute == 0 {
            return;
        }
        let r = Record {
            minute: self.minute,
            mode: self.mode,
            flags: self.flags,
            load_avg: self.load.avg(),
            load_max: self.load.max(),
            capacity: self.capacity,
            runtime: self.runtime,
            input_min: self.input.min(),
            input_max: self.input.max(),
            output_avg: self.output.avg(),
            temperature: self.temperature,
        };
        let path = config::dir().join("history.bin");
        if std::fs::metadata(&path).map(|m| m.len() >= PER_FILE * RECORD as u64).unwrap_or(false) {
            let _ = std::fs::rename(&path, config::dir().join("history.old.bin"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let mut b = r.to_bytes();
            b[6..8].copy_from_slice(&self.samples.to_le_bytes());
            let _ = f.write_all(&b);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Every stored record from `since` (Unix minute) on, oldest first.
pub fn read_since(since: u32) -> Vec<Record> {
    let mut out = Vec::new();
    for name in ["history.old.bin", "history.bin"] {
        if let Ok(bytes) = std::fs::read(config::dir().join(name)) {
            out.extend(bytes.chunks_exact(RECORD).map(Record::from_bytes).filter(|r| r.minute >= since));
        }
    }
    out
}

pub fn now_minute() -> u32 {
    unix_minute()
}

pub fn file_stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(config::dir().join("history.bin")).and_then(|m| m.modified()).ok()
}
