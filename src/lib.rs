pub mod ai_usage;
pub mod app_state;
pub(crate) mod archive;
pub(crate) mod bilibili_accounts;
pub mod cluster;
pub mod config;
pub mod crop;
pub(crate) mod danmaku_bot;
pub mod deps;
pub mod events;
pub mod history;
pub(crate) mod logging;
pub mod notify;
pub mod plugins;
pub mod runtime;
pub mod storage;
pub mod tray;
pub mod updater;
pub(crate) mod uploads;
pub mod webui;

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tls_tests;

pub use app_state::AppState;
pub use webui::server::start_webui;

// Re-export for convenience
pub use webui::state::{
    add_log_line, update_status_cache, BiliStatus, NicoStatus, PriorityChannelStatus, StatusData,
    TwStatus, YtStatus,
};

// Re-export anything that needs to be public
pub use config::{load_config, Config};

/// Installs the process-wide rustls crypto backend.
///
/// AWS-LC's TLS 1.3 defaults prefer the hybrid X25519MLKEM768 key exchange and
/// retain classical groups for servers that do not support it. reqwest is
/// built without an implicit provider, so every process entry and client test
/// must install this provider before constructing a client.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
