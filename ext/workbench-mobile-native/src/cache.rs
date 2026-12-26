//! Native per-key file-backed offline cache and Rust session search for mobile clients.

use crate::{
    CacheRoots, normalize_path, resolve_cache_roots, same_path_on_disk,
    session::{io_err_code, js_err, js_err_code},
};
use anyhow::{Context, Result, anyhow, ensure};
use nsh_core::element::{Instance, JsError, JsObject, System, class};
use nsh_core::prelude::blocking;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
use tokio::sync::Mutex as AsyncMutex;
use workbench_protocol::{
    record_digest,
    search::{SearchHit, SearchQuery, SearchRoot, SnapshotRepo, search_snapshot_lookup},
    snapshot::{SnapshotMergeKind, apply_repo_snapshot_response},
};

/// On-disk index schema version.
const INDEX_VERSION: u32 = 1;
/// Maximum combined cached payload bytes per paired PC (4 MiB).
pub(crate) const MAX_PC_CACHE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of recently accessed repositories kept per paired PC.
pub(crate) const MAX_RECENT_REPOS: usize = 10;
/// Default freshness window for cached `/agent-options` catalogs.
pub(crate) const AGENT_OPTIONS_TTL_MS: u64 = 60 * 60 * 1000;
const CODEX_AGENT_OPTIONS_TTL_MS: u64 = 5 * 60 * 1000;
/// Root subdirectory under the resolved cache root storing per-PC cache directories.
const CACHE_ROOT_DIR: &str = "offline-cache";
/// Index filename within each PC cache directory.
const INDEX_FILE: &str = "index.json";
/// Subdirectory names holding hashed entry files.
const ENTRY_SUBDIRS: [&str; 4] = ["repo", "diff", "agent-options", "pet"];
/// Global key storing the most recent `/pet/state` snapshot for fallback reads.
const PET_GLOBAL_KEY: &str = "pet";
/// Upper bound on directory nesting copied during cross-filesystem cache migration.
const MAX_MIGRATION_COPY_DEPTH: usize = 8;

/// Single cache write operation passed to [`NativeOfflineCache::remember_batch`].
#[derive(Debug, Clone, Default, JsObject)]
#[non_exhaustive]
pub struct CacheWriteOp {
    /// Logical RPC route (for example `"/projects"`, `"/open"`, `"/snapshot"`, `"/coordinator"`).
    pub route: String,
    /// Request parameter object for `route`.
    #[prop(default)]
    pub params: Value,
    /// Response payload to persist.
    #[prop(default)]
    pub value: Value,
}

/// Repository root and branch scope passed to [`NativeOfflineCache::search_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct CacheSearchRoot {
    /// Repository root path.
    pub root: String,
    /// Current branch name associated with `root`.
    #[prop(default)]
    pub branch: String,
}

/// Ranked session search hit returned across the JS boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct CacheSearchHit {
    /// Repository root containing the matched session.
    pub root: String,
    /// Session or requirement identifier.
    pub id: String,
    /// Raw session state string.
    pub state: String,
    /// Trimmed session title (or `"未命名会话"` when blank).
    pub title: String,
    /// Matched snippet, status label, or `"暂无消息记录"`.
    pub subtitle: String,
    /// `0` when metadata alone covers all tokens, `1` when message history is needed.
    pub score: u32,
    /// Status priority tier (`0..=3`).
    pub rank: u32,
    /// Monotonic traversal ordinal preserving deterministic tie-breaking.
    pub order: u32,
}

impl From<SearchHit> for CacheSearchHit {
    fn from(hit: SearchHit) -> Self {
        Self {
            root: hit.root,
            id: hit.id,
            state: hit.state,
            title: hit.title,
            subtitle: hit.subtitle,
            score: u32::from(hit.score),
            rank: u32::from(hit.rank),
            order: u32::try_from(hit.order).unwrap_or(u32::MAX),
        }
    }
}

/// Logical entry category controlling on-disk subdirectory placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum EntryKind {
    Projects,
    Quota,
    Pet,
    Repo,
    Diff,
    AgentOptions,
}

/// Lightweight metadata tracked in `index.json` without holding large entry payloads in memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexEntry {
    key: String,
    kind: EntryKind,
    file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<String>,
    at: u64,
    bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state_hash: Option<String>,
}

/// Persisted LRU index stored in `<pc_dir>/index.json` (oldest at index 0, MRU at end).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheIndex {
    version: u32,
    #[serde(default)]
    next_file_id: u64,
    entries: Vec<IndexEntry>,
}

impl Default for CacheIndex {
    fn default() -> Self {
        Self {
            version: INDEX_VERSION,
            next_file_id: 0,
            entries: Vec::new(),
        }
    }
}

struct DirState {
    generation: u64,
}

struct DirSync {
    lock: Mutex<DirState>,
}

fn normalize_dir_key(dir: &Path) -> PathBuf {
    normalize_path(dir)
}

fn dir_sync_for(dir: &Path) -> Arc<DirSync> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Weak<DirSync>>>> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let key = normalize_dir_key(dir);
    let mut map = registry
        .lock()
        .expect("offline cache dir registry poisoned");
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let sync = Arc::new(DirSync {
        lock: Mutex::new(DirState { generation: 0 }),
    });
    map.insert(key, Arc::downgrade(&sync));
    if map.len() > 64 {
        map.retain(|_, weak| weak.strong_count() > 0);
    }
    sync
}

fn lock_dir_pair<'a>(
    primary: &'a DirSync,
    primary_key: &Path,
    legacy: Option<(&'a DirSync, &Path)>,
) -> (MutexGuard<'a, DirState>, Option<MutexGuard<'a, DirState>>) {
    let Some((legacy_sync, legacy_key)) = legacy else {
        let primary_guard = primary
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        return (primary_guard, None);
    };
    if primary_key == legacy_key {
        let primary_guard = primary
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        return (primary_guard, None);
    }
    if primary_key < legacy_key {
        let primary_guard = primary
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        let legacy_guard = legacy_sync
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        (primary_guard, Some(legacy_guard))
    } else {
        let legacy_guard = legacy_sync
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        let primary_guard = primary
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        (primary_guard, Some(legacy_guard))
    }
}

/// Resolved logical entry address for a cacheable route.
struct RouteAddress {
    kind: EntryKind,
    key: String,
    root: Option<String>,
    owner: Option<String>,
}

/// Mutable transactional staging state for applying one or more cache writes atomically.
struct WriteBatch {
    index: CacheIndex,
    projects: Option<Vec<String>>,
    preserved_files: HashSet<String>,
    staged_bytes: HashMap<String, Vec<u8>>,
    staged_values: HashMap<String, Value>,
    dirty: bool,
}

