//! Phone handoff: a phone records audio, sends it over iroh, this desktop
//! transcribes it with Server and streams the transcript back.
//!
//! The endpoint is *not* spawned at startup — the user opts in from the UI,
//! which calls the `handoff_start` command.

pub mod devices;
pub mod lan;
pub mod protocol;
#[allow(dead_code)]
mod transcribe;
#[allow(dead_code)]
mod transfer;

use std::path::PathBuf;

use eyre::{Context, Result};
use sha2::{Digest, Sha256};
use tauri::{Emitter, Manager};

use crate::error::LogError;
use protocol::HandoffActivity;

/// Whether the user turned handoff on. Namespaced like the other feature keys in
/// `lib/config-keys.ts` (`model.path`, `transcription.saveTranscripts`).
pub const CONFIG_KEY_HANDOFF_ENABLED: &str = "handoff.enabled";

/// Where the phone PWA is deployed: it ships inside the website's GitHub Pages
/// artifact. This is a public URL, not a secret, so it lives in committed source
/// rather than `.env` (which is gitignored and holds signing credentials).
///
/// Resolution order, widest to narrowest:
///   1. `VIBE_PWA_ORIGIN` in the environment at run time — for `just dev` and for
///      pointing a real phone at a tunnel.
///   2. `VIBE_PWA_ORIGIN` at compile time — lets a release build bake a different
///      origin, the same way `APTABASE_APP_KEY` is baked in `analytics.rs`.
///   3. This constant.
pub const DEFAULT_PWA_ORIGIN: &str = match option_env!("VIBE_PWA_ORIGIN") {
    Some(value) => value,
    None => "https://thewh1teagle.github.io/vibe/phone",
};

/// A running local LAN handoff server. Dropping this stops the listener; prefer
/// [`HandoffState::shutdown`] for an explicit close.
pub struct HandoffState {
    lan_server: lan::LanHandoffServer,
    endpoint_id: String,
    authorization_changes: tokio::sync::watch::Sender<()>,
}

impl HandoffState {
    /// Identifier embedded in the pairing URL (`"lan"` for local Wi-Fi direct mode).
    pub fn endpoint_id(&self) -> String {
        self.endpoint_id.clone()
    }

    /// Local HTTP origin (`http://<lan_ip>:<port>`) served directly by Vibe.
    pub fn lan_origin(&self) -> &str {
        &self.lan_server.origin
    }

    /// Wake active listeners when credentials change.
    pub fn authorization_changed(&self) {
        self.authorization_changes.send_replace(());
    }

    pub async fn shutdown(self) {
        self.lan_server.shutdown();
        tracing::debug!("local LAN handoff server shut down");
    }
}

/// Correlate successful authentication with the current QR without emitting its secret.
pub(crate) fn pairing_id(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// `<pwa_origin>/#<endpoint_id>:<token>` — the exact string the QR encodes.
pub(crate) fn format_pairing_url(pwa_origin: &str, endpoint_id: &str, token: &str) -> String {
    format!("{}/#{}:{}", pwa_origin.trim_end_matches('/'), endpoint_id, token)
}

/// Legacy origin helper retained for compatibility; LAN mode uses `HandoffState::lan_origin()`.
#[allow(dead_code)]
pub fn pwa_origin() -> String {
    std::env::var("VIBE_PWA_ORIGIN")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_PWA_ORIGIN.to_string())
}

fn handoff_dir(app_handle: &tauri::AppHandle) -> Result<PathBuf> {
    let dir = crate::portable::local_data_dir(app_handle)?.join("handoff");
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    Ok(dir)
}

#[cfg(unix)]
fn restrict_permissions(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to chmod {}", path.display()))
}

#[cfg(not(unix))]
#[allow(dead_code)]
fn restrict_permissions(_path: &std::path::Path) -> Result<()> {
    Ok(())
}

fn generate_token() -> String {
    let bytes: [u8; 16] = rand::random();
    hex::encode(bytes)
}

