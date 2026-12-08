//! UPS Guard: a tiny replacement for ViewPower (Voltronic / BlueWalker UPS on USB 0665:5161).

pub mod config;
pub mod history;
pub mod pipe;
pub mod log;
pub mod monitor;
pub mod notify;
pub mod power;
pub mod service;
pub mod share;
pub mod ups;