impl WriteBatch {
    fn from_cache(cache: &CacheInner, preserve_files: bool) -> Self {
        let preserved_files = if preserve_files {
            cache
                .index
                .entries
                .iter()
                .map(|row| row.file.clone())
                .collect()
        } else {
            HashSet::new()
        };
        Self {
            index: cache.index.clone(),
            projects: cache.projects.clone(),
            preserved_files,
            staged_bytes: HashMap::new(),
            staged_values: HashMap::new(),
            dirty: false,
        }
    }

    fn alloc_relative_path(&mut self, kind: EntryKind, key: &str) -> String {
        loop {
            self.index.next_file_id = self.index.next_file_id.wrapping_add(1);
            if self.index.next_file_id == 0 {
                self.index.next_file_id = 1;
            }
            let candidate = relative_entry_path(kind, key, self.index.next_file_id);
            if !self.preserved_files.contains(&candidate)
                && !self.index.entries.iter().any(|row| row.file == candidate)
            {
                return candidate;
            }
        }
    }

    fn retain_staged_for_live_entries(&mut self) {
        let live_keys: HashSet<&str> = self
            .index
            .entries
            .iter()
            .map(|row| row.key.as_str())
            .collect();
        self.staged_bytes
            .retain(|key, _| live_keys.contains(key.as_str()));
        self.staged_values
            .retain(|key, _| live_keys.contains(key.as_str()));
        if !live_keys.contains("projects") {
            self.projects = None;
        }
    }

    fn entry_index(&self, key: &str) -> Option<usize> {
        self.index.entries.iter().position(|row| row.key == key)
    }

    fn listed(&self, root: &str) -> bool {
        self.projects
            .as_ref()
            .is_some_and(|roots| roots.iter().any(|item| item == root))
    }

    fn touch_key(&mut self, key: &str) {
        if let Some(pos) = self.entry_index(key)
            && pos + 1 < self.index.entries.len()
        {
            let row = self.index.entries.remove(pos);
            self.index.entries.push(row);
            self.dirty = true;
        }
    }

    fn take_value(&mut self, dir: &Path, key: &str) -> (Option<Value>, bool) {
        if let Some(val) = self.staged_values.remove(key) {
            return (Some(val), true);
        }
        let Some(row) = self.index.entries.iter().find(|row| row.key == key) else {
            return (None, false);
        };
        (read_json_file(&dir.join(&row.file)).ok(), false)
    }

    fn put_value(
        &mut self,
        kind: EntryKind,
        key: String,
        root: Option<String>,
        owner: Option<String>,
        value: Value,
        at: u64,
        stage_value: bool,
    ) -> Result<()> {
        let had_prev = self.remove_key(&key);
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() > MAX_PC_CACHE_BYTES {
            if had_prev {
                self.dirty = true;
            }
            return Ok(());
        }
        let is_projects = kind == EntryKind::Projects || key == "projects";
        let next_projects = if is_projects {
            extract_string_list(&value)
        } else {
            None
        };
        let seq = if kind == EntryKind::Repo {
            value.get("seq").and_then(Value::as_f64)
        } else {
            None
        };
        let state_hash = if kind == EntryKind::Repo {
            value
                .get("stateHash")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            None
        };
        let file = self.alloc_relative_path(kind, &key);
        let entry = IndexEntry {
            key: key.clone(),
            kind,
            file,
            owner,
            root,
            at,
            bytes: bytes.len(),
            seq,
            state_hash,
        };
        if is_projects {
            self.projects = next_projects;
        }
        self.staged_bytes.insert(key.clone(), bytes);
        if stage_value && kind == EntryKind::Repo {
            self.staged_values.insert(key, value);
        }
        self.index.entries.push(entry);
        self.dirty = true;
        Ok(())
    }

    fn prune_unlisted_roots(&mut self, root_set: &HashSet<&str>) -> bool {
        let before = self.index.entries.len();
        self.index
            .entries
            .retain(|row| row.root.as_deref().is_none_or(|r| root_set.contains(r)));
        if self.index.entries.len() != before {
            self.retain_staged_for_live_entries();
            self.dirty = true;
            return true;
        }
        false
    }

    fn remove_key(&mut self, key: &str) -> bool {
        let Some(pos) = self.entry_index(key) else {
            return false;
        };
        self.index.entries.remove(pos);
        self.staged_bytes.remove(key);
        self.staged_values.remove(key);
        if key == "projects" {
            self.projects = None;
        }
        true
    }

    fn trim(&mut self) {
        let before_len = self.index.entries.len();
        self.index
            .entries
            .retain(|row| row.bytes <= MAX_PC_CACHE_BYTES);

        let mut owners = HashSet::new();
        for row in self.index.entries.iter().rev() {
            if owners.len() >= MAX_RECENT_REPOS {
                break;
            }
            if let Some(owner) = &row.owner {
                owners.insert(owner.clone());
            }
        }
        if owners.len() == MAX_RECENT_REPOS {
            self.index.entries.retain(|row| {
                row.owner
                    .as_ref()
                    .is_none_or(|owner| owners.contains(owner))
            });
        }

        evict_over_quota(&mut self.index.entries);

        if self.index.entries.len() != before_len {
            self.dirty = true;
            self.retain_staged_for_live_entries();
        }
    }
}

/// Synchronous inner state guarded by a mutex and accessed only on the blocking pool.
pub(crate) struct CacheInner {
    dir: PathBuf,
    dir_sync: Arc<DirSync>,
    generation: u64,
    index: CacheIndex,
    projects: Option<Vec<String>>,
}

impl CacheInner {
    #[cfg(test)]
    fn open(dir: PathBuf) -> Result<Self> {
        Self::open_with_legacy(dir, None)
    }

