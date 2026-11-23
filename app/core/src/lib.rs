//! Agent Relay app core (v2, build plan M3): the library under the headless `relay` binary,
//! and later under the desktop app.
//!
//! - [`config`]: the app home, the device it joined as, its key (mode 600).
//! - [`join`]: `relay join <invite link>`.
//! - [`link`]: the one WebSocket to the gateway, with reconnect, status and flow control.
//! - [`donor`]: sharing this device's logins, as donor.py, over the socket.
//! - [`refresh`]: renewing a shared login near its expiry with the agent's own CLI, in place.
//! - [`proxy`]: the local proxy Codex and Claude Code talk to, as consumer.py's.
//! - [`launch`]: the relay profiles and starting an agent.
//! - [`panel`]: the owner's page on the device.
//! - [`usage`]: this device's own use of the pool.

pub mod config;
pub mod donor;
pub mod join;
pub mod launch;
pub mod link;
pub mod net;
pub mod panel;
pub mod proxy;
pub mod refresh;
pub mod usage;

/// A line on the terminal, with the time (UTC), as donor.py's `say`.
pub fn say(text: &str) {
    let t = config::now() as u64 % 86400;
    println!("{:02}:{:02}:{:02} {text}", t / 3600, (t / 60) % 60, t % 60);
}