/// Remember whether the user wants handoff on, so enabling it survives a restart.
///
/// Enablement has to persist alongside the identity: the secret key and token are
/// already on disk, so the pairing QR stays valid across restarts. If the endpoint
/// did not come back with it, the phone would keep believing it is paired and dial
/// an endpoint that no longer exists.
pub fn set_enabled(app_handle: &tauri::AppHandle, enabled: bool) {
    match crate::cmd::config::get_store(app_handle) {
        Ok(store) => store.set(CONFIG_KEY_HANDOFF_ENABLED, serde_json::Value::Bool(enabled)),
        Err(error) => tracing::warn!("handoff could not persist the enabled flag: {:?}", error),
    }
}

/// Whether handoff was on when the app last closed. Defaults to off: this opens a
/// network listener, so only a user who explicitly turned it on gets it back.
pub fn is_enabled(app_handle: &tauri::AppHandle) -> bool {
    crate::cmd::config::get_store(app_handle)
        .ok()
        .and_then(|store| store.get(CONFIG_KEY_HANDOFF_ENABLED))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Start the local LAN HTTP server for phone handoff (no overseas relays or GitHub Pages needed).
pub async fn spawn(app_handle: tauri::AppHandle) -> Result<HandoffState> {
    devices::invitation(&app_handle)?;
    let lan_server = lan::LanHandoffServer::start(app_handle).await?;
    let endpoint_id = "lan".to_string();
    tracing::info!("local LAN handoff ready: {}", lan_server.origin);

    let (authorization_changes, _authorization_receiver) = tokio::sync::watch::channel(());
    Ok(HandoffState {
        lan_server,
        endpoint_id,
        authorization_changes,
    })
}

/// Bring handoff back if the user had it on, without making the app wait.
///
/// Binding an iroh endpoint reaches the network, so this returns immediately and
/// finishes in the background; `handoff_status` reports the real state once it
/// settles. A brand-new user gets nothing: the flag defaults to off, and silently
/// opening a network listener on upgrade would be wrong.
pub fn restore_on_startup(app_handle: &tauri::AppHandle) {
    if !is_enabled(app_handle) {
        tracing::debug!("handoff is disabled; not restoring");
        return;
    }

    let app_handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        tracing::info!("restoring handoff endpoint in the background");
        match spawn(app_handle.clone()).await {
            Ok(state) => {
                let runtime = app_handle.state::<tokio::sync::Mutex<Option<HandoffState>>>();
                let mut guard = runtime.lock().await;
                if guard.is_some() {
                    // The user toggled it on while we were still binding; keep
                    // theirs rather than leaking a second router.
                    tracing::debug!("handoff was started manually during restore; dropping the restored one");
                    drop(guard);
                    state.shutdown().await;
                } else {
                    tracing::info!("handoff restored: {}", state.endpoint_id());
                    *guard = Some(state);
                    drop(guard);
                    app_handle
                        .emit_to("main", "handoff_activity", HandoffActivity::new("ready", None))
                        .log_error();
                }
            }
            Err(error) => {
                // Never leave the UI claiming handoff is on when it is not. The
                // saved preference stays true so the next launch retries, but
                // `handoff_status` reports the truth: not running.
                let message = format!("{error:#}");
                tracing::error!("failed to restore handoff endpoint: {}", message);
                app_handle
                    .emit_to("main", "handoff_activity", HandoffActivity::new("error", Some(message)))
                    .log_error();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_url_matches_the_contract_shape() {
        let id = "a".repeat(64);
        let token = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            format_pairing_url("http://localhost:8088", &id, token),
            format!("http://localhost:8088/#{id}:{token}")
        );
        // A trailing slash on the origin must not produce a double slash.
        assert_eq!(
            format_pairing_url("https://vibe.example/", &id, token),
            format_pairing_url("https://vibe.example", &id, token)
        );
    }
}