    fn open_with_legacy(dir: PathBuf, legacy_dir: Option<PathBuf>) -> Result<Self> {
        let legacy_dir = legacy_dir.filter(|legacy| !same_path_on_disk(&dir, legacy));
        let dir_sync = dir_sync_for(&dir);
        let primary_key = normalize_dir_key(&dir);
        let legacy_sync = legacy_dir
            .as_deref()
            .map(|legacy| (dir_sync_for(legacy), normalize_dir_key(legacy)));
        let (state, mut legacy_state) = lock_dir_pair(
            &dir_sync,
            &primary_key,
            legacy_sync
                .as_ref()
                .map(|(sync, key)| (sync.as_ref(), key.as_path())),
        );
        if let Some(legacy) = legacy_dir.as_deref() {
            migrate_or_clean_legacy_dir(&dir, legacy, legacy_state.as_deref_mut());
        }
        drop(legacy_state);
        let generation = state.generation;
        fs::create_dir_all(&dir)?;
        let index_path = dir.join(INDEX_FILE);
        let mut rewrite_index = false;
        let mut index = match fs::read(&index_path) {
            Ok(bytes) => match serde_json::from_slice::<CacheIndex>(&bytes) {
                Ok(parsed) if parsed.version == INDEX_VERSION => parsed,
                _ => {
                    rewrite_index = true;
                    CacheIndex::default()
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => CacheIndex::default(),
            Err(err) => return Err(err.into()),
        };

        let original_len = index.entries.len();
        let mut metadata_changed = reconcile_index_entries(&dir, &mut index);

        let mut projects = None;
        if let Some(pos) = index.entries.iter().position(|row| row.key == "projects") {
            let file = dir.join(&index.entries[pos].file);
            match read_json_file(&file)
                .ok()
                .as_ref()
                .and_then(extract_string_list)
            {
                Some(list) => projects = Some(list),
                None => {
                    index.entries.remove(pos);
                    metadata_changed = true;
                }
            }
        }

        if rewrite_index || metadata_changed || index.entries.len() != original_len {
            let bytes = serde_json::to_vec(&index)?;
            atomic_write_in_existing_dir(&index_path, &bytes)?;
        }

        sweep_orphan_files(&dir, &index);
        drop(state);
        Ok(Self {
            dir,
            dir_sync,
            generation,
            index,
            projects,
        })
    }

    fn is_active(&self, state: &DirState) -> bool {
        state.generation == self.generation && self.dir.is_dir()
    }

    fn ensure_active(&self, state: &DirState) -> Result<()> {
        ensure!(self.is_active(state), "离线缓存已清理");
        Ok(())
    }

    fn listed(&self, root: &str) -> bool {
        self.projects
            .as_ref()
            .is_some_and(|roots| roots.iter().any(|item| item == root))
    }

    fn listed_for_search(&self, root: &str) -> bool {
        self.projects
            .as_ref()
            .is_none_or(|roots| roots.iter().any(|item| item == root))
    }

    fn commit_locked(&mut self, state: &DirState, mut batch: WriteBatch) -> Result<()> {
        self.ensure_active(state)?;
        batch.trim();
        if !batch.dirty {
            return Ok(());
        }

        let live_files: HashSet<String> = batch
            .index
            .entries
            .iter()
            .map(|row| row.file.clone())
            .collect();
        let obsolete_files: Vec<String> = self
            .index
            .entries
            .iter()
            .filter(|row| !live_files.contains(&row.file))
            .map(|row| row.file.clone())
            .collect();

        let index_bytes = serde_json::to_vec(&batch.index)?;
        let mut written_files: Vec<PathBuf> = Vec::new();
        let write_result: Result<()> = (|| {
            for row in &batch.index.entries {
                if let Some(bytes) = batch.staged_bytes.get(&row.key) {
                    let path = self.dir.join(&row.file);
                    atomic_write_under_cache_dir(&self.dir, &path, bytes)?;
                    written_files.push(path);
                }
            }
            atomic_write_in_existing_dir(&self.dir.join(INDEX_FILE), &index_bytes)?;
            Ok(())
        })();

        if let Err(err) = write_result {
            for path in written_files {
                let _ = fs::remove_file(path);
            }
            return Err(err);
        }

        self.index = batch.index;
        self.projects = batch.projects;

        for rel in obsolete_files {
            let _ = fs::remove_file(self.dir.join(rel));
        }
        Ok(())
    }

    fn remember_batch_at(&mut self, ops: Vec<CacheWriteOp>, at: u64) -> Result<()> {
        let dir_sync = Arc::clone(&self.dir_sync);
        let state = dir_sync
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        self.ensure_active(&state)?;
        let last_repo_idx = ops
            .iter()
            .rposition(|op| is_repo_snapshot_route(&op.route, &op.params));
        let mut batch = WriteBatch::from_cache(self, true);
        for (idx, op) in ops.into_iter().enumerate() {
            let stage_repo_value = last_repo_idx.is_some_and(|last| idx < last);
            apply_remember_op(
                &self.dir,
                &mut batch,
                &op.route,
                &op.params,
                op.value,
                at,
                stage_repo_value,
            )?;
        }
        self.commit_locked(&state, batch)
    }

    fn forget_diff(&mut self, params: &Value) -> Result<()> {
        let dir_sync = Arc::clone(&self.dir_sync);
        let state = dir_sync
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        self.ensure_active(&state)?;
        let Some(root) = str_field(params, "root") else {
            return Ok(());
        };
        if str_field(params, "action") != Some("diff") {
            return Ok(());
        }
        let base = diff_base_key(
            root,
            str_field(params, "requirement"),
            str_field(params, "task"),
        );
        let prefix = format!("{},", &base[..base.len() - 1]);
        if !self
            .index
            .entries
            .iter()
            .any(|row| row.key == base || row.key.starts_with(&prefix))
        {
            return Ok(());
        }
        let mut batch = WriteBatch::from_cache(self, false);
        batch
            .index
            .entries
            .retain(|row| row.key != base && !row.key.starts_with(&prefix));
        batch.dirty = true;
        self.commit_locked(&state, batch)
    }

    fn fresh_agent_options_at(&mut self, params: &Value, now: u64) -> Result<Option<Value>> {
        let dir_sync = Arc::clone(&self.dir_sync);
        let state = dir_sync
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        self.fresh_agent_options_locked(&state, params, now)
    }

    fn fresh_agent_options_locked(
        &mut self,
        state: &DirState,
        params: &Value,
        now: u64,
    ) -> Result<Option<Value>> {
        if !self.is_active(state) {
            return Ok(None);
        }
        let Some(root) = str_field(params, "root") else {
            return Ok(None);
        };
        let key = agent_options_key(root, params);
        let Some(pos) = self.index.entries.iter().position(|row| row.key == key) else {
            return Ok(None);
        };
        let row = &self.index.entries[pos];
        let ttl_ms = if params["provider"] == "codex" {
            CODEX_AGENT_OPTIONS_TTL_MS
        } else {
            AGENT_OPTIONS_TTL_MS
        };
        if now >= row.at.saturating_add(ttl_ms) {
            return Ok(None);
        }
        let file = self.dir.join(&row.file);
        let Ok(value) = read_json_file(&file) else {
            self.drop_corrupt_entry_locked(state, &key);
            return Ok(None);
        };
        if !is_agent_options(&value) {
            return Ok(None);
        }
        self.touch_entry(pos);
        Ok(Some(value))
    }

    fn read_at(&mut self, route: &str, params: &Value, now: u64) -> Result<Value> {
        let dir_sync = Arc::clone(&self.dir_sync);
        let state = dir_sync
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        self.ensure_active(&state)?;
        if route == "/agent-options" {
            return self
                .fresh_agent_options_locked(&state, params, now)?
                .ok_or_else(|| anyhow!("会话选项未缓存或已过期，联网后可查看"));
        }
        if route == "/projects" {
            return Ok(Value::Array(
                self.projects
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ));
        }
        if route == "/quota" {
            return self
                .read_indexed_value_locked(&state, "quota")?
                .map(|(val, _)| val)
                .ok_or_else(|| anyhow!("离线只读"));
        }
        if route == "/pet/state" {
            return self.read_pet_state_locked(&state, params);
        }
        let Some(addr) = route_address(route, params) else {
            return Err(anyhow!("离线只读"));
        };
        if let Some(root) = addr.root.as_deref()
            && !self.listed(root)
        {
            return Err(anyhow!("仓库不在此 PC 的列表中"));
        }
        if let Some((mut value, at)) = self.read_indexed_value_locked(&state, &addr.key)? {
            if route == "/coordinator"
                && let Some(obj) = value.as_object_mut()
            {
                obj.insert("cachedAt".to_owned(), json!(at));
            }
            return Ok(value);
        }
        if route == "/coordinator" && str_field(params, "action") == Some("diff") {
            return Err(anyhow!("此改动未缓存，联网后可查看"));
        }
        Err(anyhow!("此内容未缓存，联网后可查看"))
    }

    fn read_pet_state_locked(&mut self, state: &DirState, params: &Value) -> Result<Value> {
        let root = str_field(params, "root")
            .map(str::trim)
            .filter(|r| !r.is_empty());
        if let Some(root) = root {
            let allowed = self.projects.is_none() || self.listed(root);
            if allowed
                && let Some((val, _)) = self.read_indexed_value_locked(state, &pet_root_key(root))?
            {
                return Ok(val);
            }
            if let Some(fallback) = self.read_latest_pet_fallback_locked(state)? {
                return Ok(sanitize_pet_fallback_for_root(fallback, root));
            }
            return Err(anyhow!("此内容未缓存，联网后可查看"));
        }
        if let Some((val, _)) = self.read_indexed_value_locked(state, PET_GLOBAL_KEY)? {
            return Ok(val);
        }
        if let Some(fallback) = self.read_latest_pet_fallback_locked(state)? {
            return Ok(fallback);
        }
        Err(anyhow!("此内容未缓存，联网后可查看"))
    }

    fn read_latest_pet_fallback_locked(&mut self, state: &DirState) -> Result<Option<Value>> {
        if let Some((val, _)) = self.read_indexed_value_locked(state, PET_GLOBAL_KEY)? {
            return Ok(Some(val));
        }
        let latest_key = self
            .index
            .entries
            .iter()
            .rev()
            .find(|row| row.kind == EntryKind::Pet)
            .map(|row| row.key.clone());
        let Some(key) = latest_key else {
            return Ok(None);
        };
        Ok(self
            .read_indexed_value_locked(state, &key)?
            .map(|(val, _)| val))
    }

    fn read_indexed_value_locked(
        &mut self,
        state: &DirState,
        key: &str,
    ) -> Result<Option<(Value, u64)>> {
        if !self.is_active(state) {
            return Ok(None);
        }
        let Some(pos) = self.index.entries.iter().position(|row| row.key == key) else {
            return Ok(None);
        };
        let at = self.index.entries[pos].at;
        let file = self.dir.join(&self.index.entries[pos].file);
        let Ok(value) = read_json_file(&file) else {
            self.drop_corrupt_entry_locked(state, key);
            return Ok(None);
        };
        self.touch_entry(pos);
        Ok(Some((value, at)))
    }

    fn touch_entry(&mut self, pos: usize) {
        if pos + 1 < self.index.entries.len() {
            self.index.entries[pos..].rotate_left(1);
        }
    }

    fn drop_corrupt_entry_locked(&mut self, state: &DirState, key: &str) {
        if !self.is_active(state) {
            return;
        }
        let Some(pos) = self.index.entries.iter().position(|row| row.key == key) else {
            return;
        };
        let removed = self.index.entries.remove(pos);
        if key == "projects" {
            self.projects = None;
        }
        if let Ok(bytes) = serde_json::to_vec(&self.index) {
            let _ = atomic_write_in_existing_dir(&self.dir.join(INDEX_FILE), &bytes);
        }
        let _ = fs::remove_file(self.dir.join(removed.file));
    }

    fn search_sessions(&self, query: &SearchQuery) -> Vec<SearchHit> {
        let dir_sync = Arc::clone(&self.dir_sync);
        let state = dir_sync
            .lock
            .lock()
            .expect("offline cache dir lock poisoned");
        if !self.is_active(&state) {
            return Vec::new();
        }
        search_snapshot_lookup(query, |root| {
            if !self.listed_for_search(root) {
                return None;
            }
            let key = repo_key(root);
            let row = self.index.entries.iter().find(|row| row.key == key)?;
            let bytes = fs::read(self.dir.join(&row.file)).ok()?;
            serde_json::from_slice::<SnapshotRepo>(&bytes).ok()
        })
    }
}

pub(crate) fn cache_js_err(err: anyhow::Error) -> JsError {
    let msg = err.to_string();
    let code = if msg.contains("离线缓存已清理") || msg.contains("离线缓存已释放") {
        Some("ERR_SESSION_CLOSED")
    } else if msg.contains("未缓存") || msg == "离线只读" {
        Some("ERR_OFFLINE_UNCACHED")
    } else if msg.contains("仓库不在此 PC 的列表中") {
        Some("ERR_NOT_AUTHORIZED")
    } else if msg.contains("无效") || msg.contains("缺少") {
        Some("ERR_INVALID_ARGUMENT")
    } else {
        err.downcast_ref::<io::Error>().and_then(io_err_code)
    };
    match code {
        Some(code) => js_err_code(code, msg),
        None => js_err(msg),
    }
}

/// Native per-key file-backed offline cache bound to one paired PC directory.
#[class]
pub struct NativeOfflineCache {
    inner: Arc<AsyncMutex<CacheInner>>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<NativeOfflineCache>();
};

impl NativeOfflineCache {
    pub(crate) fn open_with_legacy(dir: PathBuf, legacy_dir: Option<PathBuf>) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(AsyncMutex::new(CacheInner::open_with_legacy(
                dir, legacy_dir,
            )?)),
        })
    }

    /// Clones the shared inner cache handle for crate-internal direct access.
    pub(crate) fn clone_inner(this: &Instance<Self>) -> Result<Arc<AsyncMutex<CacheInner>>, JsError> {
        if this.is_disposed() {
            return Err(js_err_code("ERR_SESSION_CLOSED", "离线缓存已释放"));
        }
        Ok(this.with(|cache| Arc::clone(&cache.inner)))
    }

    async fn run_blocking_inner<T, F>(inner: &Arc<AsyncMutex<CacheInner>>, op: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut CacheInner) -> Result<T> + Send + 'static,
    {
        // Acquire FIFO permit before entering blocking pool so concurrent cache operations
        // stay ordered without pinning blocking threads on a synchronous mutex.
        let mut guard = Arc::clone(inner).lock_owned().await;
        blocking(move || op(&mut guard))
            .await
            .map_err(|err| anyhow!("{err}"))?
    }

    async fn run_blocking<T, F>(this: &Instance<Self>, op: F) -> Result<T, JsError>
    where
        T: Send + 'static,
        F: FnOnce(&mut CacheInner) -> Result<T> + Send + 'static,
    {
        let inner = Self::clone_inner(this)?;
        Self::run_blocking_inner(&inner, op)
            .await
            .map_err(cache_js_err)
    }

    /// Directly persists one cacheable route response on the blocking pool without crossing JS FFI.
    pub(crate) async fn remember_direct(
        inner: &Arc<AsyncMutex<CacheInner>>,
        route: String,
        params: Value,
        value: Value,
    ) -> Result<()> {
        Self::remember_batch_direct(
            inner,
            vec![CacheWriteOp {
                route,
                params,
                value,
            }],
        )
        .await
    }

    /// Directly persists a batch of route responses in one atomic transaction on the blocking pool.
    pub(crate) async fn remember_batch_direct(
        inner: &Arc<AsyncMutex<CacheInner>>,
        ops: Vec<CacheWriteOp>,
    ) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        Self::run_blocking_inner(inner, move |guard| guard.remember_batch_at(ops, now_ms())).await
    }

    /// Directly reads one cached route response from disk on the blocking pool.
    pub(crate) async fn read_direct(
        inner: &Arc<AsyncMutex<CacheInner>>,
        route: String,
        params: Value,
    ) -> Result<Value> {
        Self::run_blocking_inner(inner, move |guard| guard.read_at(&route, &params, now_ms())).await
    }

    /// Directly reads a cached `/agent-options` catalog within the provider's TTL.
    pub(crate) async fn fresh_agent_options_direct(
        inner: &Arc<AsyncMutex<CacheInner>>,
        params: Value,
    ) -> Result<Option<Value>> {
        Self::run_blocking_inner(inner, move |guard| {
            guard.fresh_agent_options_at(&params, now_ms())
        })
        .await
    }

    /// Directly removes cached diff entries matching `(root, requirement, task)` and variants.
    pub(crate) async fn forget_diff_direct(
        inner: &Arc<AsyncMutex<CacheInner>>,
        params: Value,
    ) -> Result<()> {
        Self::run_blocking_inner(inner, move |guard| guard.forget_diff(&params)).await
    }
}

