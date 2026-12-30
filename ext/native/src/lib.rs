//! Native services for Avaloon.
mod apk;
mod auth;
pub(crate) mod board_mcp;
mod bridge;
mod canvas_engine;
mod files;
mod gateway;
pub mod handoff;
mod pet_desktop_sensor;
mod pet_engine;
mod process;
mod project;
pub(crate) mod prompts;
mod quota;
pub mod remote_storage;
mod repo;
mod retro;
mod skills;
mod snapshot_engine;
mod state;
pub mod terminal;
mod terminal_engine;
mod text_engine;
mod uploads;
mod validation;
#[cfg(windows)]
mod windows_update;

pub use bridge::{GatewayPeerTransport, dispatch_binary};
pub use handoff::{OfflinePeerTransport, PeerTransport};
pub use process::codex as app_server;
pub use state::{AgentConfig, SessionAgents, SessionRef, State};

use nsh_core::prelude::*;

#[native_module("avaloon-native")]
fn native(registry: &mut Registry) {
    registry.module::<bridge::Workbench>();
    registry.module::<files::SourceFiles>();
    registry.module::<pet_desktop_sensor::PetDesktopSensor>();
    registry.module::<canvas_engine::CanvasEngine>();
    registry.module::<text_engine::TextEngine>();
    registry.module::<snapshot_engine::SnapshotEngine>();
    registry.module::<terminal_engine::TerminalKeyEncoder>();
    registry.class::<text_engine::DiffIndex>();
    registry.class::<text_engine::SkillCatalog>();
    registry.class::<snapshot_engine::FederationSnapshotStore>();
    registry.class::<terminal_engine::TerminalClientEngine>();
    registry.class::<pet_engine::PetSimulationEngine>();
    registry.class::<canvas_engine::CanvasStageEngine>();
}
#[cfg(test)]
mod tests;
