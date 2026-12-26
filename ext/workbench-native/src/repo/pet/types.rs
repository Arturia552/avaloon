//! Shared data types, defaults, vocabulary normalizers, and structured AI JSON Schema definitions for `/pet/*`.

use crate::AgentConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(super) const DEFAULT_COOLDOWN_SEC: u32 = 120;
pub(super) const MIN_COOLDOWN_SEC: u32 = 10;
pub(super) const MAX_COOLDOWN_SEC: u32 = 3_600;
pub(super) const DEFAULT_HOURLY_LIMIT: u32 = 12;
pub(super) const MAX_HOURLY_LIMIT: u32 = 120;
pub(super) const DEFAULT_DAILY_LIMIT: u32 = 60;
pub(super) const MAX_DAILY_LIMIT: u32 = 600;
pub(super) const LOW_QUOTA_THRESHOLD_PERCENT: u8 = 10;
pub(super) const MAX_GIFTS_LIMIT: i64 = 20;
pub(super) const MAX_DIARY_LIMIT: i64 = 30;
pub(super) const MAX_WHISPER_CHARS: usize = 500;
pub(super) const MAX_WHISPER_HISTORY_ITEMS: usize = 12;
pub(super) const MAX_WHISPER_HISTORY_ITEM_CHARS: usize = 240;
pub(super) const MAX_FEED_CHARS: usize = 3_000;
pub(super) const MAX_PET_NAME_CHARS: usize = 24;
pub(super) const MAX_MILESTONE_KEY_CHARS: usize = 128;
pub(super) const MAX_MILESTONE_TEXT_CHARS: usize = 120;
pub(super) const MAX_REPO_SUMMARY_CHARS: usize = 80;

/// Normalizes any model or legacy mood string onto the authoritative 9-mood wire vocabulary.
pub(super) fn normalize_mood(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "calm" => "calm",
        "curious" => "curious",
        "playful" | "mischievous" => "playful",
        "focused" => "focused",
        "sleepy" => "sleepy",
        "proud" => "proud",
        "alert" | "startled" | "concerned" => "alert",
        "grumpy" => "grumpy",
        "affectionate" | "happy" | "purr" => "affectionate",
        _ => "curious",
    }
}

/// Normalizes any model or legacy action/pose string onto the authoritative action vocabulary.
pub(super) fn normalize_action(raw: &str, fallback: &'static str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "idle" | "tilt_head" => "idle",
        "walk" | "wander" => "walk",
        "run" => "run",
        "hop" | "paw_mischief" => "hop",
        "perch" => "perch",
        "nap" => "nap",
        "stretch" | "purr" => "stretch",
        "bristle" | "alert" => "bristle",
        "celebrate" => "celebrate",
        "peek" => "peek",
        "orb" | "orb_hover" | "orb_glow" => "orb",
        _ => fallback,
    }
}

/// Three-tier focus and anti-obstruction mode for the companion pet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PetFocusMode {
    #[default]
    Active,
    Edge,
    Hidden,
}

impl PetFocusMode {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Edge => "edge",
            Self::Hidden => "hidden",
        }
    }

    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "active" => Some(Self::Active),
            "edge" => Some(Self::Edge),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }
}

/// Global user configuration for the pet feature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetConfig {
    pub enabled: bool,
    pub focus_mode: PetFocusMode,
    pub sound_enabled: bool,
    pub auto_escape_on_tray: bool,
    pub model: Option<AgentConfig>,
    pub cooldown_sec: u32,
    pub hourly_limit: u32,
    pub daily_limit: u32,
    pub updated_at: i64,
}

impl Default for PetConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            focus_mode: PetFocusMode::Active,
            sound_enabled: false,
            auto_escape_on_tray: true,
            model: None,
            cooldown_sec: DEFAULT_COOLDOWN_SEC,
            hourly_limit: DEFAULT_HOURLY_LIMIT,
            daily_limit: DEFAULT_DAILY_LIMIT,
            updated_at: 0,
        }
    }
}

fn clamp_trait(value: f64, default: f64) -> f64 {
    if !value.is_finite() {
        return default;
    }
    let normalized = if value > 1.0 { value / 100.0 } else { value };
    (normalized.clamp(0.0, 1.0) * 1000.0).round() / 1000.0
}