#[class]
impl NativeOfflineCache {
    /// Opens the per-PC offline cache directory under `System.paths.cache_dir` (falling back
    /// to `System.data_dir` or a process-scoped headless tempdir) on the blocking pool.
    pub async fn open(sys: System, pc: String) -> Result<Self, JsError> {
        let roots = resolve_cache_roots(&sys)?;
        let dir = pc_cache_dir(&roots.primary, &pc).map_err(cache_js_err)?;
        let legacy_dir = roots
            .legacy_data_dir
            .as_deref()
            .map(|root| pc_cache_dir(root, &pc))
            .transpose()
            .map_err(cache_js_err)?;
        blocking(move || Self::open_with_legacy(dir, legacy_dir))
            .await
            .map_err(js_err)?
            .map_err(cache_js_err)
    }

    /// Persists one cacheable route response on the blocking pool, merging snapshot deltas in Rust.
    pub async fn remember(
        this: Instance<Self>,
        route: String,
        params: Value,
        value: Value,
    ) -> Result<(), JsError> {
        let inner = Self::clone_inner(&this)?;
        Self::remember_direct(&inner, route, params, value)
            .await
            .map_err(cache_js_err)
    }

    /// Coalesces and persists a batch of route responses in one atomic transaction on the blocking pool.
    pub async fn remember_batch(
        this: Instance<Self>,
        ops: Vec<CacheWriteOp>,
    ) -> Result<(), JsError> {
        let inner = Self::clone_inner(&this)?;
        Self::remember_batch_direct(&inner, ops)
            .await
            .map_err(cache_js_err)
    }

