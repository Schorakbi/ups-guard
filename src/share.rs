//! The latest reading, in shared memory, for other apps (AIO Screen boxes, `upsguard status`).
//! "Global\UpsGuard.Status" when running as a service (readable by every signed-in user),
//! "Local\UpsGuard.Status" when running in a console.
//!
//! Layout (little endian, 128 bytes):
//!   0 u32 magic "UPSG" | 4 u32 version 2 | 8 i64 updated (Unix ms, written last) | 16 u8 mode letter | 17 u8 flags
//!   24.. f64: input V, input Hz, output V, output Hz, load %, battery V, capacity %, runtime min, temperature °C,
//!             output A, seconds on battery (NaN = unknown)
//!   112 u64: UPS warning bits (QWS bit n = 1 << n, see ups::warning_text)
//! Flags: 1 connected, 2 on battery, 4 battery low, 8 warning, 16 fault, 32 action pending.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Memory::*;

pub const SIZE: usize = 128;
pub const MAGIC: u32 = 0x4753_5055;

pub const CONNECTED: u8 = 1;
pub const ON_BATTERY: u8 = 2;
pub const BATTERY_LOW: u8 = 4;
pub const WARNING: u8 = 8;
pub const FAULT: u8 = 16;
pub const ACTION_PENDING: u8 = 32;

pub struct Values {
    pub mode: u8,
    pub flags: u8,
    pub numbers: [f64; 11],
    pub warnings: u64,
}

pub struct Writer {
    mapping: HANDLE,
    view: *mut u8,
}

unsafe impl Send for Writer {}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn unix_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Writer {
    pub fn create(global: bool) -> Option<Writer> {
        unsafe {
            // SYSTEM and admins: full access; signed-in users: read only. Medium integrity may read it.
            let sddl = wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GR;;;AU)S:(ML;;NW;;;ME)");
            let mut sd: PSECURITY_DESCRIPTOR = null_mut();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut());
            let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
            let name = wide(if global { r"Global\UpsGuard.Status" } else { r"Local\UpsGuard.Status" });
            let mapping = CreateFileMappingW(INVALID_HANDLE_VALUE, if sd.is_null() { null() } else { &sa }, PAGE_READWRITE, 0, SIZE as u32, name.as_ptr());
            if !sd.is_null() {
                LocalFree(sd as HLOCAL);
            }
            if mapping == 0 {
                return None;
            }
            let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, SIZE).Value as *mut u8;
            if view.is_null() {
                CloseHandle(mapping);
                return None;
            }
            (view as *mut u32).write_unaligned(MAGIC);
            (view.add(4) as *mut u32).write_unaligned(2);
            Some(Writer { mapping, view })
        }
    }

    pub fn write(&self, v: &Values) {
        unsafe {
            *self.view.add(16) = v.mode;
            *self.view.add(17) = v.flags;
            for (i, n) in v.numbers.iter().enumerate() {
                (self.view.add(24 + i * 8) as *mut f64).write_unaligned(*n);
            }
            (self.view.add(112) as *mut u64).write_unaligned(v.warnings);
            std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
            (self.view.add(8) as *mut i64).write_unaligned(unix_ms());
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut c_void });
            CloseHandle(self.mapping);
        }
    }
}

/// Read side, for the app.
pub struct Reader {
    mapping: HANDLE,
    view: *const u8,
}

impl Reader {
    pub fn open() -> Option<Reader> {
        for name in [r"Global\UpsGuard.Status", r"Local\UpsGuard.Status"] {
            unsafe {
                let n = wide(name);
                let mapping = OpenFileMappingW(FILE_MAP_READ, 0, n.as_ptr());
                if mapping == 0 {
                    continue;
                }
                let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, SIZE).Value as *const u8;
                if view.is_null() {
                    CloseHandle(mapping);
                    continue;
                }
                return Some(Reader { mapping, view });
            }
        }
        None
    }

    /// The latest values and their age in milliseconds.
    pub fn read(&self) -> Option<(i64, Values)> {
        unsafe {
            if (self.view as *const u32).read_unaligned() != MAGIC {
                return None;
            }
            let updated = (self.view.add(8) as *const i64).read_unaligned();
            let mut numbers = [f64::NAN; 11];
            for (i, n) in numbers.iter_mut().enumerate() {
                *n = (self.view.add(24 + i * 8) as *const f64).read_unaligned();
            }
            let warnings = (self.view.add(112) as *const u64).read_unaligned();
            Some((unix_ms() - updated, Values { mode: *self.view.add(16), flags: *self.view.add(17), numbers, warnings }))
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut c_void });
            CloseHandle(self.mapping);
        }
    }
}