/// Normalized personality trait dimensions (`0.0..=1.0`) evolved across sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct PetTraits {
    pub curiosity: f64,
    pub playfulness: f64,
    pub diligence: f64,
    pub affection: f64,
}

impl Default for PetTraits {
    fn default() -> Self {
        Self {
            curiosity: 0.55,
            playfulness: 0.50,
            diligence: 0.50,
            affection: 0.50,
        }
    }
}

impl PetTraits {
    pub(super) fn normalized(self) -> Self {
        let def = Self::default();
        Self {
            curiosity: clamp_trait(self.curiosity, def.curiosity),
            playfulness: clamp_trait(self.playfulness, def.playfulness),
            diligence: clamp_trait(self.diligence, def.diligence),
            affection: clamp_trait(self.affection, def.affection),
        }
    }
}

/// Snapshot of pet AI budget usage, cooldown, and degradation state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetQuotaStatus {
    pub hourly_used: u32,
    pub hourly_limit: u32,
    pub daily_used: u32,
    pub daily_limit: u32,
    pub cooldown_remaining_sec: u32,
    pub degraded: bool,
}

/// Global singleton companion pet profile persisted across repositories.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetProfile {
    pub name: String,
    pub mood: String,
    pub bond: i64,
    pub stage: i64,
    pub traits: PetTraits,
    pub quirks: Vec<String>,
    pub accessories: Vec<String>,
    pub active_accessory: Option<String>,
    #[serde(default)]
    pub equipped_accessories: Vec<String>,
    pub last_ai_at: i64,
    pub quota: PetQuotaStatus,
    pub updated_at: i64,
}

/// Per-repository territory impression persisted in `pet_repo_impressions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetRepoImpression {
    pub root: String,
    pub summary: String,
    pub familiarity: i64,
    pub language_hint: String,
    pub forage_cursor: i64,
    pub last_seen_at: i64,
    pub last_forage_at: i64,
    pub updated_at: i64,
}

/// Category of a repository foraging gift note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PetGiftKind {
    Todo,
    Commit,
    Hotspot,
    Contract,
    Memory,
    Insight,
}

impl PetGiftKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::Commit => "commit",
            Self::Hotspot => "hotspot",
            Self::Contract => "contract",
            Self::Memory => "memory",
            Self::Insight => "insight",
        }
    }

    pub(super) fn parse(raw: &str) -> Self {
        match raw.trim() {
            "todo" => Self::Todo,
            "commit" => Self::Commit,
            "hotspot" => Self::Hotspot,
            "contract" => Self::Contract,
            "memory" => Self::Memory,
            _ => Self::Insight,
        }
    }
}

/// Navigable workbench target category parsed from a gift's path or deterministic fingerprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum PetGiftTargetKind {
    Source,
    Canvas,
    Board,
    Memory,
}

/// Foraged gift note stored in `pet_gifts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetGift {
    pub id: String,
    pub root: String,
    pub kind: PetGiftKind,
    pub title: String,
    pub note: String,
    pub file_path: Option<String>,
    pub line: Option<i64>,
    pub quote_text: Option<String>,
    pub target_kind: Option<PetGiftTargetKind>,
    pub target_id: Option<String>,
    pub target_requirement: Option<String>,
    pub acked: bool,
    pub created_at: i64,
}

/// Short diary observation stored in `pet_diary`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetDiaryEntry {
    pub id: String,
    pub root: Option<String>,
    pub mood: String,
    pub text: String,
    pub source: String,
    pub created_at: i64,
}

/// Combined state response returned by `POST /pet/state`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetStateResponse {
    pub config: PetConfig,
    pub profile: PetProfile,
    pub impression: Option<PetRepoImpression>,
    pub gifts: Vec<PetGift>,
    pub diary: Vec<PetDiaryEntry>,
}

/// Source reference suggestion aligned with workbench `CodeReference` (never auto-sent).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetQuoteRef {
    pub path: String,
    pub line_start: Option<i64>,
    pub line_end: Option<i64>,
    pub text: Option<String>,
    pub label: Option<String>,
}