    /// Reads one logical entry on demand from disk on the blocking pool.
    pub async fn read(
        this: Instance<Self>,
        route: String,
        params: Value,
    ) -> Result<Value, JsError> {
        let inner = Self::clone_inner(&this)?;
        Self::read_direct(&inner, route, params)
            .await
            .map_err(cache_js_err)
    }

    /// Returns a cached `/agent-options` catalog within the provider's TTL.
    pub async fn fresh_agent_options(
        this: Instance<Self>,
        params: Value,
    ) -> Result<Option<Value>, JsError> {
        let inner = Self::clone_inner(&this)?;
        Self::fresh_agent_options_direct(&inner, params)
            .await
            .map_err(cache_js_err)
    }

    /// Removes cached diff entries matching `(root, requirement, task)` and all file/indexOnly variants.
    pub async fn forget_diff(this: Instance<Self>, params: Value) -> Result<(), JsError> {
        let inner = Self::clone_inner(&this)?;
        Self::forget_diff_direct(&inner, params)
            .await
            .map_err(cache_js_err)
    }

    /// Scans cached repository snapshots on disk using `workbench_protocol::search` on the blocking pool.
    pub async fn search_sessions(
        this: Instance<Self>,
        roots: Vec<CacheSearchRoot>,
        pc_name: String,
        tokens: Vec<String>,
        limit: u32,
    ) -> Result<Vec<CacheSearchHit>, JsError> {
        Self::run_blocking(&this, move |guard| {
            let mut query = SearchQuery::default();
            query.roots = roots
                .into_iter()
                .map(|item| {
                    let mut root = SearchRoot::default();
                    root.root = item.root;
                    root.branch = item.branch;
                    root
                })
                .collect();
            query.pc_name = pc_name;
            query.tokens = tokens;
            query.limit = limit as usize;
            Ok(guard
                .search_sessions(&query)
                .into_iter()
                .map(CacheSearchHit::from)
                .collect())
        })
        .await
    }
}

/// Removes the native offline cache directory for `pc` under `root`.
///
/// # Errors
/// Returns an error if `pc` is empty or removing the directory fails for a reason other than not found.
#[cfg(test)]
pub(crate) fn clear_pc_cache(root: &Path, pc: &str) -> Result<()> {
    let dir = pc_cache_dir(root, pc)?;
    clear_cache_dirs(&dir, None)
}

/// Removes the native offline cache directory for `pc` across the primary cache root and any
/// distinct legacy `data_dir` root without failing when either path is absent.
///
/// # Errors
/// Returns an error if `pc` is empty or removing a directory fails for a reason other than not found.
pub(crate) fn clear_pc_cache_roots(roots: &CacheRoots, pc: &str) -> Result<()> {
    let primary_dir = pc_cache_dir(&roots.primary, pc)?;
    let legacy_dir = match roots.legacy_data_dir.as_deref() {
        Some(legacy_root) => {
            let dir = pc_cache_dir(legacy_root, pc)?;
            (!same_path_on_disk(&primary_dir, &dir)).then_some(dir)
        }
        None => None,
    };
    clear_cache_dirs(&primary_dir, legacy_dir.as_deref())
}

