//! RustTerm's configuration, terminal model and session services.
//!
//! The desktop application lives in the binary target. These shared modules
//! also provide the library target used by integration tests.

#![cfg_attr(
    not(test),
    deny(
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]

pub mod app_lock;
pub mod color;
pub mod config;
pub mod config_sync;
pub mod connection_probe;
mod connection_route;
pub mod database;
pub mod docker;
pub mod elasticsearch;
mod http_transport;
pub mod i18n;
pub mod pve;
pub mod rdp;
pub mod redis;
pub mod session;
pub mod terminal;
pub mod update;
#[cfg(windows)]
mod windows_directory;
mod windows_filename;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod x11_connection;