/// Local interaction kind accepted by `POST /pet/interact`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PetInteractKind {
    Pet,
    Poke,
    Drag,
    Mode,
    GiftAck,
    Rename,
    Equip,
    GiftDelete,
    GiftsClearAcked,
    DiaryDelete,
    DiaryMilestone,
}

impl PetInteractKind {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "pet" => Some(Self::Pet),
            "poke" => Some(Self::Poke),
            "drag" => Some(Self::Drag),
            "mode" => Some(Self::Mode),
            "gift_ack" => Some(Self::GiftAck),
            "rename" => Some(Self::Rename),
            "equip" => Some(Self::Equip),
            "gift_delete" => Some(Self::GiftDelete),
            "gifts_clear_acked" => Some(Self::GiftsClearAcked),
            "diary_delete" => Some(Self::DiaryDelete),
            "diary_milestone" => Some(Self::DiaryMilestone),
            _ => None,
        }
    }
}

/// Portable pet profile fields included in cross-PC handoff packages.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ExportedPetProfile {
    pub name: String,
    pub mood: String,
    pub bond: i64,
    pub stage: i64,
    pub traits: PetTraits,
    pub quirks: Vec<String>,
    pub accessories: Vec<String>,
    pub active_accessory: Option<String>,
    pub equipped_accessories: Vec<String>,
    pub updated_at: i64,
}

/// Portable repository impression fields included in cross-PC handoff packages.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ExportedPetImpression {
    pub summary: String,
    pub familiarity: i64,
    pub language_hint: String,
    pub forage_cursor: i64,
    pub last_seen_at: i64,
    pub last_forage_at: i64,
    pub updated_at: i64,
}

/// Portable gift record included in cross-PC handoff packages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportedPetGift {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub note: String,
    pub file_path: Option<String>,
    pub line: Option<i64>,
    pub quote_text: Option<String>,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub acked: bool,
    #[serde(default)]
    pub created_at: i64,
}

/// Portable diary entry included in cross-PC handoff packages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportedPetDiaryEntry {
    pub id: String,
    #[serde(default)]
    pub repo_scoped: bool,
    pub mood: String,
    pub text: String,
    pub source: String,
    #[serde(default)]
    pub created_at: i64,
}

/// Cross-PC handoff snapshot carrying pet evolution, repo impression, gifts, and diary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ExportedPetSnapshot {
    pub profile: Option<ExportedPetProfile>,
    pub impression: Option<ExportedPetImpression>,
    pub gifts: Vec<ExportedPetGift>,
    pub diary: Vec<ExportedPetDiaryEntry>,
}

/// Event trigger accepted by `POST /pet/think`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PetThinkTrigger {
    Wander,
    TaskDone,
    VerifyFail,
    Watchdog,
    Idle,
    Delivery,
}

impl PetThinkTrigger {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Wander => "wander",
            Self::TaskDone => "task_done",
            Self::VerifyFail => "verify_fail",
            Self::Watchdog => "watchdog",
            Self::Idle => "idle",
            Self::Delivery => "delivery",
        }
    }

    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "wander" => Some(Self::Wander),
            "task_done" => Some(Self::TaskDone),
            "verify_fail" => Some(Self::VerifyFail),
            "watchdog" => Some(Self::Watchdog),
            "idle" => Some(Self::Idle),
            "delivery" => Some(Self::Delivery),
            _ => None,
        }
    }
}

/// Feed payload kind accepted by `POST /pet/feed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PetFeedKind {
    Code,
    Error,
    Diff,
    File,
    Text,
}

impl PetFeedKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Error => "error",
            Self::Diff => "diff",
            Self::File => "file",
            Self::Text => "text",
        }
    }

    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "code" => Some(Self::Code),
            "error" => Some(Self::Error),
            "diff" => Some(Self::Diff),
            "file" => Some(Self::File),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

/// Deterministic repository foraging candidate gathered by `forage.rs`.
#[derive(Clone, Debug)]
pub(super) struct ForageCandidate {
    pub kind: PetGiftKind,
    pub fallback_title: String,
    pub fallback_note: String,
    pub file_path: Option<String>,
    pub line: Option<i64>,
    pub quote_text: Option<String>,
    pub raw_context: String,
    pub fingerprint: String,
    pub legacy_fingerprint: Option<String>,
    pub language_hint: String,
}

