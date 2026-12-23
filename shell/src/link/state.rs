//! Shared state of the local link server.
//!
//! `AppState` is the one object every HTTP handler, WebSocket handler and
//! serial session reads. It lives in its own module so the router
//! ([`crate::link::server`]) and the WebSocket layer ([`crate::link::ws`]) can
//! both depend on it without depending on each other.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::Mutex;

/// Port is hard-forced - any other listen argument is ignored.
pub const DEFAULT_PORT: u16 = 11337;

fn default_host() -> String {
    let from_env = std::env::var("WINDY_LINK_LISTEN_HOST")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if from_env.is_empty() || from_env == "localhost" || from_env == "0.0.0.0" {
        "127.0.0.1".to_string()
    } else {
        from_env
    }
}

/// Shared server state. `Arc<AppState>` is cloned into every handler + session.
pub struct AppState {
    pub host: String,
    pub port: u16,
    pub user_data_path: PathBuf,
    pub tools_path: PathBuf,
    setup_phase: Mutex<Option<String>>,
    setup_progress: AtomicU8,
    connections: AtomicI64,
}

impl AppState {
    pub fn new(user_data_path: PathBuf, tools_path: PathBuf) -> Self {
        // index.js appends 'link' to the user-data path for sessions.
        let session_user_data = user_data_path.join("link");
        Self {
            host: default_host(),
            port: DEFAULT_PORT,
            user_data_path: session_user_data,
            tools_path,
            setup_phase: Mutex::new(None),
            setup_progress: AtomicU8::new(0),
            connections: AtomicI64::new(0),
        }
    }

    pub fn set_setup_phase(&self, phase: Option<String>) {
        *self.setup_phase.lock().unwrap() = phase;
    }

    pub fn setup_phase(&self) -> Option<String> {
        self.setup_phase.lock().unwrap().clone()
    }

    pub fn set_setup_progress(&self, p: u8) {
        self.setup_progress.store(p, Ordering::Relaxed);
    }

    pub fn setup_progress(&self) -> u8 {
        self.setup_progress.load(Ordering::Relaxed)
    }

    pub fn inc_connection(&self) {
        self.connections.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dec_connection(&self) {
        // fetch_update is a single atomic CAS loop - no window for a concurrent
        // inc_connection to be silently wiped by a separate store(0).
        let _ = self.connections.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |v| Some(v.saturating_sub(1).max(0)),
        );
    }

    pub fn connections(&self) -> i64 {
        self.connections.load(Ordering::Relaxed).max(0)
    }

    pub fn ready(&self) -> bool {
        self.setup_phase().is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dec_connection_clamps_at_zero() {
        let state = AppState::new(PathBuf::from("."), PathBuf::from("."));
        assert_eq!(state.connections(), 0);

        state.dec_connection();
        assert_eq!(state.connections(), 0);

        state.inc_connection();
        state.inc_connection();
        assert_eq!(state.connections(), 2);

        state.dec_connection();
        assert_eq!(state.connections(), 1);

        state.dec_connection();
        assert_eq!(state.connections(), 0);

        state.dec_connection();
        assert_eq!(state.connections(), 0);
    }
}
