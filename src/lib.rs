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
pub mod connection_progress;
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

/// The TLS provider shared by RustTerm's clients without changing process defaults.
pub fn tls_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    use std::sync::{Arc, LazyLock};
    static PROVIDER: LazyLock<Arc<rustls::crypto::CryptoProvider>> = LazyLock::new(|| {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if graviola::util::is_cpu_supported() {
            return Arc::new(rustls_graviola::default_provider());
        }
        #[expect(
            deprecated,
            reason = "rustls 0.23 exposes only this ring constructor for CPUs unsupported by Graviola"
        )]
        Arc::new(rustls::crypto::ring::default_provider())
    });
    Arc::clone(&PROVIDER)
}

#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod x11_connection;