fn clear_cache_dirs(primary_dir: &Path, legacy_dir: Option<&Path>) -> Result<()> {
    let primary_sync = dir_sync_for(primary_dir);
    let primary_key = normalize_dir_key(primary_dir);
    let legacy_sync = legacy_dir.map(|legacy| (dir_sync_for(legacy), normalize_dir_key(legacy)));
    let (mut primary_state, mut legacy_state) = lock_dir_pair(
        &primary_sync,
        &primary_key,
        legacy_sync
            .as_ref()
            .map(|(sync, key)| (sync.as_ref(), key.as_path())),
    );
    primary_state.generation = primary_state.generation.wrapping_add(1);
    if let Some(state) = legacy_state.as_deref_mut() {
        state.generation = state.generation.wrapping_add(1);
    }

    let primary_res = remove_dir_all_if_exists(primary_dir);
    let legacy_res = match legacy_dir {
        Some(legacy) => {
            let res = remove_dir_all_if_exists(legacy);
            if res.is_ok()
                && let Some(parent) = legacy.parent()
            {
                remove_dir_if_empty(parent);
            }
            res
        }
        None => Ok(()),
    };
    primary_res?;
    legacy_res?;
    Ok(())
}

fn remove_dir_all_if_exists(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result.map_err(Into::into),
    }
}

fn remove_dir_if_empty(dir: &Path) {
    let _ = fs::remove_dir(dir);
}

