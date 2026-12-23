//! The local link server: shared state, HTTP router and WebSocket sessions.
//!
//! Layering, top to bottom:
//!
//! - [`server`] owns the HTTP router and the `/status` report.
//! - [`ws`] upgrades a WebSocket and drives a serial session.
//! - [`state`] is the data both of the above share. Neither depends on the
//!   other; both depend on `state`.

pub mod server;
pub mod state;
pub mod ws;

pub use state::AppState;
