//! Thin facade for cross-PC session handoff, incremental git bundles, hydration, and peer transport.
//!
//! Splits handoff logic across handoff/{export,git_bundle,hydration,import,patch,reconcile,remap,transfer,tests}.rs
//! while preserving every existing pub and pub(crate) export path.

mod export;
mod git_bundle;
mod hydration;
mod import;
mod patch;
mod reconcile;
mod remap;
mod transfer;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use git_bundle::{
    RepoIdentity, compute_repo_identity, create_incremental_bundle, ensure_listed_repo,
    ensure_listed_repo_in_db, ensure_repo_identity, find_target_repo, list_local_tips,
    normalize_git_origin, refresh_repo_identity, repo_has_commit, unbundle_into_repo,
};
#[allow(unused_imports)]
pub(crate) use hydration::{coordinator_hydration_prompt_section, hydration_prompt_section};
#[allow(unused_imports)]
pub(crate) use import::{receive_bundle, receive_media, receive_session};
#[allow(unused_imports)]
pub(crate) use patch::{receive_patch, send_patch, send_patch_async};
#[allow(unused_imports)]
pub(crate) use reconcile::{
    handoff_status, reconcile_peer_transfers_async, reconcile_transfers_async,
    reconcile_transfers_sync,
};
#[allow(unused_imports)]
pub use transfer::{OfflinePeerTransport, PeerTransport};
#[allow(unused_imports)]
pub(crate) use transfer::{
    decode_payload_bytes, default_gateway_route, dispatch_handoff_async, handle_binary_upload,
    handle_route, is_async_handoff_route, negotiate_repo, reclaim_session_async,
    transfer_session_async,
};
