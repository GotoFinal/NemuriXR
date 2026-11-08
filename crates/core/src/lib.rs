//! Shared model + IPC for NemuriXR, used by both the overlay/core and the
//! desktop configuration app.
//!
//! - [`config`] — the persisted settings model (single source of truth).
//! - [`state`] — a live runtime snapshot the overlay publishes.
//! - [`ipc`] — Unix-socket protocol (server `serve` + `Client`).
//! - [`perf`] — planning the per-phase `vrctl` performance changes.
//! - [`color_temperature`] — Kelvin → RGB display gains (OyasumiVR's curve).

pub mod color_temperature;
pub mod config;
pub mod ipc;
pub mod perf;
pub mod state;

pub use config::Config;
pub use state::{SleepPhase, SleepPosition, SleepTrigger, State};
