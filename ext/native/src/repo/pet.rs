//! Thin facade for the Avaloon symbiotic companion pet backend (`/pet/*`).
//!
//! Splits responsibilities across `repo/pet/{types,store,forage,brain}.rs`
//! following the Rust 2024 thin-facade convention (no `mod.rs`).

mod brain;
mod forage;
mod store;
mod types;

use crate::{process, state::State};
use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::Value;
use std::sync::Arc;

pub(crate) use types::ExportedPetSnapshot;

/// Change broadcast topic emitted whenever pet state, profile, gifts, or diary update.
pub(crate) const TOPIC: &str = "pet";

/// Route reading current pet config, profile, repo impression, gifts, and diary.
pub(crate) const STATE_ROUTE: &str = "/pet/state";
/// Route updating pet settings and AI quota guardrails.
pub(crate) const CONFIGURE_ROUTE: &str = "/pet/configure";
/// Route recording zero-token local interactions (pet, poke, drag, focus mode, gift/diary management, rename, equip, diary milestone).
pub(crate) const INTERACT_ROUTE: &str = "/pet/interact";
/// Route requesting a lightweight structured AI behavior decision.
pub(crate) const THINK_ROUTE: &str = "/pet/think";
/// Route running strictly read-only repository foraging to bring back a gift note.
pub(crate) const FORAGE_ROUTE: &str = "/pet/forage";
/// Route handling a multi-turn whisper chat with read-only session pulse context.
pub(crate) const WHISPER_ROUTE: &str = "/pet/whisper";
/// Route handling dragged/submitted code, error, diff, file, or text feeding.
pub(crate) const FEED_ROUTE: &str = "/pet/feed";
/// Route cancelling any in-flight pet AI inference slot.
pub(crate) const CANCEL_ROUTE: &str = "/pet/cancel";

/// Returns `true` when `path` belongs to the `/pet/*` route family.
pub(crate) fn is_route(path: &str) -> bool {
    matches!(
        path,
        STATE_ROUTE
            | CONFIGURE_ROUTE
            | INTERACT_ROUTE
            | THINK_ROUTE
            | FORAGE_ROUTE
            | WHISPER_ROUTE
            | FEED_ROUTE
            | CANCEL_ROUTE
    )
}

/// Dispatches an async `/pet/*` RPC without blocking the host event loop.
pub(crate) async fn request_async(st: &Arc<State>, route: &str, body: &Value) -> Result<Value> {
    match route {
        STATE_ROUTE => {
            let st = Arc::clone(st);
            let body = body.clone();
            tokio::task::spawn_blocking(move || store::state_sync(&st, &body))
                .await
                .context("读取猫灵状态任务异常退出")?
        }
        CONFIGURE_ROUTE => {
            let st = Arc::clone(st);
            let body = body.clone();
            tokio::task::spawn_blocking(move || store::configure_sync(&st, &body))
                .await
                .context("保存猫灵配置任务异常退出")?
        }
        INTERACT_ROUTE => {
            let st = Arc::clone(st);
            let body = body.clone();
            tokio::task::spawn_blocking(move || store::interact_sync(&st, &body))
                .await
                .context("记录猫灵互动任务异常退出")?
        }
        THINK_ROUTE => brain::think_async(st, body).await,
        FORAGE_ROUTE => brain::forage_async(st, body).await,
        WHISPER_ROUTE => brain::whisper_async(st, body).await,
        FEED_ROUTE => brain::feed_async(st, body).await,
        CANCEL_ROUTE => brain::cancel_sync(st, body),
        _ => bail!("不支持的猫灵路由 {route}"),
    }
}

/// Synchronous entry point for `/pet/*` routes (used by remote RPC dispatch and tests).
pub(crate) fn request(st: &Arc<State>, route: &str, body: &Value) -> Result<Value> {
    match route {
        STATE_ROUTE => store::state_sync(st, body),
        CONFIGURE_ROUTE => store::configure_sync(st, body),
        INTERACT_ROUTE => store::interact_sync(st, body),
        CANCEL_ROUTE => brain::cancel_sync(st, body),
        THINK_ROUTE | FORAGE_ROUTE | WHISPER_ROUTE | FEED_ROUTE => {
            process::runtime()?.block_on(request_async(st, route, body))
        }
        _ => bail!("不支持的猫灵路由 {route}"),
    }
}

/// Exports companion pet profile, repo impression, gifts, and diary for cross-PC handoff.
pub(crate) fn export_pet_snapshot(db: &Connection, root: &str) -> Result<ExportedPetSnapshot> {
    store::export_pet_snapshot_in(db, root)
}

/// Losslessly and deterministically merges an inbound cross-PC `petSnapshot`.
pub(crate) fn merge_pet_snapshot(
    db: &Connection,
    target_root: &str,
    snapshot: &ExportedPetSnapshot,
) -> Result<()> {
    store::merge_pet_snapshot_in(db, target_root, snapshot)
}
