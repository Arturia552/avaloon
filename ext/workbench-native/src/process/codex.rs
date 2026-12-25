//! Thin facade for the Codex app-server client, process pool, and turn runner.
//!
//! Splits protocol/client types, partial-turn state and terminal checks, process-pool
//! lifecycle management, RPC/turn execution loops, and unit tests into `codex/*` while
//! preserving every existing `pub` / `pub(crate)` / `pub(super)` export path.

mod client;
mod manager;
mod partial;
mod types;

#[cfg(test)]
mod tests;

use std::time::Duration;

pub use super::{LifecyclePolicy, RpcError};
pub use client::Client;
pub use manager::Manager;
#[allow(unused_imports)]
pub(crate) use manager::SessionLease;
pub use types::{Config, Error, Event, Message, Route, Subscription};

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const STEER_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REVERSE_REQUESTS: usize = 128;
const EVENT_CAPACITY: usize = 512;
