//! Thin facade for cross-PC session handoff, incremental git bundles, hydration, and peer transport.
//!
//! Splits handoff logic across handoff/{hydration,remap,git_bundle,transfer,tests}.rs while
//! preserving every existing pub and pub(crate) export path.

mod git_bundle;
mod hydration;
mod remap;
mod transfer;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use git_bundle::{
    RepoIdentity, compute_repo_identity, create_incremental_bundle, ensure_repo_identity,
    find_target_repo, list_local_tips, normalize_git_origin, refresh_repo_identity,
    repo_has_commit, unbundle_into_repo,
};
#[allow(unused_imports)]
pub(crate) use hydration::{coordinator_hydration_prompt_section, hydration_prompt_section};
#[allow(unused_imports)]
pub use transfer::{OfflinePeerTransport, PeerTransport};
#[allow(unused_imports)]
pub(crate) use transfer::{
    decode_payload_bytes, default_gateway_route, handle_binary_upload, handle_route,
    negotiate_repo, receive_media, receive_patch, receive_session, transfer_session_async,
};
