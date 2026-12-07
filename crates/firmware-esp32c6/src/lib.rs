#![no_std]
//! LongFred firmware for ESP32-C6 boards: drivers and glue around `longfred-app`.
//! Entry point and HAL initialization are in `src/bin/main.rs`.
//!
//! Public item docs are filled incrementally; CI clippy allows `missing_docs` for the
//! same reason. Prefer documenting new public API when adding it.
#![allow(missing_docs)]

pub mod board;
pub mod config;
pub mod input;
pub mod net;
pub mod power;
pub mod storage;
pub mod ui;
pub mod usbcfg;

pub use longfred_app::{domain, spawn_or_reset, spawn_or_warn, system};