fn has_valid_index(dir: &Path) -> bool {
    let index_path = dir.join(INDEX_FILE);
    let Ok(meta) = fs::symlink_metadata(&index_path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(bytes) = fs::read(&index_path) else {
        return false;
    };
    matches!(
        serde_json::from_slice::<CacheIndex>(&bytes),
        Ok(index) if index.version == INDEX_VERSION
    )
}

fn migrate_or_clean_legacy_dir(
    primary_dir: &Path,
    legacy_dir: &Path,
    legacy_state: Option<&mut DirState>,
) {
    let Ok(meta) = fs::symlink_metadata(legacy_dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }

    let legacy_parent = legacy_dir.parent();
    if has_valid_index(primary_dir) || !has_valid_index(legacy_dir) {
        if let Some(state) = legacy_state {
            state.generation = state.generation.wrapping_add(1);
        }
        if remove_dir_all_if_exists(legacy_dir).is_ok()
            && let Some(parent) = legacy_parent
        {
            remove_dir_if_empty(parent);
        }
        return;
    }

    if move_or_copy_cache_dir(legacy_dir, primary_dir).is_ok() {
        if let Some(state) = legacy_state {
            state.generation = state.generation.wrapping_add(1);
        }
        if let Some(parent) = legacy_parent {
            remove_dir_if_empty(parent);
        }
    }
}

fn move_or_copy_cache_dir(legacy_dir: &Path, primary_dir: &Path) -> Result<()> {
    let parent = primary_dir.parent().context("离线缓存路径缺少父目录")?;
    fs::create_dir_all(parent)?;

    if try_rename_cache_dir(legacy_dir, primary_dir).is_ok() {
        return Ok(());
    }

    copy_cache_dir_to(legacy_dir, primary_dir)?;
    let _ = remove_dir_all_if_exists(legacy_dir);
    Ok(())
}

fn try_rename_cache_dir(legacy_dir: &Path, primary_dir: &Path) -> io::Result<()> {
    if primary_dir.exists() {
        // Remove only if already empty; non-empty invalid targets fall through to copy_cache_dir_to.
        let _ = fs::remove_dir(primary_dir);
    }
    fs::rename(legacy_dir, primary_dir)
}

fn copy_cache_dir_to(legacy_dir: &Path, primary_dir: &Path) -> Result<()> {
    let index_path = legacy_dir.join(INDEX_FILE);
    let meta = fs::symlink_metadata(&index_path)?;
    ensure!(meta.is_file(), "旧缓存索引文件无效");
    let index_bytes = fs::read(&index_path)?;
    let parsed: CacheIndex = serde_json::from_slice(&index_bytes)?;
    ensure!(parsed.version == INDEX_VERSION, "旧缓存索引版本不受支持");

    fs::create_dir_all(primary_dir)?;
    copy_dir_entries_recursive(legacy_dir, primary_dir, 0)?;
    atomic_write_in_existing_dir(&primary_dir.join(INDEX_FILE), &index_bytes)?;
    Ok(())
}

fn copy_dir_entries_recursive(src: &Path, dst: &Path, depth: usize) -> Result<()> {
    ensure!(depth <= MAX_MIGRATION_COPY_DEPTH, "旧缓存目录层级过深");
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if depth == 0 && name == INDEX_FILE {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if file_type.is_dir() {
            fs::create_dir_all(&dst_path)?;
            copy_dir_entries_recursive(&src_path, &dst_path, depth + 1)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Resolves the deterministic per-PC cache directory under `root`.
pub(crate) fn pc_cache_dir(root: &Path, pc: &str) -> Result<PathBuf> {
    ensure!(!pc.is_empty(), "PC 标识无效");
    let digest = record_digest("offline-cache-pc", &[pc]);
    Ok(root.join(CACHE_ROOT_DIR).join(hex_128(&digest)))
}

fn is_repo_snapshot_route(route: &str, params: &Value) -> bool {
    matches!(route, "/open" | "/snapshot")
        || (route == "/coordinator" && str_field(params, "action") != Some("diff"))
}

fn apply_remember_op(
    dir: &Path,
    batch: &mut WriteBatch,
    route: &str,
    params: &Value,
    value: Value,
    at: u64,
    stage_repo_value: bool,
) -> Result<()> {
    if route == "/agent-options" {
        let Some(root) = str_field(params, "root") else {
            return Ok(());
        };
        if batch.entry_index("projects").is_some() && !batch.listed(root) {
            return Ok(());
        }
        if !is_agent_options(&value) {
            return Ok(());
        }
        let key = agent_options_key(root, params);
        return batch.put_value(
            EntryKind::AgentOptions,
            key,
            Some(root.to_owned()),
            Some(repo_key(root)),
            value,
            at,
            false,
        );
    }
    if route == "/quota" {
        return batch.put_value(
            EntryKind::Quota,
            "quota".to_owned(),
            None,
            None,
            value,
            at,
            false,
        );
    }
    if route == "/pet/state" {
        if !is_pet_state_response(&value) {
            return Ok(());
        }
        let root = str_field(params, "root")
            .map(str::trim)
            .filter(|r| !r.is_empty());
        if let Some(root) = root {
            if batch.entry_index("projects").is_none() || batch.listed(root) {
                batch.put_value(
                    EntryKind::Pet,
                    pet_root_key(root),
                    Some(root.to_owned()),
                    Some(repo_key(root)),
                    value.clone(),
                    at,
                    false,
                )?;
            }
        }
        return batch.put_value(
            EntryKind::Pet,
            PET_GLOBAL_KEY.to_owned(),
            None,
            None,
            value,
            at,
            false,
        );
    }
    if route == "/projects" {
        return apply_projects_op(batch, value, at);
    }
    if route == "/coordinator" && str_field(params, "action") != Some("diff") {
        let Some(root) = str_field(params, "root") else {
            return Ok(());
        };
        if !batch.listed(root) || !is_repo_snapshot_response(&value) {
            return Ok(());
        }
        return apply_repo_snapshot_op(dir, batch, root, value, at, stage_repo_value);
    }
    let Some(addr) = route_address(route, params) else {
        return Ok(());
    };
    if let Some(root) = addr.root.as_deref()
        && !batch.listed(root)
    {
        return Ok(());
    }
    if route == "/snapshot" || route == "/open" {
        let Some(root) = addr.root.as_deref() else {
            return Ok(());
        };
        return apply_repo_snapshot_op(dir, batch, root, value, at, stage_repo_value);
    }
    batch.put_value(addr.kind, addr.key, addr.root, addr.owner, value, at, false)
}

fn apply_projects_op(batch: &mut WriteBatch, value: Value, at: u64) -> Result<()> {
    let Some(roots) = extract_string_list(&value) else {
        return Ok(());
    };
    let root_set: HashSet<&str> = roots.iter().map(String::as_str).collect();
    let has_stale = batch
        .index
        .entries
        .iter()
        .any(|row| row.root.as_deref().is_some_and(|r| !root_set.contains(r)));
    if batch.entry_index("projects").is_some()
        && !has_stale
        && batch.projects.as_deref() == Some(roots.as_slice())
    {
        return Ok(());
    }
    if has_stale {
        batch.prune_unlisted_roots(&root_set);
    }
    batch.put_value(
        EntryKind::Projects,
        "projects".to_owned(),
        None,
        None,
        value,
        at,
        false,
    )
}

fn apply_repo_snapshot_op(
    dir: &Path,
    batch: &mut WriteBatch,
    root: &str,
    response: Value,
    at: u64,
    stage_repo_value: bool,
) -> Result<()> {
    let key = repo_key(root);
    let is_unchanged = response.get("unchanged").and_then(Value::as_bool) == Some(true);
    let is_delta = response.get("delta").and_then(Value::as_bool) == Some(true);

    if is_unchanged
        && let Some(pos) = batch.entry_index(&key)
        && let Some(prev_seq) = batch.index.entries[pos].seq
        && let Some(resp_seq) = response.get("seq").and_then(Value::as_f64)
    {
        let resp_hash = response.get("stateHash");
        let same_hash = match resp_hash {
            None => true,
            Some(Value::String(s)) => batch.index.entries[pos].state_hash.as_deref() == Some(s),
            Some(_) => false,
        };
        if prev_seq > resp_seq || (prev_seq == resp_seq && same_hash) {
            batch.touch_key(&key);
            return Ok(());
        }
    }

    if !is_unchanged && !is_delta {
        let needs_prev_compare = batch.entry_index(&key).is_some_and(|pos| {
            let entry = &batch.index.entries[pos];
            let seq_differs = match (entry.seq, response.get("seq").and_then(Value::as_f64)) {
                (Some(a), Some(b)) => a != b,
                _ => false,
            };
            let hash_differs = match (
                entry.state_hash.as_deref(),
                response.get("stateHash").and_then(Value::as_str),
            ) {
                (Some(a), Some(b)) => a != b,
                _ => false,
            };
            !seq_differs && !hash_differs
        });
        if !needs_prev_compare {
            return batch.put_value(
                EntryKind::Repo,
                key.clone(),
                Some(root.to_owned()),
                Some(key),
                response,
                at,
                stage_repo_value,
            );
        }
    }

    let (prev, was_staged) = batch.take_value(dir, &key);
    let outcome = apply_repo_snapshot_response(prev, response);
    match outcome.kind {
        SnapshotMergeKind::Ignored => {
            if was_staged
                && stage_repo_value
                && let Some(val) = outcome.snapshot
            {
                batch.staged_values.insert(key, val);
            }
            Ok(())
        }
        SnapshotMergeKind::Unchanged => {
            batch.touch_key(&key);
            if was_staged
                && stage_repo_value
                && let Some(val) = outcome.snapshot
            {
                batch.staged_values.insert(key, val);
            }
            Ok(())
        }
        SnapshotMergeKind::Updated => {
            let Some(merged) = outcome.snapshot else {
                return Ok(());
            };
            batch.put_value(
                EntryKind::Repo,
                key.clone(),
                Some(root.to_owned()),
                Some(key),
                merged,
                at,
                stage_repo_value,
            )
        }
    }
}

fn route_address(route: &str, params: &Value) -> Option<RouteAddress> {
    let root = if route == "/open" {
        str_field(params, "path")
    } else {
        str_field(params, "root")
    }?;
    if root.is_empty() {
        return None;
    }
    let owner = repo_key(root);
    if route == "/open" || route == "/snapshot" {
        return Some(RouteAddress {
            kind: EntryKind::Repo,
            key: owner.clone(),
            root: Some(root.to_owned()),
            owner: Some(owner),
        });
    }
    if route == "/coordinator" && str_field(params, "action") == Some("diff") {
        return Some(RouteAddress {
            kind: EntryKind::Diff,
            key: diff_key(root, params),
            root: Some(root.to_owned()),
            owner: Some(owner),
        });
    }
    None
}

fn repo_key(root: &str) -> String {
    serde_json::to_string(&json!(["repo", root])).expect("serializing repo key")
}

fn pet_root_key(root: &str) -> String {
    serde_json::to_string(&json!(["pet", root])).expect("serializing pet key")
}

fn agent_options_key(root: &str, params: &Value) -> String {
    if params["provider"] == "codex" {
        json!(["agent-options", root, "codex", null]).to_string()
    } else {
        json!(["agent-options", root, str_field(params, "model")]).to_string()
    }
}

fn diff_base_key(root: &str, requirement: Option<&str>, task: Option<&str>) -> String {
    serde_json::to_string(&json!(["diff", root, requirement, task]))
        .expect("serializing diff base key")
}

fn diff_key(root: &str, params: &Value) -> String {
    let requirement = str_field(params, "requirement");
    let task = str_field(params, "task");
    let file = params.get("file");
    let index_only = params.get("indexOnly").and_then(Value::as_bool) == Some(true);
    if file.is_none() && !index_only {
        return diff_base_key(root, requirement, task);
    }
    let mut opts = Map::new();
    if let Some(f) = file {
        opts.insert("file".to_owned(), f.clone());
    }
    if index_only {
        opts.insert("indexOnly".to_owned(), Value::Bool(true));
    }
    serde_json::to_string(&json!(["diff", root, requirement, task, opts]))
        .expect("serializing diff key")
}

fn relative_entry_path(kind: EntryKind, key: &str, file_id: u64) -> String {
    match kind {
        EntryKind::Projects => format!("projects-{file_id:x}.json"),
        EntryKind::Quota => format!("quota-{file_id:x}.json"),
        EntryKind::Pet => format!("pet/{}-{file_id:x}.json", key_hash(key)),
        EntryKind::Repo => format!("repo/{}-{file_id:x}.json", key_hash(key)),
        EntryKind::Diff => format!("diff/{}-{file_id:x}.json", key_hash(key)),
        EntryKind::AgentOptions => format!("agent-options/{}-{file_id:x}.json", key_hash(key)),
    }
}

fn key_hash(key: &str) -> String {
    hex_128(&record_digest("offline-cache-key", &[key]))
}

fn hex_128(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &byte in &digest[..16] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn extract_string_list(value: &Value) -> Option<Vec<String>> {
    let arr = value.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_str()?.to_owned());
    }
    Some(out)
}

pub(crate) fn is_cacheable_op(route: &str, params: &Value, value: &Value) -> bool {
    let unchanged = value.get("unchanged").and_then(Value::as_bool) == Some(true);
    match route {
        "/quota" => true,
        "/pet/state" => is_pet_state_response(value),
        "/projects" => extract_string_list(value).is_some(),
        "/agent-options" => {
            str_field(params, "root").is_some_and(|r| !r.is_empty()) && is_agent_options(value)
        }
        "/open" => str_field(params, "path").is_some_and(|r| !r.is_empty()) && !unchanged,
        "/snapshot" => str_field(params, "root").is_some_and(|r| !r.is_empty()) && !unchanged,
        "/coordinator" => {
            str_field(params, "root").is_some_and(|r| !r.is_empty())
                && (str_field(params, "action") == Some("diff")
                    || (is_repo_snapshot_response(value) && !unchanged))
        }
        _ => false,
    }
}

fn is_pet_state_response(value: &Value) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.get("config").is_some_and(Value::is_object)
            && obj.get("profile").is_some_and(Value::is_object)
    })
}