/// Structured AI decision output for `POST /pet/think`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PetThinkAiOutput {
    /// 权威动作：idle / walk / run / hop / perch / nap / stretch / bristle / celebrate / peek / orb。
    pub action: String,
    /// 权威情绪：calm / curious / playful / focused / sleepy / proud / alert / grumpy / affectionate。
    pub mood: String,
    /// 星核变形权重，范围 0.0（黑猫）到 1.0（极光星核）。
    pub morph: f64,
    /// 简短中文气泡独白（最多 36 字，不需说话时填 null）。
    pub bubble: Option<String>,
    /// 可选极短猫灵手账条目（最多 60 字，日常无需每次写时填 null）。
    #[serde(rename = "diaryEntry")]
    pub diary_entry: Option<String>,
    /// 可选新怪癖提示（最多 20 字，无变化时填 null）。
    #[serde(rename = "quirkHint")]
    pub quirk_hint: Option<String>,
}

/// Response returned by `POST /pet/think`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetThinkResponse {
    pub action: String,
    pub mood: String,
    pub morph: f64,
    pub bubble: Option<String>,
    pub diary_entry: Option<String>,
    pub quirk_hint: Option<String>,
    pub degraded: bool,
    pub reason: Option<String>,
}

/// Structured AI wrapper output for `POST /pet/forage`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PetForageAiOutput {
    /// 简短中文纸条标题（最多 24 字）。
    pub title: String,
    /// 猫灵口吻的简短发现备注（最多 72 字）。
    pub note: String,
    /// 可选手账短句（最多 60 字，无需记录时填 null）。
    #[serde(rename = "diaryEntry")]
    pub diary_entry: Option<String>,
    /// 可选仓库领地画像短句（24-60 字，仅在被要求凝练或刷新领地印象时填写，否则填 null）。
    #[serde(rename = "repoSummary")]
    pub repo_summary: Option<String>,
}

/// Response returned by `POST /pet/forage`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetForageResponse {
    pub gift: Option<PetGift>,
    pub degraded: bool,
    pub reason: Option<String>,
}

/// Structured AI output for `POST /pet/whisper`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PetWhisperAiOutput {
    /// 1-2 句简短中文回应（最多 90 字）。
    pub reply: String,
    /// 权威情绪：calm / curious / playful / focused / sleepy / proud / alert / grumpy / affectionate。
    pub mood: String,
    /// 权威动作：idle / walk / run / hop / perch / nap / stretch / bristle / celebrate / peek / orb。
    pub action: String,
    /// 可选回填到主输入框的草稿建议（供用户确认，不适合时填 null）。
    #[serde(rename = "draftSuggestion")]
    pub draft_suggestion: Option<String>,
}

/// Response returned by `POST /pet/whisper`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetWhisperResponse {
    pub reply: String,
    pub mood: String,
    pub action: String,
    pub draft_suggestion: Option<String>,
    pub quote_ref: Option<PetQuoteRef>,
    pub degraded: bool,
    pub reason: Option<String>,
}

/// Structured AI output for `POST /pet/feed`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PetFeedAiOutput {
    /// 伴随动作或咀嚼反应：idle / walk / hop / perch / stretch / bristle / celebrate / orb。
    pub reaction: String,
    /// 权威情绪：calm / curious / playful / focused / sleepy / proud / alert / grumpy / affectionate。
    pub mood: String,
    /// 1-2 句极短吐槽或灵感气泡（最多 80 字）。
    pub bubble: String,
    /// 可选回填到主输入框的草稿建议（供用户确认，无合适建议时填 null）。
    #[serde(rename = "draftSuggestion")]
    pub draft_suggestion: Option<String>,
}

/// Response returned by `POST /pet/feed`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PetFeedResponse {
    pub reaction: String,
    pub mood: String,
    pub bubble: String,
    pub draft_suggestion: Option<String>,
    pub quote_ref: Option<PetQuoteRef>,
    pub degraded: bool,
    pub reason: Option<String>,
}
