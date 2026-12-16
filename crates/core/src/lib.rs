//! Shared model + IPC for NemuriXR, used by both the overlay/core and the
//! desktop configuration app.
//!
//! - [`config`] — the persisted settings model (single source of truth).
//! - [`state`] — a live runtime snapshot the overlay publishes.
//! - [`ipc`] — Unix-socket protocol (server `serve` + `Client`).
//! - [`perf`] — planning the per-phase `vrctl` performance changes.
//! - [`scripting`] — settings for the sandboxed event scripts.
//! - [`color_temperature`] — Kelvin → RGB display gains (OyasumiVR's curve).
//! - [`device_power`] — when a low controller / tracker is turned off while asleep.
//! - [`tracking_guard`] — playing a recorded pose for a device that slipped while asleep.

pub mod color_temperature;
pub mod config;
pub mod device_power;
pub mod ipc;
pub mod perf;
pub mod scripting;
pub mod state;
pub mod tracking_guard;

pub use config::Config;
pub use state::{SleepPhase, SleepPosition, SleepTrigger, State};