fn sanitize_pet_fallback_for_root(mut value: Value, requested_root: &str) -> Value {
    let Some(obj) = value.as_object_mut() else {
        return value;
    };
    let same_impression = obj
        .get("impression")
        .and_then(|v| v.get("root"))
        .and_then(Value::as_str)
        == Some(requested_root);
    if !same_impression {
        obj.insert("impression".to_owned(), Value::Null);
    }
    if let Some(gifts) = obj.get_mut("gifts").and_then(Value::as_array_mut) {
        gifts.retain(|gift| gift.get("root").and_then(Value::as_str) == Some(requested_root));
    }
    value
}

fn is_repo_snapshot_response(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|obj| obj.get("seq").is_some_and(Value::is_number))
}

fn is_agent_options(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let valid_list = |list: &Value| {
        list.as_array().is_some_and(|items| {
            items.iter().all(|item| {
                item.get("id").is_some_and(Value::is_string)
                    && item.get("label").is_some_and(Value::is_string)
            })
        })
    };
    if !valid_list(&value["models"]) {
        return false;
    }
    if obj.contains_key("configuredEffort") {
        return ["defaultModel", "configuredEffort"]
            .iter()
            .all(|key| obj.get(*key).is_some_and(|v| v.is_string() || v.is_null()))
            && value["models"].as_array().is_some_and(|models| {
                !models.is_empty()
                    && models.iter().all(|model| {
                        valid_list(&model["efforts"])
                            && model["defaultEffort"].is_string()
                            && model["inputModalities"]
                                .as_array()
                                .is_some_and(|items| items.iter().all(Value::is_string))
                    })
            });
    }
    valid_list(&value["efforts"])
}

fn is_safe_relative_path(rel: &str) -> bool {
    let path = Path::new(rel);
    !path.is_absolute()
        && path.components().all(|c| matches!(c, Component::Normal(_)))
        && !rel.is_empty()
}

fn read_json_file(path: &Path) -> Result<Value> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(Into::into)
}

fn evict_over_quota(entries: &mut Vec<IndexEntry>) -> bool {
    let mut changed = false;
    let mut total: usize = entries.iter().map(|row| row.bytes).sum();
    while total > MAX_PC_CACHE_BYTES && !entries.is_empty() {
        let idx = entries
            .iter()
            .position(|row| row.owner.is_some())
            .unwrap_or(0);
        let removed = entries.remove(idx);
        total = total.saturating_sub(removed.bytes);
        changed = true;
    }
    changed
}

fn reconcile_index_entries(dir: &Path, index: &mut CacheIndex) -> bool {
    let mut changed = false;
    let mut valid = Vec::with_capacity(index.entries.len());
    for mut row in std::mem::take(&mut index.entries) {
        if !is_safe_relative_path(&row.file) {
            changed = true;
            continue;
        }
        let Ok(meta) = fs::metadata(dir.join(&row.file)) else {
            changed = true;
            continue;
        };
        if !meta.is_file() {
            changed = true;
            continue;
        }
        let Ok(actual_bytes) = usize::try_from(meta.len()) else {
            changed = true;
            continue;
        };
        if actual_bytes > MAX_PC_CACHE_BYTES {
            changed = true;
            continue;
        }
        if row.bytes != actual_bytes {
            row.bytes = actual_bytes;
            changed = true;
        }
        valid.push(row);
    }
    index.entries = valid;
    changed | evict_over_quota(&mut index.entries)
}

fn atomic_write_in_existing_dir(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("缓存路径缺少父目录")?;
    ensure!(parent.is_dir(), "离线缓存目录不存在");
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

fn atomic_write_under_cache_dir(cache_dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(cache_dir.is_dir(), "离线缓存目录不存在");
    let parent = path.parent().context("缓存路径缺少父目录")?;
    if parent != cache_dir {
        fs::create_dir_all(parent)?;
    }
    atomic_write_in_existing_dir(path, bytes)
}

fn sweep_orphan_files(dir: &Path, index: &CacheIndex) {
    let live: HashSet<PathBuf> = index
        .entries
        .iter()
        .map(|row| dir.join(&row.file))
        .collect();
    let index_path = dir.join(INDEX_FILE);
    let dirs =
        std::iter::once(dir.to_path_buf()).chain(ENTRY_SUBDIRS.iter().map(|sub| dir.join(sub)));
    for folder in dirs {
        if let Ok(entries) = fs::read_dir(folder) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && path != index_path && !live.contains(&path) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests;
