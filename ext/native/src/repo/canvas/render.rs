//! Headless Edge/Chrome (CDP) offscreen canvas renderer and SQLite snapshot cache.

use super::types::{CanvasDiagnostic, CanvasKind, CanvasSummary, CanvasTheme, CanvasVirtualFile};
use crate::state::{State, now};
use anyhow::{Context, Result, anyhow, bail, ensure};
use avaloon_canvas::{
    CANVAS_SANDBOX_HOST, CANVAS_SANDBOX_ORIGIN, CANVAS_UI_STATE_MAX_BYTES, CanvasBridgeContext,
    CanvasViewSurface, format_bridge_context_message, format_bridge_state_sync_message,
    merge_canvas_ui_state, parse_sandbox_post_message, sandbox::wrap_html_sandbox_for_view,
    sanitize_svg, sha256_hex, validate_canvas_bundle, validate_chart_canvas,
    wrap_html_sandbox_files, wrap_mermaid_sandbox, wrap_react_sandbox, wrap_react_sandbox_files,
    wrap_vue_sandbox, wrap_vue_sandbox_files,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use image::{
    DynamicImage, ImageFormat, ImageReader, Limits, Rgb, RgbImage, codecs::jpeg::JpegEncoder,
    imageops::FilterType,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env, fmt, fs,
    io::Cursor,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    str::FromStr,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::{Semaphore, mpsc, oneshot, watch},
    task::{JoinHandle, JoinSet},
    time::{self, Instant},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use url::{Host, Url};

const BROWSER_ENV_OVERRIDE: &str = "AVALOON_HEADLESS_BROWSER";
const SNAPSHOT_CACHE_VERSION: &str = "3";
const MAX_SNAPSHOT_CACHE_ENTRIES_PER_CANVAS: i64 = 16;

/// Maximum number of interactive actions accepted in a single render replay call.
pub(crate) const MAX_RENDER_ACTIONS: usize = 16;
/// Maximum UTF-8 character count for `fill` or `select` action values.
pub(crate) const MAX_ACTION_VALUE_CHARS: usize = 4_096;
/// Maximum wait duration in milliseconds for a single `wait` action.
pub(crate) const MAX_ACTION_WAIT_MS: u64 = 2_000;
/// Maximum cumulative wait duration in milliseconds across all `wait` actions.
pub(crate) const MAX_TOTAL_ACTION_WAIT_MS: u64 = 4_000;

const DEFAULT_CONDITION_WAIT_MS: u64 = 1_000;
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_ACTION_TEXT_CHARS: usize = 512;
const MAX_ACTION_SELECTOR_CHARS: usize = 512;
const MAX_ACTION_KEY_CHARS: usize = 64;
const MAX_SCROLL_DELTA: i32 = 50_000;

const DESKTOP_VIEWPORT: (u32, u32) = (1280, 800);
const MOBILE_VIEWPORT: (u32, u32) = (390, 844);
const MAX_FULL_PAGE_HEIGHT: u32 = 2_400;
const MAX_SNAPSHOT_EDGE: u32 = 1_024;
const MAX_SNAPSHOT_IMAGE_BYTES: usize = 512 * 1024;
const MAX_DECODE_EDGE: u32 = 8_192;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

const MAX_RUNTIME_ERRORS: usize = 8;
const MAX_RUNTIME_ERROR_CHARS: usize = 300;
const MAX_INTERACTIVE_ELEMENTS: usize = 40;
const MAX_INTERACTIVE_ELEMENT_CHARS: usize = 120;
const MAX_VISIBLE_TEXT_EXCERPT_CHARS: usize = 400;
const MAX_BRIDGE_EVENTS: usize = 16;
const MAX_BRIDGE_EVENT_DETAIL_CHARS: usize = 300;

const MAX_CONCURRENT_RENDERS: usize = 2;
const RENDER_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
const INTERACTIVE_RENDER_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const SCREENSHOT_AND_DIAG_RESERVE: Duration = Duration::from_millis(2_000);
const BROWSER_START_MAX_WAIT: Duration = Duration::from_secs(4);
const PROXY_MAX_HEADER_BYTES: usize = 16 * 1024;
const PROXY_MAX_CONCURRENT_TUNNELS: usize = 64;
const PROXY_MAX_CONNECT_ADDRS: usize = 8;
const PROXY_CONNECT_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(2_500);
const CDP_MAX_WS_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const BINDING_NAME: &str = "__avaloonNshPost";
const SVG_STRICT_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none';";

static RENDER_SEMAPHORE: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(MAX_CONCURRENT_RENDERS));

/// Target viewport preset for headless canvas rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CanvasRenderViewport {
    #[default]
    Desktop,
    Mobile,
}

impl CanvasRenderViewport {
    pub(crate) const ALL: &'static [Self] = &[Self::Desktop, Self::Mobile];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
        }
    }

    const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Desktop => DESKTOP_VIEWPORT,
            Self::Mobile => MOBILE_VIEWPORT,
        }
    }

    const fn is_mobile(self) -> bool {
        matches!(self, Self::Mobile)
    }
}

impl fmt::Display for CanvasRenderViewport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasRenderViewport {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "desktop" => Ok(Self::Desktop),
            "mobile" => Ok(Self::Mobile),
            _ => bail!("不支持的画布渲染视口: {raw}"),
        }
    }
}

/// Lightweight runtime diagnostics collected alongside an offscreen canvas screenshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasRenderDiagnostics {
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub scroll_width: u32,
    pub scroll_height: u32,
    pub horizontal_overflow: bool,
    pub blank_screen: bool,
    pub timed_out: bool,
    pub clipped: bool,
    pub runtime_errors: Vec<String>,
    pub failed_resources: u32,
    pub interactive_elements: Vec<String>,
    pub visible_text_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_error: Option<String>,
}

/// Rendered or cached offscreen canvas snapshot image and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasRenderSnapshot {
    pub cache_key: String,
    pub mime: String,
    pub image_base64: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub cached: bool,
    pub diagnostics: CanvasRenderDiagnostics,
}

/// Outcome returned by offscreen canvas rendering (read-only or interactive replay).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CanvasRenderOutcome {
    Rendered {
        snapshot: CanvasRenderSnapshot,
        interactive: Option<CanvasInteractiveReplay>,
    },
    Unsupported {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
}

/// Interactive action type replayed against a canvas prototype via headless CDP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CanvasRenderActionKind {
    Click,
    Fill,
    Select,
    Press,
    Hover,
    Scroll,
    Wait,
}

impl CanvasRenderActionKind {
    pub(crate) const ALL: &'static [Self] = &[
        Self::Click,
        Self::Fill,
        Self::Select,
        Self::Press,
        Self::Hover,
        Self::Scroll,
        Self::Wait,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Fill => "fill",
            Self::Select => "select",
            Self::Press => "press",
            Self::Hover => "hover",
            Self::Scroll => "scroll",
            Self::Wait => "wait",
        }
    }
}

impl fmt::Display for CanvasRenderActionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Flat single-step interactive action specification for headless CDP replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CanvasRenderAction {
    #[serde(rename = "type")]
    pub kind: CanvasRenderActionKind,
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub element_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nth: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

/// Execution outcome for a single replayed interactive action step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasActionStepResult {
    pub index: usize,
    #[serde(rename = "type")]
    pub action: CanvasRenderActionKind,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Captured simulated `window.avaloon` bridge call, link click, or auto-dismissed JS dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasBridgeEvent {
    pub kind: String,
    pub detail: String,
}

/// Captured interactive replay step results, simulated bridge events, and simulated UI state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasInteractiveReplay {
    pub action_results: Vec<CanvasActionStepResult>,
    pub bridge_events: Vec<CanvasBridgeEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulated_ui_state: Option<Value>,
}

fn normalize_element_ref(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let Some(digits) = stripped.strip_prefix('e') else {
        bail!("无效的元素引用 ref: {raw}（应为 e1..e{MAX_INTERACTIVE_ELEMENTS}）");
    };
    let num: usize = digits
        .parse()
        .ok()
        .filter(|&n| (1..=MAX_INTERACTIVE_ELEMENTS).contains(&n))
        .with_context(|| {
            format!("无效的元素引用 ref: {raw}（应为 e1..e{MAX_INTERACTIVE_ELEMENTS}）")
        })?;
    Ok(format!("e{num}"))
}

fn normalize_scroll_position(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "top" => Ok("top"),
        "bottom" => Ok("bottom"),
        "left" => Ok("left"),
        "right" => Ok("right"),
        _ => bail!("不支持的 scroll position: {raw}（仅支持 top/bottom/left/right）"),
    }
}

struct CdpKeySpec {
    key: String,
    code: String,
    text: Option<String>,
    windows_vk: u32,
    modifiers: u8,
}

fn parse_cdp_key_spec(raw: &str) -> Result<CdpKeySpec> {
    if raw == " " {
        return Ok(CdpKeySpec {
            key: " ".to_owned(),
            code: "Space".to_owned(),
            text: Some(" ".to_owned()),
            windows_vk: 32,
            modifiers: 0,
        });
    }
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "按键 key 不能为空");
    ensure!(
        trimmed.chars().count() <= MAX_ACTION_KEY_CHARS,
        "按键 key 超过 {MAX_ACTION_KEY_CHARS} 字符上限"
    );

    let mut modifiers: u8 = 0;
    let base = if trimmed == "+" {
        "+"
    } else if let Some(prefix) = trimmed.strip_suffix("++") {
        for part in prefix.split('+').filter(|p| !p.is_empty()) {
            modifiers |= parse_modifier_bit(part)?;
        }
        "+"
    } else if trimmed.contains('+') {
        let mut parts = trimmed.split('+').collect::<Vec<_>>();
        let last = parts.pop().unwrap_or("");
        ensure!(!last.is_empty(), "按键组合缺少主键: {raw}");
        for part in parts {
            modifiers |= parse_modifier_bit(part)?;
        }
        last
    } else {
        trimmed
    };

    let has_non_shift_mod = (modifiers & (1 | 2 | 4)) != 0;
    let lower = base.to_ascii_lowercase();
    let named: Option<(&str, &str, Option<&str>, u32)> = match lower.as_str() {
        "enter" | "return" => Some(("Enter", "Enter", Some("\r"), 13)),
        "escape" | "esc" => Some(("Escape", "Escape", None, 27)),
        "tab" => Some(("Tab", "Tab", None, 9)),
        "backspace" => Some(("Backspace", "Backspace", None, 8)),
        "delete" | "del" => Some(("Delete", "Delete", None, 46)),
        "space" | "spacebar" => Some((" ", "Space", Some(" "), 32)),
        "arrowup" | "up" => Some(("ArrowUp", "ArrowUp", None, 38)),
        "arrowdown" | "down" => Some(("ArrowDown", "ArrowDown", None, 40)),
        "arrowleft" | "left" => Some(("ArrowLeft", "ArrowLeft", None, 37)),
        "arrowright" | "right" => Some(("ArrowRight", "ArrowRight", None, 39)),
        "home" => Some(("Home", "Home", None, 36)),
        "end" => Some(("End", "End", None, 35)),
        "pageup" => Some(("PageUp", "PageUp", None, 33)),
        "pagedown" => Some(("PageDown", "PageDown", None, 34)),
        "insert" => Some(("Insert", "Insert", None, 45)),
        "f1" => Some(("F1", "F1", None, 112)),
        "f2" => Some(("F2", "F2", None, 113)),
        "f3" => Some(("F3", "F3", None, 114)),
        "f4" => Some(("F4", "F4", None, 115)),
        "f5" => Some(("F5", "F5", None, 116)),
        "f6" => Some(("F6", "F6", None, 117)),
        "f7" => Some(("F7", "F7", None, 118)),
        "f8" => Some(("F8", "F8", None, 119)),
        "f9" => Some(("F9", "F9", None, 120)),
        "f10" => Some(("F10", "F10", None, 121)),
        "f11" => Some(("F11", "F11", None, 122)),
        "f12" => Some(("F12", "F12", None, 123)),
        _ => None,
    };

    if let Some((key, code, text, vk)) = named {
        return Ok(CdpKeySpec {
            key: key.to_owned(),
            code: code.to_owned(),
            text: (!has_non_shift_mod).then(|| text.map(str::to_owned)).flatten(),
            windows_vk: vk,
            modifiers,
        });
    }

    let mut chars = base.chars();
    let Some(ch) = chars.next() else {
        bail!("无效的按键名称: {raw}");
    };
    if chars.next().is_some() {
        bail!("不支持的按键名称: {raw}");
    }

    if ch.is_ascii_alphabetic() {
        let upper = ch.to_ascii_uppercase();
        if ch.is_ascii_uppercase() {
            modifiers |= 8;
        }
        let key_str = if (modifiers & 8) != 0 {
            upper.to_string()
        } else {
            ch.to_string()
        };
        return Ok(CdpKeySpec {
            text: (!has_non_shift_mod).then(|| key_str.clone()),
            key: key_str,
            code: format!("Key{upper}"),
            windows_vk: u32::from(upper as u8),
            modifiers,
        });
    }

    if ch.is_ascii_digit() {
        let key_str = ch.to_string();
        return Ok(CdpKeySpec {
            text: (!has_non_shift_mod).then(|| key_str.clone()),
            key: key_str,
            code: format!("Digit{ch}"),
            windows_vk: u32::from(ch as u8),
            modifiers,
        });
    }

    let (code, vk) = match ch {
        '-' | '_' => ("Minus", 189),
        '=' | '+' => ("Equal", 187),
        '[' | '{' => ("BracketLeft", 219),
        ']' | '}' => ("BracketRight", 221),
        '\\' | '|' => ("Backslash", 220),
        ';' | ':' => ("Semicolon", 186),
        '\'' | '"' => ("Quote", 222),
        ',' | '<' => ("Comma", 188),
        '.' | '>' => ("Period", 190),
        '/' | '?' => ("Slash", 191),
        '`' | '~' => ("Backquote", 192),
        _ => ("", 0),
    };
    let key_str = ch.to_string();
    Ok(CdpKeySpec {
        text: (!has_non_shift_mod).then(|| key_str.clone()),
        key: key_str,
        code: code.to_owned(),
        windows_vk: vk,
        modifiers,
    })
}

fn parse_modifier_bit(part: &str) -> Result<u8> {
    match part.trim().to_ascii_lowercase().as_str() {
        "alt" | "option" => Ok(1),
        "ctrl" | "control" => Ok(2),
        "meta" | "cmd" | "command" | "super" => Ok(4),
        "shift" => Ok(8),
        _ => bail!("不支持的修饰键: {part}"),
    }
}

/// Validates an interactive action list before launching headless CDP replay.
///
/// # Errors
/// Returns an error if action count, field combinations, string lengths, key specs, or wait budgets
/// violate contract limits.
pub(crate) fn validate_render_actions(actions: &[CanvasRenderAction]) -> Result<()> {
    ensure!(
        actions.len() <= MAX_RENDER_ACTIONS,
        "交互动作数量超过上限（最多 {MAX_RENDER_ACTIONS} 步，当前 {} 步）",
        actions.len()
    );

    let mut total_wait_ms: u64 = 0;

    for (idx, action) in actions.iter().enumerate() {
        let step = idx + 1;

        if let Some(ref_raw) = action.element_ref.as_deref() {
            normalize_element_ref(ref_raw).with_context(|| format!("第 {step} 步动作参数无效"))?;
        }
        if let Some(text) = action.text.as_deref() {
            ensure!(!text.trim().is_empty(), "第 {step} 步动作的 text 不能为空");
            ensure!(
                text.chars().count() <= MAX_ACTION_TEXT_CHARS,
                "第 {step} 步动作的 text 超过 {MAX_ACTION_TEXT_CHARS} 字符上限"
            );
        }
        if let Some(selector) = action.selector.as_deref() {
            ensure!(
                !selector.trim().is_empty(),
                "第 {step} 步动作的 selector 不能为空"
            );
            ensure!(
                selector.chars().count() <= MAX_ACTION_SELECTOR_CHARS,
                "第 {step} 步动作的 selector 超过 {MAX_ACTION_SELECTOR_CHARS} 字符上限"
            );
        }

        let has_ref = action.element_ref.is_some();
        let has_text_or_sel = action.text.is_some() || action.selector.is_some();
        let has_locator = has_ref || has_text_or_sel;

        ensure!(
            !(has_ref && has_text_or_sel),
            "第 {step} 步动作不能同时指定 ref 与 text/selector"
        );
        if let Some(nth) = action.nth {
            if has_ref {
                ensure!(nth == 0, "第 {step} 步动作指定 ref 时不能设置非零 nth");
            } else {
                ensure!(
                    has_text_or_sel,
                    "第 {step} 步动作指定 nth 时必须同时提供 text 或 selector"
                );
            }
        }

        match action.kind {
            CanvasRenderActionKind::Click | CanvasRenderActionKind::Hover => {
                ensure!(
                    has_locator,
                    "第 {step} 步 {} 动作必须提供 ref、text 或 selector",
                    action.kind
                );
                ensure!(
                    action.value.is_none()
                        && action.key.is_none()
                        && action.delta_x.is_none()
                        && action.delta_y.is_none()
                        && action.position.is_none()
                        && action.ms.is_none(),
                    "第 {step} 步 {} 动作包含不支持的参数",
                    action.kind
                );
            }
            CanvasRenderActionKind::Fill | CanvasRenderActionKind::Select => {
                ensure!(
                    has_locator,
                    "第 {step} 步 {} 动作必须提供 ref、text 或 selector",
                    action.kind
                );
                let Some(val) = action.value.as_deref() else {
                    bail!("第 {step} 步 {} 动作缺少必填参数 value", action.kind);
                };
                ensure!(
                    val.chars().count() <= MAX_ACTION_VALUE_CHARS,
                    "第 {step} 步 {} 动作的 value 超过 {MAX_ACTION_VALUE_CHARS} 字符上限",
                    action.kind
                );
                ensure!(
                    action.key.is_none()
                        && action.delta_x.is_none()
                        && action.delta_y.is_none()
                        && action.position.is_none()
                        && action.ms.is_none(),
                    "第 {step} 步 {} 动作包含不支持的参数",
                    action.kind
                );
            }
            CanvasRenderActionKind::Press => {
                let Some(key) = action.key.as_deref() else {
                    bail!("第 {step} 步 press 动作缺少必填参数 key");
                };
                parse_cdp_key_spec(key).with_context(|| format!("第 {step} 步 press 参数无效"))?;
                ensure!(
                    action.value.is_none()
                        && action.delta_x.is_none()
                        && action.delta_y.is_none()
                        && action.position.is_none()
                        && action.ms.is_none(),
                    "第 {step} 步 press 动作包含不支持的参数"
                );
            }
            CanvasRenderActionKind::Scroll => {
                ensure!(
                    action.value.is_none() && action.key.is_none() && action.ms.is_none(),
                    "第 {step} 步 scroll 动作包含不支持的参数"
                );
                let has_delta = action.delta_x.is_some() || action.delta_y.is_some();
                if let Some(pos) = action.position.as_deref() {
                    normalize_scroll_position(pos)
                        .with_context(|| format!("第 {step} 步 scroll 参数无效"))?;
                    ensure!(
                        !has_delta,
                        "第 {step} 步 scroll 动作不能同时指定 position 与 deltaX/deltaY"
                    );
                }
                if let Some(dx) = action.delta_x {
                    ensure!(
                        (-MAX_SCROLL_DELTA..=MAX_SCROLL_DELTA).contains(&dx),
                        "第 {step} 步 scroll 的 deltaX 超出合理范围"
                    );
                }
                if let Some(dy) = action.delta_y {
                    ensure!(
                        (-MAX_SCROLL_DELTA..=MAX_SCROLL_DELTA).contains(&dy),
                        "第 {step} 步 scroll 的 deltaY 超出合理范围"
                    );
                }
                ensure!(
                    has_locator || has_delta || action.position.is_some(),
                    "第 {step} 步 scroll 动作需要提供目标元素、deltaX/deltaY 或 position"
                );
            }
            CanvasRenderActionKind::Wait => {
                ensure!(
                    !has_ref
                        && action.value.is_none()
                        && action.key.is_none()
                        && action.delta_x.is_none()
                        && action.delta_y.is_none()
                        && action.position.is_none(),
                    "第 {step} 步 wait 动作包含不支持的参数"
                );
                let wait_budget = match action.ms {
                    Some(ms) => {
                        ensure!(ms > 0, "第 {step} 步 wait 的 ms 必须大于 0");
                        ensure!(
                            ms <= MAX_ACTION_WAIT_MS,
                            "第 {step} 步 wait 的 ms 不能超过 {MAX_ACTION_WAIT_MS}"
                        );
                        ms
                    }
                    None => {
                        ensure!(
                            has_text_or_sel,
                            "第 {step} 步 wait 动作需要提供 ms、text 或 selector"
                        );
                        DEFAULT_CONDITION_WAIT_MS
                    }
                };
                total_wait_ms = total_wait_ms.saturating_add(wait_budget);
                ensure!(
                    total_wait_ms <= MAX_TOTAL_ACTION_WAIT_MS,
                    "交互动作累计等待时长超过 {MAX_TOTAL_ACTION_WAIT_MS} ms 上限"
                );
            }
        }
    }

    Ok(())
}

/// Single-snapshot canvas source loaded from one SQLite read transaction for consistent rendering.
#[derive(Debug, Clone)]
pub(crate) struct CanvasRenderSource {
    pub(crate) canvas_id: String,
    pub(crate) slug: String,
    pub(crate) title: String,
    pub(crate) kind: CanvasKind,
    pub(crate) version: i64,
    pub(crate) content: String,
    pub(crate) entry_file: Option<String>,
    pub(crate) files: Option<Vec<CanvasVirtualFile>>,
    pub(crate) allow_stub_placeholders: bool,
    pub(crate) content_sha256: String,
    pub(crate) ui_state: Option<Value>,
    pub(crate) ui_state_sha256: String,
    pub(crate) cached_mermaid_svg: Option<String>,
}

/// Result of preparing a canvas render inside an active SQLite read transaction.
pub(crate) enum PreparedCanvasRender {
    Immediate(CanvasRenderOutcome),
    NeedsRender {
        source: CanvasRenderSource,
        cache_key: String,
    },
}

struct PreparedSandboxDocument {
    html: String,
    wait_for_bridge_ready: bool,
    is_mermaid_live: bool,
    is_app_framework: bool,
}

enum SandboxPreparation {
    Ready(PreparedSandboxDocument),
    CompileError(String),
}

/// Prepares render source, checks kind support, and probes the SQLite snapshot cache using a
/// canvas version already loaded in the same SQLite read transaction.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_canvas_render_from_loaded(
    db: &Connection,
    summary: CanvasSummary,
    version: i64,
    content: String,
    content_sha256: String,
    ui_state: Option<Value>,
    ui_state_loaded: bool,
    theme: CanvasTheme,
    viewport: CanvasRenderViewport,
    full_page: bool,
    is_interactive: bool,
) -> Result<PreparedCanvasRender> {
    ensure!(version >= 1, "版本号无效");
    ensure!(!summary.id.trim().is_empty(), "缺少字段 canvasId");

    let unsupported = if is_interactive {
        unsupported_interactive_kind_reason(summary.kind)
    } else {
        unsupported_kind_reason(summary.kind)
    };
    if let Some(reason) = unsupported {
        return Ok(PreparedCanvasRender::Immediate(
            CanvasRenderOutcome::Unsupported {
                reason: reason.to_owned(),
            },
        ));
    }

    let ui_state = if ui_state_loaded {
        ui_state
    } else {
        super::store::load_ui_state_by_id(db, &summary.id)?
    };
    let ui_state_sha256 = match &ui_state {
        Some(val) => sha256_hex(&serde_json::to_vec(val)?),
        None => sha256_hex(b"null"),
    };
    let version_files = if summary.kind.supports_multi_file() {
        let loaded = super::store::load_version_virtual_files(
            db,
            &summary.id,
            version,
            summary.entry_file.as_deref(),
        )?;
        (!loaded.is_empty()).then_some(loaded)
    } else {
        None
    };
    let mut source = CanvasRenderSource {
        canvas_id: summary.id,
        slug: summary.slug,
        title: summary.title,
        kind: summary.kind,
        version,
        content,
        entry_file: summary.entry_file,
        files: version_files,
        allow_stub_placeholders: true,
        content_sha256,
        ui_state,
        ui_state_sha256,
        cached_mermaid_svg: None,
    };
    let cache_key = compute_snapshot_cache_key(&source, theme, viewport, full_page);
    if !is_interactive
        && let Some(snapshot) = load_cached_snapshot(db, &cache_key, &source.canvas_id)?
    {
        return Ok(PreparedCanvasRender::Immediate(
            CanvasRenderOutcome::Rendered {
                snapshot,
                interactive: None,
            },
        ));
    }
    source.cached_mermaid_svg =
        super::store::load_cached_svg(db, source.kind, &source.content, Some(theme))?;
    Ok(PreparedCanvasRender::NeedsRender { source, cache_key })
}

/// Renders an uncached offscreen canvas snapshot (and optional interactive CDP action replay)
/// from a preloaded [`CanvasRenderSource`].
pub(crate) async fn render_canvas_uncached(
    st: &Arc<State>,
    source: CanvasRenderSource,
    cache_key: String,
    theme: CanvasTheme,
    viewport: CanvasRenderViewport,
    full_page: bool,
    actions: &[CanvasRenderAction],
) -> Result<CanvasRenderOutcome> {
    let CanvasRenderSource {
        canvas_id,
        slug,
        title,
        kind,
        version,
        content,
        entry_file,
        files,
        allow_stub_placeholders,
        ui_state,
        cached_mermaid_svg,
        ..
    } = source;

    ensure!(version >= 1, "版本号无效");
    ensure!(!canvas_id.trim().is_empty(), "缺少字段 canvasId");

    let is_interactive = !actions.is_empty();
    if is_interactive {
        validate_render_actions(actions)?;
    }

    let unsupported = if is_interactive {
        unsupported_interactive_kind_reason(kind)
    } else {
        unsupported_kind_reason(kind)
    };
    if let Some(reason) = unsupported {
        return Ok(CanvasRenderOutcome::Unsupported {
            reason: reason.to_owned(),
        });
    }

    let total_timeout = if is_interactive {
        INTERACTIVE_RENDER_TOTAL_TIMEOUT
    } else {
        RENDER_TOTAL_TIMEOUT
    };
    let deadline = Instant::now() + total_timeout;
    let timeout_label = if is_interactive {
        "无头交互渲染"
    } else {
        "无头渲染"
    };
    let browser_err_label = if is_interactive {
        "无头浏览器交互渲染失败"
    } else {
        "无头浏览器离屏渲染失败"
    };

    let prep_remaining = deadline.saturating_duration_since(Instant::now());
    if prep_remaining.is_zero() {
        return Ok(CanvasRenderOutcome::Unavailable {
            reason: format!("{timeout_label}超过 {} 秒总超时上限", total_timeout.as_secs()),
        });
    }
    let prepared = match time::timeout(
        prep_remaining,
        tokio::task::spawn_blocking(move || {
            prepare_sandbox_document(
                kind,
                &content,
                entry_file.as_deref(),
                files.as_deref(),
                allow_stub_placeholders,
                cached_mermaid_svg.as_deref(),
                theme,
                viewport,
            )
        }),
    )
    .await
    {
        Ok(res) => res.context("准备画布渲染沙箱任务异常")?,
        Err(_) => {
            return Ok(CanvasRenderOutcome::Unavailable {
                reason: format!(
                    "准备画布渲染沙箱超过 {} 秒总超时上限",
                    total_timeout.as_secs()
                ),
            });
        }
    };

    let document = match prepared {
        SandboxPreparation::CompileError(error_msg) => {
            let (vw, vh) = viewport.dimensions();
            return Ok(CanvasRenderOutcome::Rendered {
                snapshot: CanvasRenderSnapshot {
                    cache_key,
                    mime: String::new(),
                    image_base64: String::new(),
                    width: 0,
                    height: 0,
                    bytes: 0,
                    cached: false,
                    diagnostics: CanvasRenderDiagnostics {
                        viewport_width: vw,
                        viewport_height: vh,
                        blank_screen: true,
                        compile_error: Some(truncate_chars(&error_msg, 1_000)),
                        ..CanvasRenderDiagnostics::default()
                    },
                },
                interactive: is_interactive.then(CanvasInteractiveReplay::default),
            });
        }
        SandboxPreparation::Ready(doc) => doc,
    };

    let resolve_remaining = deadline.saturating_duration_since(Instant::now());
    if resolve_remaining.is_zero() {
        return Ok(CanvasRenderOutcome::Unavailable {
            reason: format!("{timeout_label}超过 {} 秒总超时上限", total_timeout.as_secs()),
        });
    }
    let browser_path = match time::timeout(
        resolve_remaining,
        tokio::task::spawn_blocking(resolve_headless_browser_path),
    )
    .await
    {
        Ok(Ok(Ok(path))) => path,
        Ok(Ok(Err(reason))) => return Ok(CanvasRenderOutcome::Unavailable { reason }),
        Ok(Err(err)) => return Err(err).context("检测无头浏览器任务异常"),
        Err(_) => {
            return Ok(CanvasRenderOutcome::Unavailable {
                reason: format!("{timeout_label}超过 {} 秒总超时上限", total_timeout.as_secs()),
            });
        }
    };

    let acquire_remaining = deadline.saturating_duration_since(Instant::now());
    if acquire_remaining.is_zero() {
        return Ok(CanvasRenderOutcome::Unavailable {
            reason: format!("{timeout_label}超过 {} 秒总超时上限", total_timeout.as_secs()),
        });
    }
    let permit = match time::timeout(acquire_remaining, RENDER_SEMAPHORE.acquire()).await {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => {
            return Ok(CanvasRenderOutcome::Unavailable {
                reason: "无头渲染调度队列已关闭".to_owned(),
            });
        }
        Err(_) => {
            return Ok(CanvasRenderOutcome::Unavailable {
                reason: "无头渲染并发队列繁忙，等待空闲渲染槽超时".to_owned(),
            });
        }
    };

    let mut bridge_context = CanvasBridgeContext::default();
    bridge_context.canvas_id = canvas_id.clone();
    bridge_context.slug = slug;
    bridge_context.title = title;
    bridge_context.kind = kind;
    bridge_context.version = version;
    bridge_context.theme = theme;
    bridge_context.view_mode = CanvasViewSurface::Stage;
    bridge_context.session_busy = false;
    bridge_context.session_state = "idle".to_owned();
    bridge_context.read_only = !is_interactive;

    let mode = if is_interactive {
        CdpRenderMode::Interactive(actions)
    } else {
        CdpRenderMode::ReadOnly
    };
    let render_result = render_with_headless_browser(
        &browser_path,
        document,
        &bridge_context,
        ui_state.as_ref(),
        theme,
        viewport,
        full_page,
        mode,
        total_timeout,
        deadline,
    )
    .await;
    drop(permit);

    let output = match render_result {
        Ok(result) => result,
        Err(err) => {
            return Ok(CanvasRenderOutcome::Unavailable {
                reason: format!("{browser_err_label}: {err}"),
            });
        }
    };
    let png_bytes = output.png_bytes;
    let mut diagnostics = output.diagnostics;
    let page_ready = output.page_ready;
    let fatal_runtime_error = output.fatal_runtime_error;
    let interactive = is_interactive.then_some(CanvasInteractiveReplay {
        action_results: output.action_results,
        bridge_events: output.bridge_events,
        simulated_ui_state: output.simulated_ui_state,
    });

    let compress_remaining = deadline.saturating_duration_since(Instant::now());
    if compress_remaining.is_zero() {
        return Ok(CanvasRenderOutcome::Unavailable {
            reason: format!(
                "处理画布截图超过 {} 秒总超时上限",
                total_timeout.as_secs()
            ),
        });
    }
    let encoded = match time::timeout(
        compress_remaining,
        tokio::task::spawn_blocking(move || compress_screenshot_png(&png_bytes, theme)),
    )
    .await
    {
        Ok(Ok(Ok(out))) => out,
        Ok(Ok(Err(err))) => {
            return Ok(CanvasRenderOutcome::Unavailable {
                reason: format!("处理画布截图失败: {err}"),
            });
        }
        Ok(Err(err)) => return Err(err).context("压缩画布截图任务异常"),
        Err(_) => {
            return Ok(CanvasRenderOutcome::Unavailable {
                reason: format!(
                    "处理画布截图超过 {} 秒总超时上限",
                    total_timeout.as_secs()
                ),
            });
        }
    };

    diagnostics.blank_screen = encoded.pixel_blank;

    let jpeg_len = encoded.jpeg_bytes.len();
    let image_base64 = STANDARD.encode(&encoded.jpeg_bytes);
    drop(encoded.jpeg_bytes);

    let snapshot = CanvasRenderSnapshot {
        cache_key,
        mime: "image/jpeg".to_owned(),
        image_base64,
        width: encoded.width,
        height: encoded.height,
        bytes: jpeg_len,
        cached: false,
        diagnostics,
    };

    let snapshot = if !is_interactive
        && !snapshot.diagnostics.timed_out
        && snapshot.diagnostics.compile_error.is_none()
        && !snapshot.image_base64.is_empty()
        && page_ready
        && !fatal_runtime_error
        && snapshot.diagnostics.failed_resources == 0
    {
        let st = Arc::clone(st);
        match tokio::task::spawn_blocking(move || {
            let res = st.write_silent(|db| {
                store_cached_snapshot(db, &canvas_id, version, theme, viewport, &snapshot)?;
                prune_snapshot_cache(db, &canvas_id)
            });
            (snapshot, res)
        })
        .await
        {
            Ok((snapshot, Ok(()))) => snapshot,
            Ok((snapshot, Err(err))) => {
                log::warn!("canvas snapshot cache persist failed: {err}");
                snapshot
            }
            Err(err) => return Err(err).context("写入画布快照缓存任务异常"),
        }
    } else {
        snapshot
    };

    Ok(CanvasRenderOutcome::Rendered {
        snapshot,
        interactive,
    })
}

/// Removes stale-version and excess cached snapshots for one canvas.
pub(crate) fn prune_snapshot_cache(db: &Connection, canvas_id: &str) -> Result<()> {
    db.execute(
        "DELETE FROM session_canvas_snapshot_cache
         WHERE canvas_id = ?1
           AND version NOT IN (
               SELECT version FROM session_canvas_versions WHERE canvas_id = ?1
           )",
        [canvas_id],
    )?;
    db.execute(
        "DELETE FROM session_canvas_snapshot_cache
         WHERE canvas_id = ?1
           AND cache_key NOT IN (
               SELECT cache_key FROM session_canvas_snapshot_cache
               WHERE canvas_id = ?1
               ORDER BY updated_at DESC, cache_key ASC
               LIMIT ?2
           )",
        params![canvas_id, MAX_SNAPSHOT_CACHE_ENTRIES_PER_CANVAS],
    )?;
    Ok(())
}

fn unsupported_interactive_kind_reason(kind: CanvasKind) -> Option<&'static str> {
    match kind {
        CanvasKind::Html | CanvasKind::React | CanvasKind::Vue => None,
        CanvasKind::Mermaid | CanvasKind::Svg => {
            Some("mermaid/svg 画布为静态图形，不支持交互动作回放，请省略 actions 参数查看渲染结果")
        }
        CanvasKind::Markdown | CanvasKind::Code | CanvasKind::Chart => {
            unsupported_kind_reason(kind)
        }
    }
}

fn unsupported_kind_reason(kind: CanvasKind) -> Option<&'static str> {
    match kind {
        CanvasKind::Markdown => {
            Some("markdown 画布无需浏览器离屏截图，请使用 source/outline/search 视图查看")
        }
        CanvasKind::Code => {
            Some("code 画布为纯源码，无需浏览器离屏截图，请使用 source/outline/search 视图查看")
        }
        CanvasKind::Chart => {
            Some("chart 画布使用客户端原生图表组件渲染，不支持后端无头截图，请使用 source 视图查看")
        }
        CanvasKind::Html
        | CanvasKind::React
        | CanvasKind::Vue
        | CanvasKind::Mermaid
        | CanvasKind::Svg => None,
    }
}

fn update_hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn compute_snapshot_cache_key(
    source: &CanvasRenderSource,
    theme: CanvasTheme,
    viewport: CanvasRenderViewport,
    full_page: bool,
) -> String {
    let mut hasher = Sha256::new();
    update_hash_field(&mut hasher, SNAPSHOT_CACHE_VERSION.as_bytes());
    update_hash_field(&mut hasher, source.canvas_id.as_bytes());
    update_hash_field(&mut hasher, source.slug.as_bytes());
    update_hash_field(&mut hasher, source.title.as_bytes());
    hasher.update(source.version.to_be_bytes());
    update_hash_field(&mut hasher, source.kind.as_str().as_bytes());
    update_hash_field(&mut hasher, source.content_sha256.as_bytes());
    update_hash_field(&mut hasher, source.ui_state_sha256.as_bytes());
    update_hash_field(&mut hasher, theme.as_str().as_bytes());
    update_hash_field(&mut hasher, viewport.as_str().as_bytes());
    hasher.update([u8::from(full_page)]);
    if let Some(files) = source.files.as_deref() {
        update_hash_field(
            &mut hasher,
            source.entry_file.as_deref().unwrap_or("").as_bytes(),
        );
        if files.iter().any(|f| f.is_stub) {
            hasher.update([u8::from(source.allow_stub_placeholders)]);
        }
    }
    hex::encode(hasher.finalize())
}

fn load_cached_snapshot(
    db: &Connection,
    cache_key: &str,
    canvas_id: &str,
) -> Result<Option<CanvasRenderSnapshot>> {
    let row: Option<(String, String, i64, i64, i64, String)> = db
        .prepare_cached(
            "SELECT mime, image_base64, width, height, bytes, diagnostics_json
             FROM session_canvas_snapshot_cache
             WHERE cache_key = ?1 AND canvas_id = ?2",
        )?
        .query_row(params![cache_key, canvas_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .optional()?;
    let Some((mime, image_base64, width, height, bytes, diagnostics_json)) = row else {
        return Ok(None);
    };
    let Ok(diagnostics) = serde_json::from_str::<CanvasRenderDiagnostics>(&diagnostics_json) else {
        return Ok(None);
    };
    Ok(Some(CanvasRenderSnapshot {
        cache_key: cache_key.to_owned(),
        mime,
        image_base64,
        width: u32::try_from(width).unwrap_or(0),
        height: u32::try_from(height).unwrap_or(0),
        bytes: usize::try_from(bytes).unwrap_or(0),
        cached: true,
        diagnostics,
    }))
}

fn store_cached_snapshot(
    db: &Connection,
    canvas_id: &str,
    version: i64,
    theme: CanvasTheme,
    viewport: CanvasRenderViewport,
    snapshot: &CanvasRenderSnapshot,
) -> Result<()> {
    let diagnostics_json = serde_json::to_string(&snapshot.diagnostics)?;
    let updated_at = now();
    db.execute(
        "INSERT OR REPLACE INTO session_canvas_snapshot_cache(
            cache_key, canvas_id, version, theme, viewport, mime, image_base64,
            width, height, bytes, diagnostics_json, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            snapshot.cache_key,
            canvas_id,
            version,
            theme.as_str(),
            viewport.as_str(),
            snapshot.mime,
            snapshot.image_base64,
            i64::from(snapshot.width),
            i64::from(snapshot.height),
            i64::try_from(snapshot.bytes).unwrap_or(i64::MAX),
            diagnostics_json,
            updated_at,
        ],
    )?;
    Ok(())
}

fn wrap_svg_document(svg_markup: &str, theme: CanvasTheme, mermaid_surface: bool) -> String {
    let (scheme, bg, fg) = match (theme, mermaid_surface) {
        (CanvasTheme::Light, true) => ("light", "#ffffff", "#1e201f"),
        (CanvasTheme::Dark, true) => ("dark", "#1f2221", "#ecebe6"),
        (CanvasTheme::Light, false) => ("light", "#f6f5f1", "#1e201f"),
        (CanvasTheme::Dark, false) => ("dark", "#141514", "#ecebe6"),
    };
    let theme_attr = theme.as_str();
    format!(
        "<!doctype html><html lang=\"zh-CN\" data-avaloon-theme=\"{theme_attr}\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{SVG_STRICT_CSP}\">\
<style>\
html,body{{color-scheme:{scheme};background:{bg};color:{fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;box-sizing:border-box;}}\
*,*::before,*::after{{box-sizing:inherit;}}\
#svg-stage{{width:100%;text-align:center;}}\
#svg-stage>svg{{max-width:100%;height:auto;display:inline-block;}}\
</style>\
</head><body><div id=\"svg-stage\">{svg_markup}</div></body></html>"
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_sandbox_document(
    kind: CanvasKind,
    content: &str,
    entry_file: Option<&str>,
    files: Option<&[CanvasVirtualFile]>,
    allow_stub_placeholders: bool,
    cached_mermaid_svg: Option<&str>,
    theme: CanvasTheme,
    viewport: CanvasRenderViewport,
) -> SandboxPreparation {
    if kind.supports_multi_file()
        && let Some(bundle_files) = files.filter(|f| !f.is_empty())
    {
        let pending_paths: Vec<String> = if allow_stub_placeholders {
            bundle_files
                .iter()
                .filter(|f| f.is_stub)
                .map(|f| f.path.clone())
                .collect()
        } else {
            Vec::new()
        };
        let (wrapped, is_app_framework) = match kind {
            CanvasKind::Html => (
                wrap_html_sandbox_files(
                    bundle_files,
                    entry_file,
                    theme,
                    viewport.is_mobile(),
                    &pending_paths,
                ),
                false,
            ),
            CanvasKind::React => (
                wrap_react_sandbox_files(bundle_files, entry_file, theme, &pending_paths),
                true,
            ),
            CanvasKind::Vue => (
                wrap_vue_sandbox_files(bundle_files, entry_file, theme, &pending_paths),
                true,
            ),
            _ => unreachable!("supports_multi_file only matches html/react/vue"),
        };
        if !wrapped.ok {
            return SandboxPreparation::CompileError(
                wrapped
                    .error
                    .unwrap_or_else(|| format!("{kind} 多文件编译失败")),
            );
        }
        return SandboxPreparation::Ready(PreparedSandboxDocument {
            html: wrapped.html,
            wait_for_bridge_ready: true,
            is_mermaid_live: false,
            is_app_framework,
        });
    }

    match kind {
        CanvasKind::Html => SandboxPreparation::Ready(PreparedSandboxDocument {
            html: wrap_html_sandbox_for_view(content, theme, viewport.is_mobile()).html,
            wait_for_bridge_ready: true,
            is_mermaid_live: false,
            is_app_framework: false,
        }),
        CanvasKind::React => {
            let wrapped = wrap_react_sandbox(content, theme);
            if !wrapped.ok {
                return SandboxPreparation::CompileError(
                    wrapped.error.unwrap_or_else(|| "React 编译失败".to_owned()),
                );
            }
            SandboxPreparation::Ready(PreparedSandboxDocument {
                html: wrapped.html,
                wait_for_bridge_ready: true,
                is_mermaid_live: false,
                is_app_framework: true,
            })
        }
        CanvasKind::Vue => {
            let wrapped = wrap_vue_sandbox(content, theme);
            if !wrapped.ok {
                return SandboxPreparation::CompileError(
                    wrapped.error.unwrap_or_else(|| "Vue 编译失败".to_owned()),
                );
            }
            SandboxPreparation::Ready(PreparedSandboxDocument {
                html: wrapped.html,
                wait_for_bridge_ready: true,
                is_mermaid_live: false,
                is_app_framework: true,
            })
        }
        CanvasKind::Mermaid => {
            if let Some(svg) = cached_mermaid_svg.filter(|s| !s.trim().is_empty()) {
                let sanitized = sanitize_svg(svg);
                if !sanitized.svg.is_empty() {
                    return SandboxPreparation::Ready(PreparedSandboxDocument {
                        html: wrap_svg_document(&sanitized.svg, theme, true),
                        wait_for_bridge_ready: false,
                        is_mermaid_live: false,
                        is_app_framework: false,
                    });
                }
            }
            SandboxPreparation::Ready(PreparedSandboxDocument {
                html: wrap_mermaid_sandbox(content, theme).html,
                wait_for_bridge_ready: true,
                is_mermaid_live: true,
                is_app_framework: false,
            })
        }
        CanvasKind::Svg => {
            let sanitized = sanitize_svg(content);
            SandboxPreparation::Ready(PreparedSandboxDocument {
                html: wrap_svg_document(&sanitized.svg, theme, false),
                wait_for_bridge_ready: false,
                is_mermaid_live: false,
                is_app_framework: false,
            })
        }
        CanvasKind::Markdown | CanvasKind::Code | CanvasKind::Chart => {
            SandboxPreparation::CompileError("不支持的离屏渲染画布类型".to_owned())
        }
    }
}

/// Deterministic zero-token verification report returned by [`verify_canvas_bundle_zero_token`].
#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasZeroTokenVerifyResult {
    pub ok: bool,
    pub canvas_id: String,
    pub slug: String,
    pub version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_file: Option<String>,
    pub browser_checked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_skip_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub diagnostics: Vec<CanvasDiagnostic>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub error_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_error: Option<String>,
    #[serde(default)]
    pub runtime_errors: Vec<String>,
    pub blank_screen: bool,
    pub failed_resources: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_diagnostics: Option<CanvasRenderDiagnostics>,
}

#[allow(dead_code)]
fn push_unique_path(out: &mut Vec<String>, path: &str) {
    if !path.is_empty() && !out.iter().any(|existing| existing == path) {
        out.push(path.to_owned());
    }
}

#[allow(dead_code)]
fn collect_implicated_error_files(
    diagnostics: &[CanvasDiagnostic],
    messages: &[&str],
    known_paths: &[String],
    entry_file: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    for diag in diagnostics {
        if let Some(fp) = diag.file_path.as_deref() {
            push_unique_path(&mut out, fp);
        }
    }
    for msg in messages {
        for path in known_paths {
            if msg.contains(path.as_str()) {
                push_unique_path(&mut out, path);
            }
        }
    }
    if out.is_empty()
        && let Some(entry) = entry_file
    {
        push_unique_path(&mut out, entry);
    }
    out
}

#[allow(dead_code)]
fn format_zero_token_failure_summary(
    compile_error: Option<&str>,
    diagnostics: &[CanvasDiagnostic],
    runtime_errors: &[String],
    blank_screen: bool,
    failed_resources: u32,
) -> String {
    let mut parts = Vec::new();
    if let Some(err) = compile_error.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("编译错误: {}", truncate_chars(err.trim(), 400)));
    } else if !diagnostics.is_empty() {
        let diag_lines: Vec<String> = diagnostics
            .iter()
            .take(4)
            .map(|d| match (&d.file_path, d.line, d.column) {
                (Some(fp), Some(line), Some(col)) => format!("{fp}:L{line}:{col} {}", d.message),
                (Some(fp), Some(line), None) => format!("{fp}:L{line} {}", d.message),
                (Some(fp), None, _) => format!("{fp}: {}", d.message),
                (None, _, _) => d.message.clone(),
            })
            .collect();
        parts.push(format!("校验错误: {}", diag_lines.join("; ")));
    }
    if !runtime_errors.is_empty() {
        let joined = runtime_errors
            .iter()
            .take(3)
            .map(|e| truncate_chars(e.trim(), 200))
            .collect::<Vec<_>>()
            .join("; ");
        parts.push(format!("运行期错误: {joined}"));
    }
    if blank_screen {
        parts.push("离屏渲染检测到白屏（无可见内容）".to_owned());
    }
    if failed_resources > 0 {
        parts.push(format!("离屏渲染存在 {failed_resources} 个失败资源请求"));
    }
    if parts.is_empty() {
        "画布自检未通过".to_owned()
    } else {
        parts.join(" | ")
    }
}

/// Runs deterministic zero-LLM verification on a session canvas:
/// 1. Full pure-Rust OXC cross-file compilation, local import graph resolution, and stub check.
/// 2. When compilation passes and a local headless browser is available, runs offscreen render
///    diagnostics checking `compile_error`, `runtime_errors`, `blank_screen`, and
///    `failed_resources` (gracefully degrading to OXC-only when no headless browser is available).
#[allow(dead_code)]
pub(crate) async fn verify_canvas_bundle_zero_token(
    st: &Arc<State>,
    root: &str,
    requirement: &str,
    slug: &str,
) -> Result<CanvasZeroTokenVerifyResult> {
    let loaded = {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let requirement = requirement.to_owned();
        let slug = slug.to_owned();
        tokio::task::spawn_blocking(move || {
            st.read_snapshot(|db| {
                let target = super::store::load_canvas_read_target(
                    db,
                    &root,
                    &requirement,
                    &slug,
                    None,
                    None,
                    super::types::CanvasReadOptions {
                        include_versions: false,
                        include_ui_state: Some(true),
                    },
                    false,
                )?;
                let parts = target.into_parts(super::types::CanvasReadView::Render);
                let version_files = if parts.header.summary.kind.supports_multi_file() {
                    super::store::load_version_virtual_files(
                        db,
                        &parts.header.summary.id,
                        parts.header.version,
                        parts.header.summary.entry_file.as_deref(),
                    )?
                } else {
                    Vec::new()
                };
                Ok((
                    parts.header.summary,
                    parts.header.version,
                    parts.entry_content,
                    parts.content_sha256,
                    parts.header.ui_state,
                    version_files,
                ))
            })
        })
        .await
        .context("读取画布自检快照任务异常")??
    };

    let (summary, version, entry_content, content_sha256, ui_state, stored_vfiles) = loaded;
    let canvas_id = summary.id.clone();
    let canvas_slug = summary.slug.clone();
    let kind = summary.kind;
    let entry_file = summary
        .entry_file
        .clone()
        .or_else(|| kind.default_entry_file().map(str::to_owned));

    // Stage 1: pure-Rust OXC cross-file / static validation (zero LLM tokens).
    let (stage1_ok, stage1_diags, stage1_warnings, stage1_compile_err, known_paths) = {
        let entry_content = entry_content.clone();
        let entry_file = entry_file.clone();
        let stored_vfiles = stored_vfiles.clone();
        tokio::task::spawn_blocking(move || {
            if kind.supports_multi_file() {
                let bundle_files = if stored_vfiles.is_empty() {
                    vec![CanvasVirtualFile {
                        path: entry_file
                            .clone()
                            .unwrap_or_else(|| "App.tsx".to_owned()),
                        content: entry_content,
                        is_stub: false,
                    }]
                } else {
                    stored_vfiles
                };
                let known_paths: Vec<String> =
                    bundle_files.iter().map(|f| f.path.clone()).collect();
                let mut diagnostics = Vec::new();
                for file in &bundle_files {
                    if file.is_stub {
                        diagnostics.push(CanvasDiagnostic {
                            file_path: Some(file.path.clone()),
                            line: None,
                            column: None,
                            message: "虚拟文件仍为未完成的占位模块 (isStub=true)".to_owned(),
                        });
                    }
                }
                let validation =
                    validate_canvas_bundle(kind, &bundle_files, entry_file.as_deref(), &[]);
                let warnings = validation.warnings;
                let compile_err = validation.error;
                diagnostics.extend(validation.diagnostics);
                let ok = validation.ok && diagnostics.is_empty();
                return (ok, diagnostics, warnings, compile_err, known_paths);
            }
            match kind {
                CanvasKind::Chart => match validate_chart_canvas(&entry_content) {
                    Ok(_) => (true, Vec::new(), Vec::new(), None, Vec::new()),
                    Err(err) => {
                        let msg = err.to_string();
                        (
                            false,
                            vec![CanvasDiagnostic {
                                file_path: None,
                                line: None,
                                column: None,
                                message: msg.clone(),
                            }],
                            Vec::new(),
                            Some(msg),
                            Vec::new(),
                        )
                    }
                },
                CanvasKind::Svg => {
                    let sanitized = sanitize_svg(&entry_content);
                    if sanitized.svg.is_empty() {
                        let msg = "SVG 内容净化后为空".to_owned();
                        (
                            false,
                            vec![CanvasDiagnostic {
                                file_path: None,
                                line: None,
                                column: None,
                                message: msg.clone(),
                            }],
                            sanitized.warnings,
                            Some(msg),
                            Vec::new(),
                        )
                    } else {
                        (true, Vec::new(), sanitized.warnings, None, Vec::new())
                    }
                }
                CanvasKind::Markdown | CanvasKind::Code | CanvasKind::Mermaid => {
                    (true, Vec::new(), Vec::new(), None, Vec::new())
                }
                CanvasKind::Html | CanvasKind::React | CanvasKind::Vue => {
                    unreachable!("handled by supports_multi_file")
                }
            }
        })
        .await
        .context("执行画布 OXC 静态校验任务异常")?
    };

    if !stage1_ok {
        let err_msgs: Vec<&str> = stage1_compile_err.iter().map(String::as_str).collect();
        let error_files = collect_implicated_error_files(
            &stage1_diags,
            &err_msgs,
            &known_paths,
            entry_file.as_deref(),
        );
        let failure_summary = format_zero_token_failure_summary(
            stage1_compile_err.as_deref(),
            &stage1_diags,
            &[],
            false,
            0,
        );
        return Ok(CanvasZeroTokenVerifyResult {
            ok: false,
            canvas_id,
            slug: canvas_slug,
            version,
            entry_file,
            browser_checked: false,
            browser_skip_reason: Some("静态编译校验未通过，已跳过无头浏览器离屏渲染".to_owned()),
            summary: Some(failure_summary),
            diagnostics: stage1_diags,
            warnings: stage1_warnings,
            error_files,
            compile_error: stage1_compile_err,
            runtime_errors: Vec::new(),
            blank_screen: false,
            failed_resources: 0,
            render_diagnostics: None,
        });
    }

    // Stage 2: optional headless browser offscreen diagnostics (gracefully degrades if unavailable).
    if let Some(reason) = unsupported_kind_reason(kind) {
        return Ok(CanvasZeroTokenVerifyResult {
            ok: true,
            canvas_id,
            slug: canvas_slug,
            version,
            entry_file,
            browser_checked: false,
            browser_skip_reason: Some(reason.to_owned()),
            summary: None,
            diagnostics: Vec::new(),
            warnings: stage1_warnings,
            error_files: Vec::new(),
            compile_error: None,
            runtime_errors: Vec::new(),
            blank_screen: false,
            failed_resources: 0,
            render_diagnostics: None,
        });
    }

    let theme = CanvasTheme::Light;
    let viewport = CanvasRenderViewport::Desktop;
    let full_page = false;
    let render_prep = {
        let st = Arc::clone(st);
        let summary_for_prep = summary.clone();
        let entry_content_for_prep = entry_content.clone();
        let sha_for_prep = content_sha256.clone();
        let ui_state_for_prep = ui_state.clone();
        tokio::task::spawn_blocking(move || {
            st.read_snapshot(|db| {
                prepare_canvas_render_from_loaded(
                    db,
                    summary_for_prep,
                    version,
                    entry_content_for_prep,
                    sha_for_prep,
                    ui_state_for_prep,
                    true,
                    theme,
                    viewport,
                    full_page,
                    false,
                )
            })
        })
        .await
        .context("准备画布离屏自检任务异常")??
    };

    let outcome = match render_prep {
        PreparedCanvasRender::Immediate(outcome) => outcome,
        PreparedCanvasRender::NeedsRender {
            mut source,
            cache_key,
        } => {
            source.allow_stub_placeholders = false;
            match render_canvas_uncached(st, source, cache_key, theme, viewport, full_page, &[])
                .await
            {
                Ok(outcome) => outcome,
                Err(err) => CanvasRenderOutcome::Unavailable {
                    reason: format!("画布离屏自检执行失败: {err}"),
                },
            }
        }
    };

    match outcome {
        CanvasRenderOutcome::Unsupported { reason }
        | CanvasRenderOutcome::Unavailable { reason } => Ok(CanvasZeroTokenVerifyResult {
            ok: true,
            canvas_id,
            slug: canvas_slug,
            version,
            entry_file,
            browser_checked: false,
            browser_skip_reason: Some(reason),
            summary: None,
            diagnostics: Vec::new(),
            warnings: stage1_warnings,
            error_files: Vec::new(),
            compile_error: None,
            runtime_errors: Vec::new(),
            blank_screen: false,
            failed_resources: 0,
            render_diagnostics: None,
        }),
        CanvasRenderOutcome::Rendered { snapshot, .. } => {
            let diag = snapshot.diagnostics;
            let compile_error = diag
                .compile_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let runtime_errors = diag.runtime_errors.clone();
            let blank_screen = diag.blank_screen;
            let failed_resources = diag.failed_resources;
            let ok = compile_error.is_none()
                && runtime_errors.is_empty()
                && !blank_screen
                && failed_resources == 0;

            let mut diagnostics = Vec::new();
            let mut raw_messages: Vec<&str> = Vec::new();
            if let Some(ref err) = compile_error {
                raw_messages.push(err.as_str());
                diagnostics.push(CanvasDiagnostic {
                    file_path: None,
                    line: None,
                    column: None,
                    message: err.clone(),
                });
            }
            for err in &runtime_errors {
                raw_messages.push(err.as_str());
                diagnostics.push(CanvasDiagnostic {
                    file_path: None,
                    line: None,
                    column: None,
                    message: err.clone(),
                });
            }
            if blank_screen {
                diagnostics.push(CanvasDiagnostic {
                    file_path: entry_file.clone(),
                    line: None,
                    column: None,
                    message: "离屏渲染检测到白屏（页面未渲染出可见像素内容）".to_owned(),
                });
            }
            if failed_resources > 0 {
                diagnostics.push(CanvasDiagnostic {
                    file_path: None,
                    line: None,
                    column: None,
                    message: format!("离屏渲染存在 {failed_resources} 个失败资源请求"),
                });
            }

            let error_files = if ok {
                Vec::new()
            } else {
                collect_implicated_error_files(
                    &diagnostics,
                    &raw_messages,
                    &known_paths,
                    entry_file.as_deref(),
                )
            };
            let failure_summary = (!ok).then(|| {
                format_zero_token_failure_summary(
                    compile_error.as_deref(),
                    &diagnostics,
                    &runtime_errors,
                    blank_screen,
                    failed_resources,
                )
            });

            Ok(CanvasZeroTokenVerifyResult {
                ok,
                canvas_id,
                slug: canvas_slug,
                version,
                entry_file,
                browser_checked: true,
                browser_skip_reason: None,
                summary: failure_summary,
                diagnostics,
                warnings: stage1_warnings,
                error_files,
                compile_error,
                runtime_errors,
                blank_screen,
                failed_resources,
                render_diagnostics: Some(diag),
            })
        }
    }
}

fn find_executable_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn query_windows_app_path(exe_name: &str) -> Option<PathBuf> {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ},
    };
    let subkey = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe_name}");
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        if let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(&subkey, KEY_READ)
            && let Ok(raw) = key.get_value::<String, _>("")
        {
            let trimmed = raw.trim().trim_matches('"');
            if !trimmed.is_empty() {
                let candidate = PathBuf::from(trimmed);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn resolve_headless_browser_path() -> std::result::Result<PathBuf, String> {
    if let Ok(raw) = env::var(BROWSER_ENV_OVERRIDE) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if path.is_file() {
                return Ok(path);
            }
            if !trimmed.contains(['/', '\\'])
                && let Some(found) = find_executable_in_path(&[trimmed])
            {
                return Ok(found);
            }
            return Err(format!(
                "环境变量 {BROWSER_ENV_OVERRIDE} 指定的无头浏览器不可用: {trimmed}"
            ));
        }
    }

    #[cfg(windows)]
    {
        for exe in ["msedge.exe", "chrome.exe"] {
            if let Some(found) = query_windows_app_path(exe) {
                return Ok(found);
            }
        }
        let bases: Vec<PathBuf> = ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .collect();
        let rel_paths = [
            r"Microsoft\Edge\Application\msedge.exe",
            r"Google\Chrome\Application\chrome.exe",
            r"Chromium\Application\chrome.exe",
        ];
        for rel in rel_paths {
            for base in &bases {
                let candidate = base.join(rel);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        if let Some(found) =
            find_executable_in_path(&["msedge.exe", "chrome.exe", "chromium.exe"])
        {
            return Ok(found);
        }
    }

    #[cfg(target_os = "macos")]
    {
        let mut candidates = vec![
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
        ];
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            candidates.push(
                home.join("Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            );
            candidates.push(
                home.join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            );
            candidates.push(home.join("Applications/Chromium.app/Contents/MacOS/Chromium"));
        }
        for candidate in candidates {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        if let Some(found) = find_executable_in_path(&[
            "microsoft-edge",
            "google-chrome",
            "chromium",
            "chromium-browser",
        ]) {
            return Ok(found);
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(found) = find_executable_in_path(&[
            "microsoft-edge",
            "microsoft-edge-stable",
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ]) {
            return Ok(found);
        }
        for path in [
            "/usr/bin/microsoft-edge",
            "/usr/bin/microsoft-edge-stable",
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
        ] {
            let candidate = PathBuf::from(path);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(format!(
        "未在本机检测到可用的 Edge/Chrome/Chromium 无头浏览器（可通过环境变量 {BROWSER_ENV_OVERRIDE} 指定可执行文件路径）"
    ))
}

fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let is_this_network = a == 0;
    let is_cgnat = a == 100 && (b & 0b1100_0000) == 64;
    let is_ietf_protocol = a == 192 && b == 0 && c == 0;
    let is_benchmarking = a == 198 && (b & 0xfe) == 18;
    let is_reserved_future = a >= 240;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || is_this_network
        || is_cgnat
        || is_ietf_protocol
        || is_benchmarking
        || is_reserved_future
}

fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    let is_unique_local = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
    let is_local_nat64 = segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001;
    let is_discard_only = segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0;
    let is_documentation = (segs[0] == 0x2001 && segs[1] == 0x0db8)
        || (segs[0] == 0x3fff && (segs[1] & 0xf000) == 0);
    let is_benchmarking = segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0;
    let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;
    let is_orchid = segs[0] == 0x2001
        && ((segs[1] & 0xfff0) == 0x0010 || (segs[1] & 0xfff0) == 0x0020);
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_unique_local
        || is_link_local
        || is_site_local
        || is_local_nat64
        || is_discard_only
        || is_documentation
        || is_benchmarking
        || is_teredo
        || is_orchid
    {
        return true;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_disallowed_ipv4(v4);
    }
    // RFC 6052 well-known NAT64 prefix 64:ff9b::/96 embeds an IPv4 address in the low 32 bits.
    if segs[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        let embedded = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        );
        return is_disallowed_ipv4(embedded);
    }
    // RFC 3056 6to4 prefix 2002::/16 embeds an IPv4 address in bits 16..48.
    if segs[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            (segs[1] & 0xff) as u8,
            (segs[2] >> 8) as u8,
            (segs[2] & 0xff) as u8,
        );
        return is_disallowed_ipv4(embedded);
    }
    (segs[0] & 0xe000) != 0x2000
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

fn is_disallowed_domain(domain: &str) -> bool {
    let lower = domain.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower == "local"
        || lower == "internal"
        || lower == "invalid"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".invalid")
    {
        return true;
    }
    if let Ok(v4) = lower.parse::<Ipv4Addr>() {
        return is_disallowed_ipv4(v4);
    }
    if let Ok(v6) = lower.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        return is_disallowed_ipv6(v6);
    }
    if let Ok(Host::Ipv4(v4)) = Host::parse(&lower) {
        return is_disallowed_ipv4(v4);
    }
    false
}

enum FetchDecision {
    FulfillSandboxHtml,
    FulfillEmptyNoContent,
    Continue,
    Block,
}

fn classify_cdp_fetch_request(
    raw_url: &str,
    resource_type: Option<&str>,
    is_primary_session: bool,
) -> FetchDecision {
    let Some(rt) = resource_type else {
        return FetchDecision::Block;
    };
    let Ok(parsed) = Url::parse(raw_url) else {
        return FetchDecision::Block;
    };
    let is_document = rt.eq_ignore_ascii_case("Document");

    if parsed.scheme() == "https"
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case(CANVAS_SANDBOX_HOST))
    {
        if parsed.query().is_some() {
            return FetchDecision::Block;
        }
        return match parsed.path() {
            "" | "/" if is_primary_session && is_document => FetchDecision::FulfillSandboxHtml,
            "/favicon.ico" if !is_document => FetchDecision::FulfillEmptyNoContent,
            _ => FetchDecision::Block,
        };
    }

    if is_document {
        return FetchDecision::Block;
    }

    match parsed.scheme() {
        "data" => FetchDecision::Continue,
        "blob" => {
            let inner = raw_url.strip_prefix("blob:").unwrap_or("");
            if inner.starts_with(CANVAS_SANDBOX_ORIGIN) || inner.starts_with("null/") {
                FetchDecision::Continue
            } else if let Ok(inner_url) = Url::parse(inner)
                && is_allowed_https_url(&inner_url)
            {
                FetchDecision::Continue
            } else {
                FetchDecision::Block
            }
        }
        "https" => {
            if is_allowed_https_url(&parsed) {
                FetchDecision::Continue
            } else {
                FetchDecision::Block
            }
        }
        _ => FetchDecision::Block,
    }
}

fn is_allowed_https_url(parsed: &Url) -> bool {
    if parsed.scheme() != "https" {
        return false;
    }
    match parsed.host() {
        Some(Host::Ipv4(ip)) => !is_disallowed_ipv4(ip),
        Some(Host::Ipv6(ip)) => !is_disallowed_ipv6(ip),
        Some(Host::Domain(domain)) => !is_disallowed_domain(domain),
        None => false,
    }
}

enum ConnectGuardReject {
    Forbidden,
    BadGateway,
    GatewayTimeout,
}

fn parse_connect_authority(authority: &str) -> Option<(&str, u16)> {
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#'))
    {
        return None;
    }
    let (host, port_str) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let rest = &authority[close + 1..];
        let port_str = rest.strip_prefix(':')?;
        (&authority[..=close], port_str)
    } else {
        let (host, port_str) = authority.rsplit_once(':')?;
        if host.contains(':') || host.contains('[') || host.contains(']') {
            return None;
        }
        (host, port_str)
    };
    if host.is_empty() || port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some((host, port))
}

async fn resolve_validated_connect_addrs(
    raw_host: &str,
    port: u16,
    deadline: Instant,
) -> std::result::Result<Vec<SocketAddr>, ConnectGuardReject> {
    match Host::parse(raw_host) {
        Ok(Host::Ipv4(ip)) => {
            if is_disallowed_ipv4(ip) {
                return Err(ConnectGuardReject::Forbidden);
            }
            Ok(vec![SocketAddr::new(IpAddr::V4(ip), port)])
        }
        Ok(Host::Ipv6(ip)) => {
            if is_disallowed_ipv6(ip) {
                return Err(ConnectGuardReject::Forbidden);
            }
            Ok(vec![SocketAddr::new(IpAddr::V6(ip), port)])
        }
        Ok(Host::Domain(domain)) => {
            if is_disallowed_domain(&domain) {
                return Err(ConnectGuardReject::Forbidden);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ConnectGuardReject::GatewayTimeout);
            }
            let lookup_wait = remaining.min(PROXY_CONNECT_ATTEMPT_TIMEOUT);
            let resolved = match time::timeout(
                lookup_wait,
                tokio::net::lookup_host((domain.as_str(), port)),
            )
            .await
            {
                Ok(Ok(iter)) => iter,
                Ok(Err(_)) => return Err(ConnectGuardReject::BadGateway),
                Err(_) => return Err(ConnectGuardReject::GatewayTimeout),
            };
            let mut addrs = Vec::new();
            for addr in resolved {
                if is_disallowed_ip(addr.ip()) {
                    return Err(ConnectGuardReject::Forbidden);
                }
                if !addrs.contains(&addr) {
                    addrs.push(addr);
                }
            }
            if addrs.is_empty() {
                return Err(ConnectGuardReject::BadGateway);
            }
            Ok(addrs)
        }
        Err(_) => Err(ConnectGuardReject::Forbidden),
    }
}

async fn write_proxy_error(client: &mut TcpStream, status: &str) {
    let resp = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
    let _ = time::timeout(Duration::from_millis(500), client.write_all(resp.as_bytes())).await;
    let _ = time::timeout(Duration::from_millis(200), client.shutdown()).await;
}

async fn read_proxy_request_head(
    client: &mut TcpStream,
    deadline: Instant,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let leftover = buf.split_off(pos + 4);
            return Some((buf, leftover));
        }
        if buf.len() >= PROXY_MAX_HEADER_BYTES {
            write_proxy_error(client, "431 Request Header Fields Too Large").await;
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let read_limit = (PROXY_MAX_HEADER_BYTES - buf.len()).min(tmp.len());
        let Ok(Ok(n)) = time::timeout(remaining, client.read(&mut tmp[..read_limit])).await else {
            return None;
        };
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

async fn handle_proxy_client(mut client: TcpStream, deadline: Instant) {
    let Some((head, leftover)) = read_proxy_request_head(&mut client, deadline).await else {
        return;
    };
    let Ok(head_str) = std::str::from_utf8(&head) else {
        write_proxy_error(&mut client, "400 Bad Request").await;
        return;
    };
    let first_line = head_str.split("\r\n").next().unwrap_or("");
    let mut parts = first_line.split(' ');
    let (Some(method), Some(authority), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        write_proxy_error(&mut client, "400 Bad Request").await;
        return;
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        write_proxy_error(&mut client, "400 Bad Request").await;
        return;
    }
    if method != "CONNECT" {
        write_proxy_error(&mut client, "403 Forbidden").await;
        return;
    }
    let Some((raw_host, port)) = parse_connect_authority(authority) else {
        write_proxy_error(&mut client, "403 Forbidden").await;
        return;
    };

    let target_addrs = match resolve_validated_connect_addrs(raw_host, port, deadline).await {
        Ok(addrs) => addrs,
        Err(ConnectGuardReject::Forbidden) => {
            write_proxy_error(&mut client, "403 Forbidden").await;
            return;
        }
        Err(ConnectGuardReject::BadGateway) => {
            write_proxy_error(&mut client, "502 Bad Gateway").await;
            return;
        }
        Err(ConnectGuardReject::GatewayTimeout) => {
            write_proxy_error(&mut client, "504 Gateway Timeout").await;
            return;
        }
    };

    let mut connected: Option<(TcpStream, SocketAddr)> = None;
    let mut saw_timeout = false;
    for addr in target_addrs.into_iter().take(PROXY_MAX_CONNECT_ADDRS) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            saw_timeout = true;
            break;
        }
        let attempt_wait = remaining.min(PROXY_CONNECT_ATTEMPT_TIMEOUT);
        match time::timeout(attempt_wait, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                connected = Some((stream, addr));
                break;
            }
            Ok(Err(_)) => continue,
            Err(_) => {
                saw_timeout = true;
                continue;
            }
        }
    }

    let Some((mut upstream, target_addr)) = connected else {
        let status = if saw_timeout {
            "504 Gateway Timeout"
        } else {
            "502 Bad Gateway"
        };
        write_proxy_error(&mut client, status).await;
        return;
    };

    let Ok(peer) = upstream.peer_addr() else {
        write_proxy_error(&mut client, "403 Forbidden").await;
        return;
    };
    if is_disallowed_ip(peer.ip()) || peer != target_addr {
        write_proxy_error(&mut client, "403 Forbidden").await;
        return;
    }

    let _ = upstream.set_nodelay(true);
    let _ = client.set_nodelay(true);

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return;
    }
    if !matches!(
        time::timeout(
            remaining,
            client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n"),
        )
        .await,
        Ok(Ok(()))
    ) {
        return;
    }
    if !leftover.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero()
            || !matches!(
                time::timeout(remaining, upstream.write_all(&leftover)).await,
                Ok(Ok(()))
            )
        {
            return;
        }
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if !remaining.is_zero() {
        let _ = time::timeout(
            remaining,
            tokio::io::copy_bidirectional(&mut client, &mut upstream),
        )
        .await;
    }
}

struct ConnectGuardProxy {
    port: u16,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Option<JoinHandle<()>>,
}

impl ConnectGuardProxy {
    async fn start(deadline: Instant) -> Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .context("启动本地 CONNECT 守卫代理监听失败")?;
        let port = listener
            .local_addr()
            .context("读取本地 CONNECT 守卫代理端口失败")?
            .port();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let accept_task = tokio::spawn(async move {
            let mut tunnels: JoinSet<()> = JoinSet::new();
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    Some(_) = tunnels.join_next(), if !tunnels.is_empty() => {}
                    accept_res = listener.accept() => {
                        let Ok((client, _peer)) = accept_res else {
                            break;
                        };
                        while tunnels.try_join_next().is_some() {}
                        if tunnels.len() >= PROXY_MAX_CONCURRENT_TUNNELS {
                            drop(client);
                            continue;
                        }
                        tunnels.spawn(handle_proxy_client(client, deadline));
                    }
                }
            }
            drop(listener);
            tunnels.abort_all();
            while tunnels.join_next().await.is_some() {}
        });

        Ok(Self {
            port,
            shutdown_tx,
            accept_task: Some(accept_task),
        })
    }

    const fn port(&self) -> u16 {
        self.port
    }

    async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(mut task) = self.accept_task.take()
            && time::timeout(Duration::from_millis(200), &mut task)
                .await
                .is_err()
        {
            task.abort();
        }
    }
}

impl Drop for ConnectGuardProxy {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
    }
}

#[cfg(windows)]
mod process_guard {
    use super::*;
    use std::{
        io,
        mem::{size_of, zeroed},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
    };

    pub(super) struct ProcessTreeGuard {
        job: Option<OwnedHandle>,
    }

    fn create_kill_on_close_job() -> Option<OwnedHandle> {
        // SAFETY: Unnamed job object owned immediately by OwnedHandle; limits buffer is fully initialized.
        unsafe {
            let raw = CreateJobObjectW(ptr::null(), ptr::null());
            if raw.is_null() {
                return None;
            }
            let job = OwnedHandle::from_raw_handle(raw);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast::<std::ffi::c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return None;
            }
            Some(job)
        }
    }

    fn resume_process_main_thread(pid: u32) -> io::Result<()> {
        // SAFETY: Toolhelp snapshot handle is closed via OwnedHandle and thread handle via CloseHandle.
        unsafe {
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let snapshot = OwnedHandle::from_raw_handle(raw);
            let mut entry: THREADENTRY32 = zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut ok = Thread32First(snapshot.as_raw_handle(), &mut entry);
            while ok != 0 {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if thread.is_null() {
                        return Err(io::Error::last_os_error());
                    }
                    let resumed = ResumeThread(thread);
                    let err = io::Error::last_os_error();
                    CloseHandle(thread);
                    return if resumed == u32::MAX {
                        Err(err)
                    } else {
                        Ok(())
                    };
                }
                ok = Thread32Next(snapshot.as_raw_handle(), &mut entry);
            }
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "未找到待恢复的浏览器主线程",
            ))
        }
    }

    pub(super) fn spawn_guarded(cmd: &mut Command) -> Result<(Child, ProcessTreeGuard)> {
        let job = create_kill_on_close_job();
        if job.is_some() {
            cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        } else {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().context("启动无头浏览器进程失败")?;
        if let Some(job_handle) = job {
            let assigned = child.raw_handle().is_some_and(|proc_handle| {
                // SAFETY: Both job handle and child process handle are live.
                unsafe { AssignProcessToJobObject(job_handle.as_raw_handle(), proc_handle) != 0 }
            });
            if let Some(pid) = child.id()
                && let Err(err) = resume_process_main_thread(pid)
            {
                let _ = child.start_kill();
                return Err(err).context("恢复无头浏览器主线程失败");
            }
            Ok((
                child,
                ProcessTreeGuard {
                    job: assigned.then_some(job_handle),
                },
            ))
        } else {
            Ok((child, ProcessTreeGuard { job: None }))
        }
    }

    impl ProcessTreeGuard {
        pub(super) fn terminate(&mut self) {
            if let Some(job) = self.job.take() {
                // SAFETY: Job handle is valid and exclusively owned by this guard.
                unsafe {
                    let _ = TerminateJobObject(job.as_raw_handle(), 1);
                }
                drop(job);
            }
        }
    }

    impl Drop for ProcessTreeGuard {
        fn drop(&mut self) {
            self.terminate();
        }
    }
}

#[cfg(unix)]
mod process_guard {
    use super::*;

    pub(super) struct ProcessTreeGuard {
        pgid: Option<i32>,
    }

    pub(super) fn spawn_guarded(cmd: &mut Command) -> Result<(Child, ProcessTreeGuard)> {
        cmd.process_group(0);
        let child = cmd.spawn().context("启动无头浏览器进程失败")?;
        let pgid = child.id().and_then(|pid| i32::try_from(pid).ok());
        Ok((child, ProcessTreeGuard { pgid }))
    }

    impl ProcessTreeGuard {
        pub(super) fn terminate(&mut self) {
            if let Some(pgid) = self.pgid.take()
                && pgid > 1
            {
                // SAFETY: The spawned child leads a dedicated process group created via process_group(0).
                unsafe {
                    let _ = libc::kill(-pgid, libc::SIGKILL);
                }
            }
        }
    }

    impl Drop for ProcessTreeGuard {
        fn drop(&mut self) {
            self.terminate();
        }
    }
}

struct HeadlessBrowser {
    child: Option<Child>,
    tree: process_guard::ProcessTreeGuard,
    stderr_drain: Option<JoinHandle<()>>,
    proxy: Option<ConnectGuardProxy>,
    user_data_dir: Option<tempfile::TempDir>,
}

impl HeadlessBrowser {
    async fn spawn(
        browser_path: &Path,
        viewport: CanvasRenderViewport,
        deadline: Instant,
    ) -> Result<(Self, String)> {
        let user_data_dir = tempfile::Builder::new()
            .prefix("avaloon-canvas-cdp-")
            .tempdir()
            .context("创建无头浏览器临时目录失败")?;
        let proxy = ConnectGuardProxy::start(deadline).await?;
        let (width, height) = viewport.dimensions();

        let mut cmd = Command::new(browser_path);
        cmd.arg("--headless=new")
            .arg("--remote-debugging-port=0")
            .arg("--remote-debugging-address=127.0.0.1")
            .arg(format!("--proxy-server=http://127.0.0.1:{}", proxy.port()))
            .arg("--proxy-bypass-list=<-loopback>")
            .arg("--disable-quic")
            .arg(format!("--user-data-dir={}", user_data_dir.path().display()))
            .arg(format!("--window-size={width},{height}"))
            .arg("--disable-gpu")
            .arg("--disable-extensions")
            .arg("--disable-background-networking")
            .arg("--disable-sync")
            .arg("--disable-default-apps")
            .arg("--disable-component-update")
            .arg("--disable-translate")
            .arg("--disable-features=Translate,BackForwardCache,AcceptCHFrame,MediaRouter,OptimizationHints")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--metrics-recording-only")
            .arg("--mute-audio")
            .arg("--hide-scrollbars")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let (mut child, tree) = process_guard::spawn_guarded(&mut cmd)?;
        let stderr = child.stderr.take().context("无法捕获无头浏览器 stderr")?;
        let dir_path = user_data_dir.path().to_path_buf();

        let mut browser = Self {
            child: Some(child),
            tree,
            stderr_drain: None,
            proxy: Some(proxy),
            user_data_dir: Some(user_data_dir),
        };

        let start_deadline = (Instant::now() + BROWSER_START_MAX_WAIT).min(deadline);
        let (ws_url, reader) = match discover_devtools_ws_url(stderr, &dir_path, start_deadline).await {
            Ok(found) => found,
            Err(err) => {
                browser.shutdown().await;
                return Err(err);
            }
        };

        browser.stderr_drain = Some(tokio::spawn(async move {
            let mut lines = reader.lines();
            while let Ok(Some(_)) = lines.next_line().await {}
        }));

        Ok((browser, ws_url))
    }

    async fn shutdown(mut self) {
        if let Some(drain) = self.stderr_drain.take() {
            drain.abort();
        }
        self.tree.terminate();
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = time::timeout(Duration::from_millis(300), child.wait()).await;
        }
        if let Some(proxy) = self.proxy.take() {
            proxy.shutdown().await;
        }
        if let Some(dir) = self.user_data_dir.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let path = dir.path().to_path_buf();
                if dir.close().is_err() {
                    for _ in 0..3 {
                        std::thread::sleep(Duration::from_millis(30));
                        if fs::remove_dir_all(&path).is_ok() || !path.exists() {
                            break;
                        }
                    }
                }
            })
            .await;
        }
    }
}

impl Drop for HeadlessBrowser {
    fn drop(&mut self) {
        if let Some(drain) = self.stderr_drain.take() {
            drain.abort();
        }
        self.tree.terminate();
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        drop(self.proxy.take());
        drop(self.user_data_dir.take());
    }
}

fn parse_devtools_ws_from_line(line: &str) -> Option<String> {
    let idx = line.find("DevTools listening on ")?;
    let candidate = line[idx + "DevTools listening on ".len()..].trim();
    is_valid_local_devtools_ws(candidate).then(|| candidate.to_owned())
}

fn read_devtools_active_port(dir: &Path) -> Option<String> {
    let content = fs::read_to_string(dir.join("DevToolsActivePort")).ok()?;
    let mut lines = content.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    let path = lines.next()?;
    if !path.starts_with('/') {
        return None;
    }
    let candidate = format!("ws://127.0.0.1:{port}{path}");
    is_valid_local_devtools_ws(&candidate).then_some(candidate)
}

async fn read_devtools_active_port_async(dir: &Path) -> Option<String> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || read_devtools_active_port(&dir))
        .await
        .ok()
        .flatten()
}

fn is_valid_local_devtools_ws(candidate: &str) -> bool {
    let Ok(url) = Url::parse(candidate) else {
        return false;
    };
    if url.scheme() != "ws" {
        return false;
    }
    matches!(
        url.host(),
        Some(Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(
        url.host(),
        Some(Host::Ipv6(ip)) if ip.is_loopback()
    )
}

async fn discover_devtools_ws_url(
    stderr: tokio::process::ChildStderr,
    user_data_dir: &Path,
    deadline: Instant,
) -> Result<(String, BufReader<tokio::process::ChildStderr>)> {
    let mut reader = BufReader::new(stderr);
    let mut line_buf = String::new();
    let mut recent_err = String::new();
    let mut poll = time::interval(Duration::from_millis(50));
    poll.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
        let now_inst = Instant::now();
        if now_inst >= deadline {
            let detail = recent_err.trim();
            if detail.is_empty() {
                bail!("等待无头浏览器 DevTools 端口就绪超时");
            }
            bail!("等待无头浏览器 DevTools 端口就绪超时 ({detail})");
        }
        let remaining = deadline.saturating_duration_since(now_inst);

        tokio::select! {
            read_res = time::timeout(remaining, reader.read_line(&mut line_buf)) => {
                match read_res {
                    Ok(Ok(0)) => {
                        if let Some(ws) = read_devtools_active_port_async(user_data_dir).await {
                            return Ok((ws, reader));
                        }
                        let detail = recent_err.trim();
                        if detail.is_empty() {
                            bail!("无头浏览器意外退出且未输出 DevTools 地址");
                        }
                        bail!("无头浏览器启动失败: {detail}");
                    }
                    Ok(Ok(_)) => {
                        if let Some(ws) = parse_devtools_ws_from_line(&line_buf) {
                            return Ok((ws, reader));
                        }
                        if recent_err.len() < 1_024 {
                            let trimmed = line_buf.trim();
                            if !trimmed.is_empty() {
                                if !recent_err.is_empty() {
                                    recent_err.push_str(" | ");
                                }
                                recent_err.push_str(&truncate_chars(trimmed, 200));
                            }
                        }
                        line_buf.clear();
                    }
                    Ok(Err(err)) => {
                        bail!("读取无头浏览器日志失败: {err}");
                    }
                    Err(_) => {
                        if let Some(ws) = read_devtools_active_port_async(user_data_dir).await {
                            return Ok((ws, reader));
                        }
                        bail!("等待无头浏览器 DevTools 端口就绪超时");
                    }
                }
            }
            _ = poll.tick() => {
                if let Some(ws) = read_devtools_active_port_async(user_data_dir).await {
                    return Ok((ws, reader));
                }
            }
        }
    }
}

struct PageTelemetry {
    primary_target_id: Option<String>,
    primary_session_id: Option<String>,
    blocked_sessions: HashSet<String>,
    interactive: bool,
    bridge_ready: bool,
    load_fired: bool,
    fatal_runtime_error: bool,
    disconnected: bool,
    runtime_errors: Vec<String>,
    failed_resources: u32,
    counted_failed_requests: HashSet<String>,
    bridge_events: Vec<CanvasBridgeEvent>,
    simulated_ui_state: Option<Value>,
    simulated_ui_state_mutated: bool,
}

impl PageTelemetry {
    fn new(interactive: bool, initial_ui_state: Option<Value>) -> Self {
        Self {
            primary_target_id: None,
            primary_session_id: None,
            blocked_sessions: HashSet::new(),
            interactive,
            bridge_ready: false,
            load_fired: false,
            fatal_runtime_error: false,
            disconnected: false,
            runtime_errors: Vec::new(),
            failed_resources: 0,
            counted_failed_requests: HashSet::new(),
            bridge_events: Vec::new(),
            simulated_ui_state: initial_ui_state,
            simulated_ui_state_mutated: false,
        }
    }

    fn is_primary_session(&self, session_id: Option<&str>) -> bool {
        matches!(
            (self.primary_session_id.as_deref(), session_id),
            (Some(primary), Some(sid)) if primary == sid
        )
    }

    fn is_blocked_session(&self, session_id: Option<&str>) -> bool {
        session_id.is_some_and(|sid| self.blocked_sessions.contains(sid))
    }

    fn push_runtime_error(&mut self, raw: &str, fatal: bool) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if fatal {
            self.fatal_runtime_error = true;
        }
        let clipped = truncate_chars(trimmed, MAX_RUNTIME_ERROR_CHARS);
        if self.runtime_errors.len() < MAX_RUNTIME_ERRORS
            && !self.runtime_errors.iter().any(|existing| existing == &clipped)
        {
            self.runtime_errors.push(clipped);
        }
    }

    fn record_failed_request(&mut self, key: Option<&str>) {
        if let Some(id) = key.filter(|s| !s.is_empty()) {
            if !self.counted_failed_requests.insert(id.to_owned()) {
                return;
            }
        }
        self.failed_resources = self.failed_resources.saturating_add(1);
    }

    fn push_bridge_event(&mut self, kind: &str, detail: &str) {
        if !self.interactive || self.bridge_events.len() >= MAX_BRIDGE_EVENTS {
            return;
        }
        self.bridge_events.push(CanvasBridgeEvent {
            kind: kind.to_owned(),
            detail: truncate_chars(detail.trim(), MAX_BRIDGE_EVENT_DETAIL_CHARS),
        });
    }
}

struct PendingCdpCall {
    session_id: Option<String>,
    tx: oneshot::Sender<Result<Value>>,
}

#[derive(Default)]
struct CdpPendingState {
    disconnected: bool,
    detached_sessions: HashSet<String>,
    calls: HashMap<u64, PendingCdpCall>,
}

impl CdpPendingState {
    fn fail_session(&mut self, session_id: &str, reason: &str) {
        self.detached_sessions.insert(session_id.to_owned());
        let failed_ids: Vec<u64> = self
            .calls
            .iter()
            .filter_map(|(&id, call)| {
                (call.session_id.as_deref() == Some(session_id)).then_some(id)
            })
            .collect();
        for id in failed_ids {
            if let Some(call) = self.calls.remove(&id) {
                let _ = call.tx.send(Err(anyhow!("{reason}")));
            }
        }
    }

    fn fail_all_disconnected(&mut self) {
        self.disconnected = true;
        for (_, call) in self.calls.drain() {
            let _ = call.tx.send(Err(anyhow!("CDP WebSocket 连接已断开")));
        }
    }
}

struct CdpClient {
    outbound_tx: mpsc::UnboundedSender<Message>,
    pending: Arc<Mutex<CdpPendingState>>,
    next_id: Arc<AtomicU64>,
    telemetry: Arc<Mutex<PageTelemetry>>,
    notify_rx: watch::Receiver<u64>,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
}

impl CdpClient {
    async fn connect(
        ws_url: &str,
        sandbox_html_base64: String,
        interactive: bool,
        initial_ui_state: Option<Value>,
        deadline: Instant,
    ) -> Result<Self> {
        let limits = WebSocketConfig::default()
            .max_frame_size(Some(CDP_MAX_WS_MESSAGE_BYTES))
            .max_message_size(Some(CDP_MAX_WS_MESSAGE_BYTES));
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "连接无头浏览器 CDP 超时");

        let (ws_stream, _) = time::timeout(
            remaining,
            connect_async_with_config(ws_url, Some(limits), true),
        )
        .await
        .context("连接无头浏览器 CDP 超时")?
        .context("连接无头浏览器 CDP WebSocket 失败")?;

        let (mut ws_sink, mut ws_stream) = ws_stream.split();
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<Message>();
        let pending = Arc::new(Mutex::new(CdpPendingState::default()));
        let next_id = Arc::new(AtomicU64::new(1));
        let telemetry = Arc::new(Mutex::new(PageTelemetry::new(interactive, initial_ui_state)));
        let (notify_tx, notify_rx) = watch::channel(0u64);

        let writer_task = tokio::spawn(async move {
            while let Some(msg) = outbound_rx.recv().await {
                if ws_sink.send(msg).await.is_err() {
                    break;
                }
            }
        });

        let reader_tx = outbound_tx.clone();
        let reader_pending = Arc::clone(&pending);
        let reader_next_id = Arc::clone(&next_id);
        let reader_telemetry = Arc::clone(&telemetry);
        let html_b64 = Arc::new(sandbox_html_base64);

        let reader_task = tokio::spawn(async move {
            while let Some(frame) = ws_stream.next().await {
                match frame {
                    Ok(Message::Text(text)) => {
                        let Ok(mut val) = serde_json::from_str::<Value>(text.as_str()) else {
                            continue;
                        };
                        if let Some(id) = val.get("id").and_then(Value::as_u64) {
                            let sender = reader_pending
                                .lock()
                                .expect("cdp pending lock poisoned")
                                .calls
                                .remove(&id)
                                .map(|call| call.tx);
                            if let Some(tx) = sender {
                                let reply = if let Some(err) = val.get("error") {
                                    let msg = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("CDP 命令执行失败");
                                    Err(anyhow!("{msg}"))
                                } else {
                                    Ok(val.get_mut("result").map(Value::take).unwrap_or(Value::Null))
                                };
                                let _ = tx.send(reply);
                            }
                            continue;
                        }
                        if let Some(method) = val.get("method").and_then(Value::as_str) {
                            let params = val.get("params").unwrap_or(&Value::Null);
                            let session_id = val.get("sessionId").and_then(Value::as_str);
                            handle_cdp_event(
                                method,
                                params,
                                session_id,
                                &html_b64,
                                &reader_next_id,
                                &reader_tx,
                                &reader_pending,
                                &reader_telemetry,
                                &notify_tx,
                            );
                        }
                    }
                    Ok(Message::Ping(payload)) => {
                        let _ = reader_tx.send(Message::Pong(payload));
                    }
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
            reader_telemetry
                .lock()
                .expect("telemetry lock poisoned")
                .disconnected = true;
            reader_pending
                .lock()
                .expect("cdp pending lock poisoned")
                .fail_all_disconnected();
            notify_tx.send_modify(|seq| *seq = seq.wrapping_add(1));
        });

        Ok(Self {
            outbound_tx,
            pending,
            next_id,
            telemetry,
            notify_rx,
            reader_task,
            writer_task,
        })
    }

    fn set_primary_target_id(&self, target_id: &str) {
        let mut guard = self.telemetry.lock().expect("telemetry lock poisoned");
        guard.primary_target_id = Some(target_id.to_owned());
        guard.primary_session_id = None;
    }

    fn set_primary_target(&self, target_id: &str, session_id: &str) {
        let mut guard = self.telemetry.lock().expect("telemetry lock poisoned");
        guard.primary_target_id = Some(target_id.to_owned());
        guard.primary_session_id = Some(session_id.to_owned());
        guard.blocked_sessions.remove(session_id);
    }

    async fn call(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Value> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "CDP 命令 {method} 超时");

        let (id, rx) = send_cdp_command_with_reply(
            &self.next_id,
            &self.outbound_tx,
            &self.pending,
            session_id,
            method,
            params,
        )?;

        match time::timeout(remaining, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => bail!("CDP 命令 {method} 响应通道关闭"),
            Err(_) => {
                self.pending
                    .lock()
                    .expect("cdp pending lock poisoned")
                    .calls
                    .remove(&id);
                bail!("CDP 命令 {method} 超时");
            }
        }
    }
}

impl Drop for CdpClient {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
        if let Ok(mut state) = self.pending.lock() {
            state.calls.clear();
        }
    }
}

fn signal_telemetry(notify_tx: &watch::Sender<u64>) {
    notify_tx.send_modify(|seq| *seq = seq.wrapping_add(1));
}

fn build_cdp_command_message(
    id: u64,
    session_id: Option<&str>,
    method: &str,
    params: Value,
) -> Message {
    let mut payload = json!({
        "id": id,
        "method": method,
        "params": params,
    });
    if let Some(sid) = session_id {
        payload["sessionId"] = Value::String(sid.to_owned());
    }
    Message::Text(payload.to_string().into())
}

fn send_cdp_command_fire_and_forget(
    next_id: &AtomicU64,
    outbound_tx: &mpsc::UnboundedSender<Message>,
    session_id: Option<&str>,
    method: &str,
    params: Value,
) {
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let _ = outbound_tx.send(build_cdp_command_message(id, session_id, method, params));
}

fn send_cdp_command_with_reply(
    next_id: &AtomicU64,
    outbound_tx: &mpsc::UnboundedSender<Message>,
    pending: &Mutex<CdpPendingState>,
    session_id: Option<&str>,
    method: &str,
    params: Value,
) -> Result<(u64, oneshot::Receiver<Result<Value>>)> {
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    {
        let mut state = pending.lock().expect("cdp pending lock poisoned");
        if state.disconnected {
            bail!("CDP WebSocket 连接已断开");
        }
        if let Some(sid) = session_id
            && state.detached_sessions.contains(sid)
        {
            bail!("CDP 目标会话已断开");
        }
        state.calls.insert(
            id,
            PendingCdpCall {
                session_id: session_id.map(str::to_owned),
                tx,
            },
        );
    }
    if outbound_tx
        .send(build_cdp_command_message(id, session_id, method, params))
        .is_err()
    {
        pending
            .lock()
            .expect("cdp pending lock poisoned")
            .calls
            .remove(&id);
        bail!("CDP WebSocket 发送通道已关闭");
    }
    Ok((id, rx))
}

enum PrimaryAttachDisposition {
    PrimarySession,
    DuplicatePrimarySession,
    OtherTarget,
}

#[allow(clippy::too_many_arguments)]
fn handle_cdp_event(
    method: &str,
    params: &Value,
    session_id: Option<&str>,
    sandbox_html_b64: &str,
    next_id: &Arc<AtomicU64>,
    outbound_tx: &mpsc::UnboundedSender<Message>,
    pending: &Arc<Mutex<CdpPendingState>>,
    telemetry: &Mutex<PageTelemetry>,
    notify_tx: &watch::Sender<u64>,
) {
    match method {
        "Target.attachedToTarget" => {
            let Some(attached_sid) = params.get("sessionId").and_then(Value::as_str) else {
                return;
            };
            let target_info = params.get("targetInfo");
            let target_id = target_info
                .and_then(|t| t.get("targetId"))
                .and_then(Value::as_str);
            let target_type = target_info
                .and_then(|t| t.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let waiting_for_debugger = params
                .get("waitingForDebugger")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let disposition = {
                let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                if guard.primary_session_id.as_deref() == Some(attached_sid) {
                    PrimaryAttachDisposition::PrimarySession
                } else if target_id.is_some() && guard.primary_target_id.as_deref() == target_id {
                    if guard.primary_session_id.is_none() {
                        // Chromium emits Target.attachedToTarget before the Target.attachToTarget
                        // reply; record the first session for our primary target instead of
                        // treating it as a popup or duplicate attachment.
                        guard.primary_session_id = Some(attached_sid.to_owned());
                        PrimaryAttachDisposition::PrimarySession
                    } else {
                        PrimaryAttachDisposition::DuplicatePrimarySession
                    }
                } else {
                    PrimaryAttachDisposition::OtherTarget
                }
            };

            match disposition {
                PrimaryAttachDisposition::PrimarySession => {
                    if waiting_for_debugger {
                        send_cdp_command_fire_and_forget(
                            next_id,
                            outbound_tx,
                            Some(attached_sid),
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                        );
                    }
                    return;
                }
                PrimaryAttachDisposition::DuplicatePrimarySession => {
                    if waiting_for_debugger {
                        send_cdp_command_fire_and_forget(
                            next_id,
                            outbound_tx,
                            Some(attached_sid),
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                        );
                    }
                    send_cdp_command_fire_and_forget(
                        next_id,
                        outbound_tx,
                        None,
                        "Target.detachFromTarget",
                        json!({ "sessionId": attached_sid }),
                    );
                    return;
                }
                PrimaryAttachDisposition::OtherTarget => {}
            }

            if target_type == "page" {
                telemetry
                    .lock()
                    .expect("telemetry lock poisoned")
                    .blocked_sessions
                    .insert(attached_sid.to_owned());
                send_cdp_command_fire_and_forget(
                    next_id,
                    outbound_tx,
                    Some(attached_sid),
                    "Fetch.enable",
                    json!({
                        "patterns": [{ "urlPattern": "*", "requestStage": "Request" }]
                    }),
                );
                if let Some(tid) = target_id {
                    send_cdp_command_fire_and_forget(
                        next_id,
                        outbound_tx,
                        None,
                        "Target.closeTarget",
                        json!({ "targetId": tid }),
                    );
                }
                return;
            }

            if let Ok((fetch_cmd_id, fetch_rx)) = send_cdp_command_with_reply(
                next_id,
                outbound_tx,
                pending,
                Some(attached_sid),
                "Fetch.enable",
                json!({
                    "patterns": [{ "urlPattern": "*", "requestStage": "Request" }]
                }),
            ) {
                let sid_owned = attached_sid.to_owned();
                let next_id = Arc::clone(next_id);
                let outbound_tx = outbound_tx.clone();
                let pending = Arc::clone(pending);
                tokio::spawn(async move {
                    let fetch_ok = match time::timeout(Duration::from_secs(2), fetch_rx).await {
                        Ok(Ok(Ok(_))) => true,
                        Ok(Ok(Err(_))) | Ok(Err(_)) => false,
                        Err(_) => {
                            if let Ok(mut state) = pending.lock() {
                                state.calls.remove(&fetch_cmd_id);
                            }
                            false
                        }
                    };
                    if !fetch_ok {
                        return;
                    }
                    if let Ok((auto_id, auto_rx)) = send_cdp_command_with_reply(
                        &next_id,
                        &outbound_tx,
                        &pending,
                        Some(&sid_owned),
                        "Target.setAutoAttach",
                        json!({
                            "autoAttach": true,
                            "waitForDebuggerOnStart": true,
                            "flatten": true,
                        }),
                    ) && time::timeout(Duration::from_millis(500), auto_rx)
                        .await
                        .is_err()
                        && let Ok(mut state) = pending.lock()
                    {
                        state.calls.remove(&auto_id);
                    }
                    if waiting_for_debugger {
                        send_cdp_command_fire_and_forget(
                            &next_id,
                            &outbound_tx,
                            Some(&sid_owned),
                            "Runtime.runIfWaitingForDebugger",
                            json!({}),
                        );
                    }
                });
            }
        }
        "Target.detachedFromTarget" => {
            if let Some(detached_sid) = params.get("sessionId").and_then(Value::as_str) {
                let is_primary = {
                    let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                    guard.blocked_sessions.remove(detached_sid);
                    let primary = guard.is_primary_session(Some(detached_sid));
                    if primary {
                        guard.disconnected = true;
                    }
                    primary
                };
                pending
                    .lock()
                    .expect("cdp pending lock poisoned")
                    .fail_session(detached_sid, "CDP 目标会话已断开");
                if is_primary {
                    signal_telemetry(notify_tx);
                }
            }
        }
        "Inspector.detached" => {
            if let Some(detached_sid) = session_id {
                let reason = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let err_msg = match reason {
                    Some(r) => format!("CDP 目标会话已断开 ({r})"),
                    None => "CDP 目标会话已断开".to_owned(),
                };
                let is_primary = {
                    let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                    guard.blocked_sessions.remove(detached_sid);
                    let primary = guard.is_primary_session(Some(detached_sid));
                    if primary {
                        guard.disconnected = true;
                    }
                    primary
                };
                pending
                    .lock()
                    .expect("cdp pending lock poisoned")
                    .fail_session(detached_sid, &err_msg);
                if is_primary {
                    signal_telemetry(notify_tx);
                }
            }
        }
        "Fetch.requestPaused" => {
            let Some(request_id) = params.get("requestId").and_then(Value::as_str) else {
                return;
            };
            let url = params
                .get("request")
                .and_then(|r| r.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let resource_type = params.get("resourceType").and_then(Value::as_str);
            let network_id = params.get("networkId").and_then(Value::as_str);

            let (is_primary_session, is_blocked_session) = {
                let guard = telemetry.lock().expect("telemetry lock poisoned");
                (
                    guard.is_primary_session(session_id),
                    guard.is_blocked_session(session_id),
                )
            };

            let (cmd_method, cmd_params) = if is_blocked_session {
                (
                    "Fetch.failRequest",
                    json!({
                        "requestId": request_id,
                        "errorReason": "BlockedByClient",
                    }),
                )
            } else {
                match classify_cdp_fetch_request(url, resource_type, is_primary_session) {
                    FetchDecision::FulfillSandboxHtml => (
                        "Fetch.fulfillRequest",
                        json!({
                            "requestId": request_id,
                            "responseCode": 200,
                            "responseHeaders": [
                                { "name": "Content-Type", "value": "text/html; charset=utf-8" },
                                { "name": "Cache-Control", "value": "no-store" }
                            ],
                            "body": sandbox_html_b64,
                        }),
                    ),
                    FetchDecision::FulfillEmptyNoContent => (
                        "Fetch.fulfillRequest",
                        json!({
                            "requestId": request_id,
                            "responseCode": 204,
                            "responseHeaders": [],
                            "body": "",
                        }),
                    ),
                    FetchDecision::Continue => (
                        "Fetch.continueRequest",
                        json!({ "requestId": request_id }),
                    ),
                    FetchDecision::Block => {
                        let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                        if is_primary_session {
                            guard.record_failed_request(network_id.or(Some(request_id)));
                        } else {
                            let scoped = format!(
                                "{}:{}",
                                session_id.unwrap_or("child"),
                                network_id.unwrap_or(request_id)
                            );
                            guard.record_failed_request(Some(&scoped));
                        }
                        (
                            "Fetch.failRequest",
                            json!({
                                "requestId": request_id,
                                "errorReason": "BlockedByClient",
                            }),
                        )
                    }
                }
            };

            send_cdp_command_fire_and_forget(next_id, outbound_tx, session_id, cmd_method, cmd_params);
        }
        "Page.loadEventFired" => {
            {
                let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                if !guard.is_primary_session(session_id) {
                    return;
                }
                guard.load_fired = true;
            }
            signal_telemetry(notify_tx);
        }
        "Page.javascriptDialogOpening" => {
            let dialog_type = params
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("alert");
            let message = params
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            // Auto-close JS dialogs immediately to prevent hanging headless CDP evaluation.
            let accept = dialog_type == "alert";
            send_cdp_command_fire_and_forget(
                next_id,
                outbound_tx,
                session_id,
                "Page.handleJavaScriptDialog",
                json!({ "accept": accept }),
            );

            let detail = if message.is_empty() {
                format!("[{dialog_type}]")
            } else {
                format!("[{dialog_type}] {message}")
            };
            let mut guard = telemetry.lock().expect("telemetry lock poisoned");
            if guard.is_primary_session(session_id) {
                guard.push_bridge_event("dialog", &detail);
            }
        }
        "Runtime.bindingCalled" => {
            if !telemetry
                .lock()
                .expect("telemetry lock poisoned")
                .is_primary_session(session_id)
            {
                return;
            }
            if params.get("name").and_then(Value::as_str) != Some(BINDING_NAME) {
                return;
            }
            let Some(payload) = params.get("payload").and_then(Value::as_str) else {
                return;
            };
            let Some(msg) = parse_sandbox_post_message(payload) else {
                return;
            };
            match msg {
                avaloon_canvas::SandboxPostMessage::Ready
                | avaloon_canvas::SandboxPostMessage::MermaidSvg { .. } => {
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .bridge_ready = true;
                    signal_telemetry(notify_tx);
                }
                avaloon_canvas::SandboxPostMessage::RuntimeError { message, line, col } => {
                    let is_tailwind_warn = message.contains("Tailwind CSS CDN 脚本加载失败");
                    let formatted = match (line, col) {
                        (Some(l), Some(c)) => format!("{message} (L{l}:{c})"),
                        (Some(l), None) => format!("{message} (L{l})"),
                        _ => message,
                    };
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .push_runtime_error(&formatted, !is_tailwind_warn);
                    signal_telemetry(notify_tx);
                }
                avaloon_canvas::SandboxPostMessage::AvaloonStateSet { state, replace, .. } => {
                    let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                    if !guard.interactive {
                        return;
                    }
                    let replace_flag = replace.unwrap_or(false);
                    match merge_canvas_ui_state(guard.simulated_ui_state.as_ref(), &state, replace_flag) {
                        Ok(merged) => {
                            guard.simulated_ui_state = merged;
                            guard.simulated_ui_state_mutated = true;
                            let detail = if state.is_null() {
                                "cleared".to_owned()
                            } else {
                                let body = serde_json::to_string(&state).unwrap_or_default();
                                if replace_flag {
                                    format!("replace: {body}")
                                } else {
                                    body
                                }
                            };
                            guard.push_bridge_event("avaloon_state_set", &detail);
                        }
                        Err(err) => {
                            guard.push_bridge_event("avaloon_state_set", &format!("rejected: {err}"));
                        }
                    }
                }
                avaloon_canvas::SandboxPostMessage::AvaloonPrompt { text, mode, .. } => {
                    let detail = match mode {
                        Some(m) => format!("[{}] {}", m.as_str(), text.trim()),
                        None => text.trim().to_owned(),
                    };
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .push_bridge_event("avaloon_prompt", &detail);
                }
                avaloon_canvas::SandboxPostMessage::AvaloonAction {
                    action,
                    payload,
                    mode,
                    ..
                } => {
                    let mut detail = match mode {
                        Some(m) => format!("[{}] {action}", m.as_str()),
                        None => action,
                    };
                    if let Some(val) = payload
                        && let Ok(serialized) = serde_json::to_string(&val)
                    {
                        detail.push(' ');
                        detail.push_str(&serialized);
                    }
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .push_bridge_event("avaloon_action", &detail);
                }
                avaloon_canvas::SandboxPostMessage::AvaloonCopy { text, .. } => {
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .push_bridge_event("avaloon_copy", &text);
                }
                avaloon_canvas::SandboxPostMessage::AvaloonToast { message, tone } => {
                    let detail = match tone {
                        Some(t) => format!("[{}] {message}", t.as_str()),
                        None => message,
                    };
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .push_bridge_event("avaloon_toast", &detail);
                }
                avaloon_canvas::SandboxPostMessage::AvaloonFillDraft { text } => {
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .push_bridge_event("avaloon_fill_draft", &text);
                }
                avaloon_canvas::SandboxPostMessage::LinkClick { href } => {
                    telemetry
                        .lock()
                        .expect("telemetry lock poisoned")
                        .push_bridge_event("link_click", &href);
                }
                _ => {}
            }
        }
        "Runtime.exceptionThrown" => {
            let details = params.get("exceptionDetails");
            let text = details
                .and_then(|d| {
                    d.get("exception")
                        .and_then(|e| e.get("description").or_else(|| e.get("value")))
                        .and_then(Value::as_str)
                        .or_else(|| d.get("text").and_then(Value::as_str))
                })
                .unwrap_or("Uncaught exception");
            {
                let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                if !guard.is_primary_session(session_id) {
                    return;
                }
                guard.push_runtime_error(text, true);
            }
            signal_telemetry(notify_tx);
        }
        "Runtime.consoleAPICalled" => {
            if params.get("type").and_then(Value::as_str) != Some("error") {
                return;
            }
            let joined = params
                .get("args")
                .and_then(Value::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(|a| {
                            a.get("value")
                                .and_then(Value::as_str)
                                .or_else(|| a.get("description").and_then(Value::as_str))
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            if !joined.trim().is_empty() {
                let mut guard = telemetry.lock().expect("telemetry lock poisoned");
                if guard.is_primary_session(session_id) {
                    guard.push_runtime_error(&joined, false);
                }
            }
        }
        "Network.loadingFailed" => {
            let canceled = params
                .get("canceled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if canceled {
                return;
            }
            let req_id = params.get("requestId").and_then(Value::as_str);
            let mut guard = telemetry.lock().expect("telemetry lock poisoned");
            if guard.is_primary_session(session_id) {
                guard.record_failed_request(req_id);
            }
        }
        _ => {}
    }
}

fn build_preload_monitor_script(
    context: &CanvasBridgeContext,
    ui_state: Option<&Value>,
    interactive: bool,
) -> String {
    let expected_origin = CANVAS_SANDBOX_ORIGIN.trim_end_matches('/');
    let expected_origin_json =
        serde_json::to_string(expected_origin).unwrap_or_else(|_| "\"\"".to_owned());
    let context_msg = format_bridge_context_message(context);
    let state_msg = format_bridge_state_sync_message(ui_state);
    let context_json = serde_json::to_string(&context_msg).unwrap_or_else(|_| "\"\"".to_owned());
    let state_json = serde_json::to_string(&state_msg).unwrap_or_else(|_| "\"\"".to_owned());
    let initial_sim_state_json = match ui_state {
        Some(val) if val.is_object() => {
            serde_json::to_string(val).unwrap_or_else(|_| "null".to_owned())
        }
        _ => "null".to_owned(),
    };

    let bridge_handler_js = if interactive {
        format!(
            r#"var simState={initial_sim_state_json};
var STATE_MAX={CANVAS_UI_STATE_MAX_BYTES};
var te=typeof TextEncoder==='function'?new TextEncoder():null;
function utf8Bytes(s){{
  if(te)return te.encode(s).length;
  var n=0;
  for(var i=0;i<s.length;i++){{
    var c=s.charCodeAt(i);
    if(c<128)n+=1;
    else if(c<2048)n+=2;
    else if(c>=0xd800&&c<=0xdbff&&i+1<s.length){{
      var nx=s.charCodeAt(i+1);
      if(nx>=0xdc00&&nx<=0xdfff){{i++;n+=4;}}else n+=3;
    }}else n+=3;
  }}
  return n;
}}
function isPlainObj(v){{return !!v&&typeof v==='object'&&!Array.isArray(v)&&Object.prototype.toString.call(v)==='[object Object]';}}
function sendAck(obj){{
  var ack=JSON.stringify(obj);
  setTimeout(function(){{try{{window.dispatchEvent(new MessageEvent('message',{{data:ack}}));}}catch(_){{}}}},0);
}}
function handleBridgeCall(raw){{
  try{{
    var parsed=JSON.parse(raw);
    if(!parsed||typeof parsed!=='object')return;
    var reqId=typeof parsed.requestId==='string'?parsed.requestId.trim():'';
    if(!reqId)return;
    var t=parsed.type;
    if(t==='avaloon_state_set'){{
      if(parsed.state===null){{
        simState=null;
        sendAck({{type:'avaloon_bridge_ack',requestId:reqId,ok:true,status:'saved',state:null}});
        return;
      }}
      if(!isPlainObj(parsed.state)){{
        sendAck({{type:'avaloon_bridge_ack',requestId:reqId,ok:false,status:'rejected',reason:'画布状态必须为 JSON 对象或 null'}});
        return;
      }}
      var replace=parsed.replace===true;
      var next=replace?Object.assign({{}},parsed.state):Object.assign({{}},isPlainObj(simState)?simState:{{}},parsed.state);
      var nextJson=JSON.stringify(next);
      if(typeof nextJson!=='string'||utf8Bytes(nextJson)>STATE_MAX){{
        sendAck({{type:'avaloon_bridge_ack',requestId:reqId,ok:false,status:'rejected',reason:'画布状态超过 64 KiB 上限'}});
        return;
      }}
      simState=JSON.parse(nextJson);
      sendAck({{type:'avaloon_bridge_ack',requestId:reqId,ok:true,status:'saved',state:simState}});
      return;
    }}
    if(t==='avaloon_prompt'||t==='avaloon_action'){{
      sendAck({{type:'avaloon_bridge_ack',requestId:reqId,ok:true,status:'sent'}});
      return;
    }}
    if(t==='avaloon_copy'){{
      sendAck({{type:'avaloon_bridge_ack',requestId:reqId,ok:true,status:'copied'}});
      return;
    }}
  }}catch(_){{}}
}}"#
        )
    } else {
        r#"function handleBridgeCall(raw){
  try{
    var parsed=JSON.parse(raw);
    if(!parsed||typeof parsed!=='object'||typeof parsed.requestId!=='string')return;
    var t=parsed.type;
    if(t==='avaloon_prompt'||t==='avaloon_action'||t==='avaloon_copy'||t==='avaloon_state_set'){
      var ack=JSON.stringify({type:'avaloon_bridge_ack',requestId:parsed.requestId,ok:false,status:'rejected',reason:'离线只读渲染预览'});
      setTimeout(function(){try{window.dispatchEvent(new MessageEvent('message',{data:ack}));}catch(_){}},0);
    }
  }catch(_){}
}"#
        .to_owned()
    };

    format!(
        r#"(function(){{
var EXPECTED_ORIGIN={expected_origin_json};
function isAllowedOrigin(){{
  try{{
    return !!(window.location&&window.location.origin===EXPECTED_ORIGIN);
  }}catch(_){{
    return false;
  }}
}}
try{{
  Object.defineProperty(window,'open',{{
    value:function(){{return null;}},
    writable:false,
    configurable:false,
    enumerable:true
  }});
}}catch(_){{
  try{{window.open=function(){{return null;}};}}catch(_){{}}
}}
if(!isAllowedOrigin())return;
var INIT_CTX={context_json};
var INIT_STATE={state_json};
var synced=false;
var origAdd=window.addEventListener;
function dispatchInit(){{
  if(synced)return;
  if(!isAllowedOrigin()){{
    if(typeof origAdd==='function')window.addEventListener=origAdd;
    return;
  }}
  synced=true;
  if(typeof origAdd==='function')window.addEventListener=origAdd;
  try{{window.dispatchEvent(new MessageEvent('message',{{data:INIT_CTX}}));}}catch(_){{}}
  try{{window.dispatchEvent(new MessageEvent('message',{{data:INIT_STATE}}));}}catch(_){{}}
}}
{bridge_handler_js}
var nshApi=Object.freeze({{
  postMessage:function(payload){{
    if(!isAllowedOrigin())return;
    var str=typeof payload==='string'?payload:String(payload==null?'':payload);
    try{{
      if(typeof window.{BINDING_NAME}==='function')window.{BINDING_NAME}(str);
    }}catch(_){{}}
    handleBridgeCall(str);
  }}
}});
try{{
  Object.defineProperty(window,'nsh',{{value:nshApi,writable:false,configurable:false,enumerable:true}});
}}catch(_){{
  try{{window.nsh=nshApi;}}catch(_){{}}
}}
if(typeof origAdd==='function'){{
  window.addEventListener=function(type,listener,options){{
    var ret=origAdd.apply(this,arguments);
    if(!synced&&type==='message'&&window.avaloon){{
      dispatchInit();
    }}
    return ret;
  }};
}}
document.addEventListener('DOMContentLoaded',function(){{
  if(!synced)dispatchInit();
}},true);
}})();"#
    )
}

const SETTLE_FONTS_AND_FRAMES_JS: &str = r#"(function(){
return new Promise(function(resolve){
  var done=false;
  function finish(){if(!done){done=true;resolve(true);}}
  setTimeout(finish,1200);
  var fontsReady=(document.fonts&&document.fonts.ready)
    ? Promise.race([document.fonts.ready.catch(function(){}), new Promise(function(r){setTimeout(r,800);})])
    : Promise.resolve();
  fontsReady.then(function(){
    requestAnimationFrame(function(){
      requestAnimationFrame(function(){
        setTimeout(function(){
          requestAnimationFrame(finish);
        },100);
      });
    });
  });
});
})()"#;

const SETTLE_ACTION_FRAMES_JS: &str = r#"(function(){
return new Promise(function(resolve){
  var done=false;
  function finish(){if(!done){done=true;resolve(true);}}
  setTimeout(finish,250);
  requestAnimationFrame(function(){
    requestAnimationFrame(function(){
      setTimeout(function(){
        requestAnimationFrame(finish);
      },25);
    });
  });
});
})()"#;

macro_rules! interactive_refs_core_js {
    () => {
        r#"function clean(s){return String(s==null?'':s).replace(/\s+/g,' ').trim();}
function clip(s,n){s=clean(s);return s.length>n?s.slice(0,n):s;}
function isVisible(el){
  if(!el||!el.isConnected||!el.getBoundingClientRect)return false;
  var rect=el.getBoundingClientRect();
  if(rect.width<1||rect.height<1)return false;
  var selfSt=null;
  try{selfSt=window.getComputedStyle(el);}catch(_){}
  if(selfSt&&(selfSt.display==='none'||selfSt.visibility==='hidden'||selfSt.visibility==='collapse'||parseFloat(selfSt.opacity)===0))return false;
  var cur=el.parentElement;
  while(cur&&cur.nodeType===1){
    if(cur.hasAttribute&&cur.hasAttribute('inert'))return false;
    var st=null;
    try{st=window.getComputedStyle(cur);}catch(_){}
    if(st&&(st.display==='none'||parseFloat(st.opacity)===0))return false;
    cur=cur.parentElement;
  }
  return true;
}
function getControlLabel(el,tag){
  var label=el.getAttribute('aria-label')||'';
  if(!label){
    var labelledBy=el.getAttribute('aria-labelledby');
    if(labelledBy){
      var parts=[];
      var ids=labelledBy.trim().split(/\s+/);
      for(var i=0;i<ids.length;i++){
        var refEl=document.getElementById(ids[i]);
        if(refEl)parts.push(refEl.textContent||'');
      }
      label=parts.join(' ');
    }
  }
  if(!label)label=el.getAttribute('title')||el.getAttribute('placeholder')||'';
  if(!label&&el.id){
    try{
      var esc=(typeof CSS!=='undefined'&&CSS.escape)?CSS.escape(el.id):el.id.replace(/(["\\])/g,'\\$1');
      var lbl=document.querySelector('label[for="'+esc+'"]');
      if(lbl)label=lbl.textContent||'';
    }catch(_){}
  }
  if(!label&&(tag==='input'||tag==='select'||tag==='textarea')){
    try{
      var wrap=el.closest&&el.closest('label');
      if(wrap){
        var clone=wrap.cloneNode(true);
        var inner=clone.querySelectorAll('input,select,textarea');
        for(var j=0;j<inner.length;j++)inner[j].remove();
        label=clone.textContent||'';
      }
    }catch(_){}
  }
  if(!label){
    if(tag==='input'){
      var itype=(el.getAttribute('type')||'text').toLowerCase();
      if(itype==='button'||itype==='submit'||itype==='reset'){
        label=el.value||'';
      }else{
        label=el.getAttribute('name')||el.id||'';
      }
    }else if(tag==='select'||tag==='textarea'||el.isContentEditable){
      label=el.getAttribute('name')||el.id||'';
    }else{
      label=el.innerText||el.textContent||el.getAttribute('name')||'';
    }
  }
  return clip(label,48);
}
function getControlValueSummary(el,tag){
  if(tag==='input'){
    var itype=(el.getAttribute('type')||'text').toLowerCase();
    if(itype==='checkbox'||itype==='radio'||itype==='button'||itype==='submit'||itype==='reset'||itype==='image'||itype==='hidden')return '';
    var raw=String(el.value==null?'':el.value);
    if(!raw)return '';
    if(itype==='password')return '*'.repeat(Math.min(raw.length,8));
    return clip(raw,28);
  }
  if(tag==='textarea'){
    var traw=String(el.value==null?'':el.value);
    return traw?clip(traw,28):'';
  }
  if(tag==='select'){
    var opt=(el.selectedOptions&&el.selectedOptions[0])||(el.options&&el.selectedIndex>=0?el.options[el.selectedIndex]:null);
    if(opt){
      var ot=clean(opt.text||opt.value||'');
      return ot?clip(ot,28):'';
    }
    var sraw=String(el.value==null?'':el.value);
    return sraw?clip(sraw,28):'';
  }
  if(el.isContentEditable){
    var craw=clean(el.innerText||el.textContent||'');
    return craw?clip(craw,28):'';
  }
  return '';
}
function summarizeControl(el,refId){
  var tag=(el.tagName||'').toLowerCase();
  var role=el.getAttribute('role');
  var kind=role||tag;
  if(tag==='input'){
    var itype=(el.getAttribute('type')||'text').toLowerCase();
    kind='input['+itype+']';
  }
  var flags=[];
  if(el.disabled||el.getAttribute('aria-disabled')==='true')flags.push('disabled');
  if(el.getAttribute('aria-selected')==='true')flags.push('selected');
  if(el.getAttribute('aria-checked')==='true'||el.checked===true)flags.push('checked');
  if(el.getAttribute('aria-expanded')==='true')flags.push('expanded');
  var label=getControlLabel(el,tag);
  var val=getControlValueSummary(el,tag);
  var item=(refId?'['+refId+'] ':'')+kind+(flags.length?'['+flags.join(',')+']':'');
  if(label)item+=' "'+label+'"';
  if(val)item+=' val="'+val+'"';
  if(tag==='a'){
    var href=clip(el.getAttribute('href')||'',28);
    if(href)item+=' ('+href+')';
  }else if(tag==='select'&&el.options){
    item+=' ('+el.options.length+' options)';
  }
  return clip(item,120);
}
var INTERACTIVE_SELECTOR='button,a[href],input:not([type="hidden"]),select,textarea,summary,[role="button"],[role="tab"],[role="switch"],[role="checkbox"],[role="radio"],[role="menuitem"],[role="option"],[role="combobox"],[role="textbox"],[role="slider"],[contenteditable="true"],[contenteditable=""],[tabindex]:not([tabindex="-1"])';
function getDeepActiveElement(){
  var ae=document.activeElement;
  var depth=0;
  while(ae&&ae.shadowRoot&&ae.shadowRoot.activeElement&&depth<16){
    var inner=ae.shadowRoot.activeElement;
    if(inner===ae)break;
    ae=inner;
    depth++;
  }
  return ae||null;
}
function refreshRefs(withSummaries){
  var nodes=[];
  try{nodes=Array.prototype.slice.call(document.querySelectorAll(INTERACTIVE_SELECTOR));}catch(_){nodes=[];}
  var refs=Object.create(null);
  var list=[];
  var summaries=[];
  for(var i=0;i<nodes.length&&list.length<40;i++){
    var el=nodes[i];
    if(!isVisible(el))continue;
    var refId='e'+(list.length+1);
    refs[refId]=el;
    list.push({refId:refId,el:el});
    if(withSummaries)summaries.push(summarizeControl(el,refId));
  }
  window.__avaloonRefs=refs;
  return {refs:refs,list:list,summaries:summaries};
}"#
    };
}

macro_rules! locator_core_js {
    () => {
        concat!(
            interactive_refs_core_js!(),
            r#"
function findRefId(indexed,el){
  for(var i=0;i<indexed.list.length;i++){
    if(indexed.list[i].el===el)return indexed.list[i].refId;
  }
  return '';
}
function isFillableEl(el){
  var tag=(el.tagName||'').toLowerCase();
  if(tag==='textarea'||el.isContentEditable)return true;
  if(tag==='input'){
    var t=(el.getAttribute('type')||'text').toLowerCase();
    return t!=='checkbox'&&t!=='radio'&&t!=='button'&&t!=='submit'&&t!=='reset'&&t!=='image'&&t!=='file'&&t!=='hidden';
  }
  return el.getAttribute('role')==='textbox';
}
function elementTextCandidates(el){
  var tag=(el.tagName||'').toLowerCase();
  var out=[];
  var lbl=getControlLabel(el,tag);
  if(lbl)out.push(lbl);
  var al=el.getAttribute('aria-label');
  if(al)out.push(clean(al));
  var ph=el.getAttribute('placeholder');
  if(ph)out.push(clean(ph));
  var tt=el.getAttribute('title');
  if(tt)out.push(clean(tt));
  if(tag!=='select'&&tag!=='textarea'&&tag!=='input'){
    var it='';
    try{it=typeof el.innerText==='string'?el.innerText:(el.textContent||'');}catch(_){it=el.textContent||'';}
    it=clean(it);
    if(it)out.push(it);
  }
  return out;
}
function filterByText(els,needle){
  var exact=[];
  var sub=[];
  for(var i=0;i<els.length;i++){
    var el=els[i];
    var cands=elementTextCandidates(el);
    var isExact=false,isSub=false;
    for(var j=0;j<cands.length;j++){
      var low=cands[j].toLowerCase();
      if(low===needle){isExact=true;break;}
      if(low.indexOf(needle)>=0)isSub=true;
    }
    if(isExact)exact.push(el);
    else if(isSub)sub.push(el);
  }
  return exact.length?exact:sub;
}
function findGeneralTextMatches(needle){
  if(!document.body)return [];
  var words=needle.split(' ').filter(function(w){return w.length>0;});
  var all=[];
  try{all=Array.prototype.slice.call(document.body.querySelectorAll('*'));}catch(_){all=[];}
  var exact=[];
  var sub=[];
  for(var i=0;i<all.length;i++){
    var el=all[i];
    var tag=(el.tagName||'').toLowerCase();
    if(tag==='script'||tag==='style'||tag==='noscript'||tag==='template')continue;
    var tc=(el.textContent||'').toLowerCase();
    var okWords=true;
    for(var w=0;w<words.length;w++){
      if(tc.indexOf(words[w])<0){okWords=false;break;}
    }
    if(!okWords)continue;
    if(!isVisible(el))continue;
    var txt='';
    try{txt=typeof el.innerText==='string'?el.innerText:(el.textContent||'');}catch(_){txt=el.textContent||'';}
    var low=clean(txt).toLowerCase();
    if(low===needle)exact.push(el);
    else if(low.indexOf(needle)>=0)sub.push(el);
  }
  function keepDeepest(list){
    var out=[];
    for(var i=0;i<list.length;i++){
      if(i+1<list.length&&list[i].contains(list[i+1]))continue;
      out.push(list[i]);
    }
    return out;
  }
  var deepestExact=keepDeepest(exact);
  if(deepestExact.length)return deepestExact;
  var deepestSub=keepDeepest(sub);
  if(deepestSub.length)return deepestSub;
  if(isVisible(document.body)){
    var bodyTxt='';
    try{bodyTxt=typeof document.body.innerText==='string'?document.body.innerText:(document.body.textContent||'');}catch(_){bodyTxt=document.body.textContent||'';}
    if(clean(bodyTxt).toLowerCase().indexOf(needle)>=0)return [document.body];
  }
  return [];
}
function indexVisibleInteractive(visInter){
  var refs=Object.create(null);
  var list=[];
  var limit=Math.min(visInter.length,40);
  for(var i=0;i<limit;i++){
    var el=visInter[i];
    var refId='e'+(i+1);
    refs[refId]=el;
    list.push({refId:refId,el:el});
  }
  window.__avaloonRefs=refs;
  return {refs:refs,list:list,summaries:[]};
}
function locateElement(spec,mode){
  var nth=typeof spec.nth==='number'&&spec.nth>=0?Math.trunc(spec.nth):0;
  if(spec.ref){
    var indexed=refreshRefs(false);
    var refEl=indexed.refs[spec.ref];
    if(!refEl||!isVisible(refEl)){
      return {ok:false,error:'未找到可见元素 '+spec.ref+'（当前可见交互控件数: '+indexed.list.length+'）'};
    }
    return {ok:true,el:refEl,indexed:indexed,target:summarizeControl(refEl,spec.ref)};
  }
  if(spec.selector){
    var selNodes=[];
    try{
      selNodes=Array.prototype.slice.call(document.querySelectorAll(spec.selector));
    }catch(err){
      return {ok:false,error:'无效的 CSS 选择器: '+(err&&err.message?err.message:String(err))};
    }
    var visible=selNodes.filter(isVisible);
    if(spec.text){
      visible=filterByText(visible,clean(spec.text).toLowerCase());
    }
    if(nth>=visible.length){
      return {ok:false,error:'选择器 "'+clip(spec.selector,48)+'" 未匹配到第 '+(nth+1)+' 个可见元素（共匹配 '+visible.length+' 个）'};
    }
    var picked=visible[nth];
    var indexed=refreshRefs(false);
    return {ok:true,el:picked,indexed:indexed,target:summarizeControl(picked,findRefId(indexed,picked))};
  }
  if(spec.text){
    var needle=clean(spec.text).toLowerCase();
    var interNodes=[];
    try{interNodes=Array.prototype.slice.call(document.querySelectorAll(INTERACTIVE_SELECTOR));}catch(_){interNodes=[];}
    var visInter=interNodes.filter(isVisible);
    var matches=[];
    if(mode==='fill'){
      matches=filterByText(visInter.filter(isFillableEl),needle);
    }else if(mode==='select'){
      matches=filterByText(visInter.filter(function(el){return (el.tagName||'').toLowerCase()==='select';}),needle);
    }
    if(!matches.length){
      matches=filterByText(visInter,needle);
    }
    if(!matches.length){
      matches=findGeneralTextMatches(needle);
    }
    if(nth>=matches.length){
      return {ok:false,error:'未找到匹配文本 "'+clip(spec.text,40)+'" 的第 '+(nth+1)+' 个可见元素（共匹配 '+matches.length+' 个）'};
    }
    var found=matches[nth];
    var indexed=indexVisibleInteractive(visInter);
    return {ok:true,el:found,indexed:indexed,target:summarizeControl(found,findRefId(indexed,found))};
  }
  return {ok:false,error:'缺少元素定位条件'};
}
function isDisabledEl(el){
  if(!el)return false;
  if(el.disabled===true||el.getAttribute('aria-disabled')==='true')return true;
  try{if(typeof el.matches==='function'&&el.matches(':disabled'))return true;}catch(_){}
  return false;
}
function deepElementFromPoint(x,y){
  var hit=document.elementFromPoint(x,y);
  var depth=0;
  while(hit&&hit.shadowRoot&&typeof hit.shadowRoot.elementFromPoint==='function'&&depth<16){
    var inner=hit.shadowRoot.elementFromPoint(x,y);
    if(!inner||inner===hit)break;
    hit=inner;
    depth++;
  }
  return hit||null;
}
function isSameOrShadowDescendant(ancestor,node){
  if(!ancestor||!node)return false;
  if(node===ancestor||ancestor.contains(node))return true;
  var cur=node;
  var depth=0;
  while(cur&&depth<64){
    if(cur===ancestor)return true;
    if(cur.parentNode){cur=cur.parentNode;}
    else if(cur.host){cur=cur.host;}
    else break;
    depth++;
  }
  return false;
}
function describeOccluder(node){
  if(!node)return '无命中节点';
  var tag=(node.tagName||'').toLowerCase()||'unknown';
  var id=node.id?'#'+node.id:'';
  var cls='';
  var rawCls=node.getAttribute?(node.getAttribute('class')||''):(typeof node.className==='string'?node.className:'');
  if(rawCls&&rawCls.trim()){
    var parts=rawCls.trim().split(/\s+/).slice(0,2);
    if(parts.length)cls='.'+parts.join('.');
  }
  var role=node.getAttribute?(node.getAttribute('role')||''):'';
  var txt='';
  try{txt=clip(typeof node.innerText==='string'?node.innerText:(node.textContent||''),32);}catch(_){}
  var desc=tag+id+cls;
  if(role)desc+='[role="'+role+'"]';
  if(txt)desc+=' "'+txt+'"';
  return clip(desc,80);
}
function confirmFocusOnTarget(el,beforeActive){
  var afterActive=getDeepActiveElement();
  if(!afterActive)return {ok:false,active:null};
  if(afterActive===el){
    if((el===document.body||el===document.documentElement)&&!el.hasAttribute('tabindex')&&!el.isContentEditable){
      return {ok:false,active:afterActive};
    }
    return {ok:true,active:afterActive};
  }
  if(isSameOrShadowDescendant(el,afterActive)){
    if(afterActive!==beforeActive)return {ok:true,active:afterActive};
    if(el.shadowRoot&&el.shadowRoot.delegatesFocus===true)return {ok:true,active:afterActive};
  }
  return {ok:false,active:afterActive};
}
function scrollIntoViewCenter(el){
  try{el.scrollIntoView({block:'center',inline:'center',behavior:'instant'});}catch(_){
    try{el.scrollIntoView();}catch(_){}
  }
}
function scrollAndCenterPoint(el){
  try{
    var selfCs=window.getComputedStyle(el);
    if(selfCs&&selfCs.pointerEvents==='none'){
      return {ok:false,error:'目标元素设置了 pointer-events: none，无法接收鼠标事件'};
    }
  }catch(_){}
  scrollIntoViewCenter(el);
  var r=el.getBoundingClientRect();
  var vw=window.innerWidth||(document.documentElement?document.documentElement.clientWidth:0)||0;
  var vh=window.innerHeight||(document.documentElement?document.documentElement.clientHeight:0)||0;
  var left=Math.max(0,r.left);
  var top=Math.max(0,r.top);
  var right=Math.min(vw,r.right);
  var bottom=Math.min(vh,r.bottom);
  if(right<=left||bottom<=top){
    return {ok:false,error:'目标元素滚动后仍不在可见视口内'};
  }
  var w=right-left;
  var h=bottom-top;
  var clampCoord=function(v,limit){
    v=Math.round(v*100)/100;
    if(v<0)v=0;
    if(limit>0&&v>=limit)v=Math.max(0,limit-0.01);
    return v;
  };
  var cx=clampCoord(left+w*0.5,vw);
  var cy=clampCoord(top+h*0.5,vh);
  var candidates=[[cx,cy]];
  if(w>=4||h>=4){
    var x25=clampCoord(left+w*0.25,vw),x75=clampCoord(left+w*0.75,vw);
    var y25=clampCoord(top+h*0.25,vh),y75=clampCoord(top+h*0.75,vh);
    var x20=clampCoord(left+w*0.2,vw),x80=clampCoord(left+w*0.8,vw);
    var y20=clampCoord(top+h*0.2,vh),y80=clampCoord(top+h*0.8,vh);
    candidates.push([x25,cy],[x75,cy],[cx,y25],[cx,y75],[x20,y20],[x80,y20],[x20,y80],[x80,y80]);
  }
  var firstOccluder=null;
  for(var i=0;i<candidates.length;i++){
    var px=candidates[i][0];
    var py=candidates[i][1];
    var hit=deepElementFromPoint(px,py);
    if(isSameOrShadowDescendant(el,hit)){
      return {ok:true,x:px,y:py};
    }
    if(!firstOccluder&&hit)firstOccluder=hit;
  }
  if(firstOccluder){
    return {ok:false,error:'目标元素被其他元素遮挡，无法命中（实际命中: '+describeOccluder(firstOccluder)+'）'};
  }
  return {ok:false,error:'目标元素在视口内无法命中（无有效命中节点）'};
}"#
        )
    };
}

const COLLECT_DIAGNOSTICS_JS: &str = concat!(
    "(function(){\n",
    interactive_refs_core_js!(),
    r#"
var de=document.documentElement;
var body=document.body;
var vw=Math.ceil(window.innerWidth||(de?de.clientWidth:0)||0);
var vh=Math.ceil(window.innerHeight||(de?de.clientHeight:0)||0);
var sw=Math.ceil(Math.max(de?de.scrollWidth:0,body?body.scrollWidth:0,vw));
var sh=Math.ceil(Math.max(de?de.scrollHeight:0,body?body.scrollHeight:0,vh));
var rawText='';
try{
  rawText=body&&typeof body.innerText==='string'?body.innerText:(de?de.textContent||'':'');
}catch(_){
  rawText=de?de.textContent||'':'';
}
var excerpt=clip(rawText,400);
var indexed=refreshRefs(true);
return {
  viewportWidth:vw,
  viewportHeight:vh,
  scrollWidth:sw,
  scrollHeight:sh,
  horizontalOverflow:sw>(vw+1),
  visibleTextExcerpt:excerpt,
  interactiveElements:indexed.summaries
};
})()"#
);

const REFRESH_REFS_ACTIVE_TARGET_JS: &str = concat!(
    "(function(){\n",
    interactive_refs_core_js!(),
    r#"
var indexed=refreshRefs(false);
var ae=getDeepActiveElement();
if(!ae||ae===document.body||ae===document.documentElement){
  return {target:'document'};
}
var refId='';
for(var i=0;i<indexed.list.length;i++){
  if(indexed.list[i].el===ae){refId=indexed.list[i].refId;break;}
}
return {target:summarizeControl(ae,refId)};
})()"#
);

const CLEANUP_ACTIVE_FILL_JS: &str = r#"(function(){
delete window.__avaloonActiveFillEl;
return true;
})()"#;

const READ_ACTIVE_FILL_STATE_JS: &str = r#"(function(){
var el=window.__avaloonActiveFillEl;
if(!el||!el.isConnected)return {ok:false,error:'目标输入框在填充过程中已从文档移除'};
var badInput=!!(el.validity&&el.validity.badInput);
var val=String(el.value==null?'':el.value);
return {ok:true,value:val,badInput:badInput};
})()"#;

fn build_verify_text_fill_js(expected: &str) -> String {
    let expected_json = serde_json::to_string(expected).unwrap_or_else(|_| "\"\"".to_owned());
    let mut script = String::with_capacity(1_800);
    script.push_str("(function(){\nreturn new Promise(function(resolve){\n  setTimeout(function(){\n    var el=window.__avaloonActiveFillEl;\n    delete window.__avaloonActiveFillEl;\n    if(!el||!el.isConnected){\n      resolve({ok:false,error:'目标输入框在填充过程中已从文档移除'});\n      return;\n    }\n    var expected=");
    script.push_str(&expected_json);
    script.push_str(
        r#";
    var tag=(el.tagName||'').toLowerCase();
    var itype=tag==='input'?String(el.type||el.getAttribute('type')||'text').toLowerCase():'';
    var badInput=!!(el.validity&&el.validity.badInput);
    if(badInput){
      resolve({ok:false,error:'输入框未能接受预期值（浏览器报告 badInput）'});
      return;
    }
    if(tag==='input'||tag==='textarea'){
      var actual=String(el.value==null?'':el.value);
      var matched=false;
      if(tag==='textarea'){
        matched=actual.replace(/\r\n?/g,'\n')===expected.replace(/\r\n?/g,'\n');
      }else if(itype==='number'){
        if(expected===''){
          matched=actual==='';
        }else if(actual===expected){
          matched=true;
        }else if(actual!==''&&/^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/.test(expected)){
          var en=Number(expected),an=Number(actual);
          matched=Number.isFinite(en)&&Number.isFinite(an)&&an===en;
        }
      }else{
        matched=actual===expected;
      }
      if(!matched){
        var msg=itype==='password'
          ?'密码输入框最终值与预期不一致（可能被截断或受控状态改写）'
          :'输入框最终值 "'+actual.slice(0,40)+'" 与预期值 "'+expected.slice(0,40)+'" 不一致（可能被截断或受控状态改写）';
        resolve({ok:false,error:msg});
        return;
      }
      resolve({ok:true});
      return;
    }
    if(el.isContentEditable){
      var norm=function(s){return String(s==null?'':s).replace(/\r\n?/g,'\n').replace(/\u00a0/g,' ');};
      var rawText=norm(el.textContent||'');
      var innerTxt=rawText;
      try{if(typeof el.innerText==='string')innerTxt=norm(el.innerText);}catch(_){}
      var normExp=norm(expected);
      var ceOk=normExp===''
        ?(rawText===''&&innerTxt.replace(/\s+/g,'').trim()==='')
        :(rawText===normExp||innerTxt===normExp);
      if(!ceOk){
        resolve({ok:false,error:'可编辑区域最终内容 "'+innerTxt.slice(0,40)+'" 与预期值 "'+expected.slice(0,40)+'" 不一致'});
        return;
      }
      resolve({ok:true});
      return;
    }
    resolve({ok:false,error:'目标元素不再支持文本输入校验'});
  },0);
});
})()"#,
    );
    script
}

const VERIFY_ACTIVE_FILL_ASYNC_JS: &str = r#"(function(){
return new Promise(function(resolve){
  setTimeout(function(){
    var el=window.__avaloonActiveFillEl;
    delete window.__avaloonActiveFillEl;
    if(!el||!el.isConnected){
      resolve({ok:false,error:'目标输入框在填充过程中已从文档移除'});
      return;
    }
    var badInput=!!(el.validity&&el.validity.badInput);
    var val=String(el.value==null?'':el.value);
    resolve({ok:true,value:val,badInput:badInput});
  },0);
});
})()"#;

fn build_locator_spec_json(action: &CanvasRenderAction) -> String {
    let norm_ref = action
        .element_ref
        .as_deref()
        .and_then(|r| normalize_element_ref(r).ok());
    serde_json::to_string(&json!({
        "ref": norm_ref,
        "text": action.text.as_deref().map(str::trim),
        "selector": action.selector.as_deref().map(str::trim),
        "nth": action.nth.unwrap_or(0),
    }))
    .unwrap_or_else(|_| "{}".to_owned())
}

fn build_point_action_js(action: &CanvasRenderAction, mode: &str, check_disabled: bool) -> String {
    let spec_json = build_locator_spec_json(action);
    let mode_json = serde_json::to_string(mode).unwrap_or_else(|_| "\"click\"".to_owned());
    let core = locator_core_js!();
    let disabled_guard = if check_disabled {
        "if(isDisabledEl(el))return {ok:false,target:res.target,error:'目标元素已禁用，无法操作'};"
    } else {
        ""
    };
    format!(
        "(function(){{\n{core}\nvar res=locateElement({spec_json},{mode_json});\nif(!res.ok)return res;\nvar el=res.el;\n{disabled_guard}\nvar pt=scrollAndCenterPoint(el);\nif(!pt.ok)return {{ok:false,target:res.target,error:pt.error}};\nreturn {{ok:true,target:res.target,x:pt.x,y:pt.y}};\n}})()"
    )
}

fn build_prepare_fill_js(action: &CanvasRenderAction, value: &str) -> String {
    let spec_json = build_locator_spec_json(action);
    let val_json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
    let core = locator_core_js!();
    format!(
        "(function(){{\n{core}\nvar res=locateElement({spec_json},'fill');\nif(!res.ok)return res;\nvar el=res.el;\nvar tag=(el.tagName||'').toLowerCase();\nvar itype=tag==='input'?String(el.type||el.getAttribute('type')||'text').toLowerCase():'';\nif(tag==='input'){{if(itype==='checkbox'||itype==='radio')return {{ok:false,target:res.target,error:'checkbox/radio 请使用 click 动作切换状态'}};if(itype==='color')return {{ok:false,target:res.target,error:'input[color] 暂不支持无头 CDP 原生可信 fill 动作'}};if(itype==='button'||itype==='submit'||itype==='reset'||itype==='image'||itype==='file'||itype==='hidden')return {{ok:false,target:res.target,error:'input['+itype+'] 不支持 fill 动作'}};}}else if(tag!=='textarea'&&!el.isContentEditable){{return {{ok:false,target:res.target,error:'目标元素不是可输入控件'}};}}\nif(isDisabledEl(el))return {{ok:false,target:res.target,error:'目标输入框已禁用'}};\nif(el.readOnly===true)return {{ok:false,target:res.target,error:'目标输入框为只读状态'}};\nvar beforeActive=getDeepActiveElement();\nscrollIntoViewCenter(el);\ntry{{el.focus({{preventScroll:true}});}}catch(_){{try{{el.focus();}}catch(_){{}}}}\nvar focusRes=confirmFocusOnTarget(el,beforeActive);\nif(!focusRes.ok)return {{ok:false,target:res.target,error:'目标输入框无法获取焦点'}};\nif(tag==='input'&&itype==='range'){{\n  var targetRaw={val_json};\n  var trimmed=String(targetRaw).trim();\n  if(!trimmed||!/^[+-]?(?:\\d+\\.?\\d*|\\.\\d+)(?:[eE][+-]?\\d+)?$/.test(trimmed)){{return {{ok:false,target:res.target,error:'range 控件的输入值必须为有限数字: '+clip(targetRaw,40)}};}}\n  var targetNum=Number(trimmed);\n  if(!Number.isFinite(targetNum)){{return {{ok:false,target:res.target,error:'range 控件的输入值必须为有限数字: '+clip(targetRaw,40)}};}}\n  var rawMin=el.min!==''?Number(el.min):0;\n  var minVal=Number.isFinite(rawMin)?rawMin:0;\n  var rawMax=el.max!==''?Number(el.max):100;\n  var maxVal=Number.isFinite(rawMax)?rawMax:100;\n  if(maxVal<minVal)maxVal=minVal;\n  if(targetNum<minVal||targetNum>maxVal){{return {{ok:false,target:res.target,error:'range 输入值 '+targetNum+' 超出有效范围 ['+minVal+', '+maxVal+']'}};}}\n  var stepAttr=(el.getAttribute('step')||'').trim().toLowerCase();\n  var stepAny=stepAttr==='any';\n  var stepVal=1;\n  if(!stepAny&&stepAttr!==''){{var ps=Number(stepAttr);if(Number.isFinite(ps)&&ps>0)stepVal=ps;}}\n  var expectedVal=targetNum;\n  var maxReachable=maxVal;\n  if(!stepAny&&maxVal>minVal){{\n    var maxSteps=Math.floor(((maxVal-minVal)/stepVal)+1e-9);\n    if(maxSteps<0)maxSteps=0;\n    maxReachable=minVal+maxSteps*stepVal;\n    var k=Math.round((targetNum-minVal)/stepVal);\n    if(k<0)k=0;\n    if(k>maxSteps)k=maxSteps;\n    expectedVal=minVal+k*stepVal;\n  }}\n  var cs=null;\n  try{{cs=window.getComputedStyle(el);}}catch(_){{}}\n  if(cs&&cs.pointerEvents==='none')return {{ok:false,target:res.target,error:'目标滑块设置了 pointer-events: none，无法接收鼠标事件'}};\n  var wm=cs?String(cs.writingMode||'').toLowerCase():'';\n  var app=cs?String(cs.appearance||cs.webkitAppearance||'').toLowerCase():'';\n  var vertical=wm.indexOf('vertical')===0||wm.indexOf('sideways')===0||app==='slider-vertical';\n  var rtl=cs?String(cs.direction||'').toLowerCase()==='rtl':false;\n  var topToBottom=wm==='vertical-lr'||wm==='vertical-rl'||wm==='sideways-rl';\n  var r=el.getBoundingClientRect();\n  var vw=window.innerWidth||(document.documentElement?document.documentElement.clientWidth:0)||0;\n  var vh=window.innerHeight||(document.documentElement?document.documentElement.clientHeight:0)||0;\n  var vLeft=Math.max(0,r.left),vTop=Math.max(0,r.top),vRight=Math.min(vw,r.right),vBottom=Math.min(vh,r.bottom);\n  if(vRight<=vLeft||vBottom<=vTop)return {{ok:false,target:res.target,error:'目标滑块滚动后仍不在可见视口内'}};\n  var ratio=maxVal>minVal?(expectedVal-minVal)/(maxVal-minVal):0.5;\n  if(ratio<0)ratio=0;\n  if(ratio>1)ratio=1;\n  var clickX,clickY,trackStart,trackEnd;\n  if(vertical){{\n    var vPad=Math.min(r.width*0.5,r.height*0.1,8);\n    trackStart=r.top+vPad;\n    trackEnd=Math.max(trackStart+1,r.bottom-vPad);\n    clickX=r.left+r.width*0.5;\n    clickY=topToBottom?(trackStart+ratio*(trackEnd-trackStart)):(trackEnd-ratio*(trackEnd-trackStart));\n  }}else{{\n    var hPad=Math.min(r.height*0.5,r.width*0.1,8);\n    trackStart=r.left+hPad;\n    trackEnd=Math.max(trackStart+1,r.right-hPad);\n    clickX=rtl?(trackEnd-ratio*(trackEnd-trackStart)):(trackStart+ratio*(trackEnd-trackStart));\n    clickY=r.top+r.height*0.5;\n  }}\n  var clampRange=function(v,lo,hi){{var m=Math.min(0.5,(hi-lo)*0.5);return Math.min(Math.max(v,lo+m),hi-m);}};\n  clickX=Math.round(clampRange(clickX,vLeft,vRight)*100)/100;\n  clickY=Math.round(clampRange(clickY,vTop,vBottom)*100)/100;\n  if(!isSameOrShadowDescendant(el,deepElementFromPoint(clickX,clickY))){{\n    var fb=scrollAndCenterPoint(el);\n    if(!fb.ok)return {{ok:false,target:res.target,error:fb.error}};\n    clickX=fb.x;clickY=fb.y;\n  }}\n  window.__avaloonActiveFillEl=el;\n  return {{ok:true,mode:'range',inputType:'range',target:res.target,x:clickX,y:clickY,range:{{min:minVal,max:maxVal,maxReachable:maxReachable,step:stepVal,stepAny:stepAny,expected:expectedVal,rtl:rtl,vertical:vertical,topToBottom:topToBottom,trackStart:trackStart,trackEnd:trackEnd,vLeft:vLeft,vTop:vTop,vRight:vRight,vBottom:vBottom}}}};\n}}\nif(tag==='input'&&(itype==='date'||itype==='time'||itype==='datetime-local'||itype==='month'||itype==='week')){{\n  window.__avaloonActiveFillEl=el;\n  var dtHasExisting=String(el.value||'').length>0||!!(el.validity&&el.validity.badInput);\n  return {{ok:true,mode:'datetime',inputType:itype,hasExisting:dtHasExisting,target:res.target}};\n}}\nwindow.__avaloonActiveFillEl=el;\nvar hasExisting=false;\nif(tag==='input'||tag==='textarea'){{hasExisting=String(el.value||'').length>0||!!(el.validity&&el.validity.badInput);}}else{{hasExisting=(el.textContent||'').length>0||clean(el.innerText||'').length>0;}}\nreturn {{ok:true,mode:'text',inputType:itype,hasExisting:hasExisting,target:res.target}};\n}})()"
    )
}

fn build_select_action_js(action: &CanvasRenderAction, value: &str) -> String {
    let spec_json = build_locator_spec_json(action);
    let val_json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
    let core = locator_core_js!();
    format!(
        "(function(){{\n{core}\nvar res=locateElement({spec_json},'select');\nif(!res.ok)return res;\nvar el=res.el;\nif((el.tagName||'').toLowerCase()!=='select')return {{ok:false,target:res.target,error:'select 动作仅支持 <select> 元素'}};\nif(el.disabled===true||el.getAttribute('aria-disabled')==='true')return {{ok:false,target:res.target,error:'目标下拉框已禁用'}};\nscrollIntoViewCenter(el);\ntry{{el.focus({{preventScroll:true}});}}catch(_){{}}\nvar targetVal={val_json};\nvar targetClean=clean(targetVal);\nvar targetLow=targetClean.toLowerCase();\nvar opts=Array.prototype.slice.call(el.options||[]);\nvar matched=null;\nfor(var i=0;i<opts.length;i++){{if(opts[i].value===targetVal){{matched=opts[i];break;}}}}\nif(!matched){{for(var i=0;i<opts.length;i++){{if(clean(opts[i].textContent||opts[i].label||'')===targetClean){{matched=opts[i];break;}}}}}}\nif(!matched){{for(var i=0;i<opts.length;i++){{if(opts[i].value.toLowerCase()===targetVal.toLowerCase()||clean(opts[i].textContent||opts[i].label||'').toLowerCase()===targetLow){{matched=opts[i];break;}}}}}}\nif(!matched){{var preview=[];for(var i=0;i<opts.length&&i<8;i++)preview.push(clip(opts[i].textContent||opts[i].value||'',24));return {{ok:false,target:res.target,error:'未找到匹配选项 \"'+clip(targetVal,40)+'\"'+(preview.length?'，可选项: '+preview.join(', '):'')}};}}\nif(matched.disabled)return {{ok:false,target:res.target,error:'目标选项已禁用'}};\nvar desc=window.HTMLSelectElement&&window.HTMLSelectElement.prototype?Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype,'value'):null;\nif(desc&&typeof desc.set==='function')desc.set.call(el,matched.value);\nelse el.value=matched.value;\nmatched.selected=true;\nel.dispatchEvent(new Event('input',{{bubbles:true}}));\nel.dispatchEvent(new Event('change',{{bubbles:true}}));\nreturn {{ok:true,target:summarizeControl(el,findRefId(res.indexed,el))}};\n}})()"
    )
}

fn build_focus_action_js(action: &CanvasRenderAction) -> String {
    let spec_json = build_locator_spec_json(action);
    let core = locator_core_js!();
    format!(
        "(function(){{\n{core}\nvar res=locateElement({spec_json},'press');\nif(!res.ok)return res;\nvar el=res.el;\nif(isDisabledEl(el))return {{ok:false,target:res.target,error:'目标元素已禁用，无法聚焦执行按键操作'}};\nvar beforeActive=getDeepActiveElement();\nscrollIntoViewCenter(el);\ntry{{el.focus({{preventScroll:true}});}}catch(_){{try{{el.focus();}}catch(_){{}}}}\nvar focusRes=confirmFocusOnTarget(el,beforeActive);\nif(!focusRes.ok){{\n  var ae=focusRes.active;\n  var activeDesc=(!ae||ae===document.body||ae===document.documentElement)?'document':summarizeControl(ae,findRefId(res.indexed,ae));\n  return {{ok:false,target:res.target,error:'目标元素无法获取焦点，当前焦点仍位于 '+activeDesc}};\n}}\nreturn {{ok:true,target:res.target}};\n}})()"
    )
}

fn build_scroll_action_js(action: &CanvasRenderAction) -> String {
    let has_locator =
        action.element_ref.is_some() || action.text.is_some() || action.selector.is_some();
    let spec_json = build_locator_spec_json(action);
    let pos_norm = action
        .position
        .as_deref()
        .and_then(|p| normalize_scroll_position(p).ok());
    let pos_json = serde_json::to_string(&pos_norm).unwrap_or_else(|_| "null".to_owned());
    let has_delta = action.delta_x.is_some() || action.delta_y.is_some();
    let dx = action.delta_x.unwrap_or(0);
    let dy = action.delta_y.unwrap_or(0);
    let core = locator_core_js!();
    if has_locator {
        format!(
            "(function(){{\n{core}\nvar res=locateElement({spec_json},'scroll');\nif(!res.ok)return res;\nvar el=res.el;\nvar pos={pos_json};\nif(pos==='top'){{if(typeof el.scrollTo==='function')el.scrollTo({{top:0,behavior:'instant'}});else el.scrollTop=0;}}\nelse if(pos==='bottom'){{if(typeof el.scrollTo==='function')el.scrollTo({{top:el.scrollHeight,behavior:'instant'}});else el.scrollTop=el.scrollHeight;}}\nelse if(pos==='left'){{if(typeof el.scrollTo==='function')el.scrollTo({{left:0,behavior:'instant'}});else el.scrollLeft=0;}}\nelse if(pos==='right'){{if(typeof el.scrollTo==='function')el.scrollTo({{left:el.scrollWidth,behavior:'instant'}});else el.scrollLeft=el.scrollWidth;}}\nelse if({has_delta}){{if(typeof el.scrollBy==='function')el.scrollBy({{left:{dx},top:{dy},behavior:'instant'}});else{{el.scrollLeft+={dx};el.scrollTop+={dy};}}}}\nelse{{scrollIntoViewCenter(el);}}\nreturn {{ok:true,target:res.target}};\n}})()"
        )
    } else {
        format!(
            "(function(){{\n{core}\nrefreshRefs(false);\nvar scroller=document.scrollingElement||document.documentElement||document.body;\nvar pos={pos_json};\nif(pos==='top')window.scrollTo({{top:0,behavior:'instant'}});\nelse if(pos==='bottom')window.scrollTo({{top:scroller?scroller.scrollHeight:0,behavior:'instant'}});\nelse if(pos==='left')window.scrollTo({{left:0,behavior:'instant'}});\nelse if(pos==='right')window.scrollTo({{left:scroller?scroller.scrollWidth:0,behavior:'instant'}});\nelse window.scrollBy({{left:{dx},top:{dy},behavior:'instant'}});\nreturn {{ok:true,target:'window'}};\n}})()"
        )
    }
}

fn build_wait_probe_js(action: &CanvasRenderAction) -> String {
    let spec_json = build_locator_spec_json(action);
    let core = locator_core_js!();
    format!(
        "(function(){{\n{core}\nvar res=locateElement({spec_json},'wait');\nif(!res.ok)return res;\nreturn {{ok:true,target:res.target}};\n}})()"
    )
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDomDiagnostics {
    #[serde(default)]
    scroll_width: u32,
    #[serde(default)]
    scroll_height: u32,
    #[serde(default)]
    horizontal_overflow: bool,
    #[serde(default)]
    visible_text_excerpt: String,
    #[serde(default)]
    interactive_elements: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsRangeProbe {
    min: f64,
    max: f64,
    max_reachable: f64,
    step: f64,
    step_any: bool,
    expected: f64,
    rtl: bool,
    vertical: bool,
    top_to_bottom: bool,
    track_start: f64,
    track_end: f64,
    v_left: f64,
    v_top: f64,
    v_right: f64,
    v_bottom: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsActionProbe {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    input_type: Option<String>,
    #[serde(default)]
    has_existing: bool,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    bad_input: bool,
    #[serde(default)]
    range: Option<JsRangeProbe>,
}

enum CdpRenderMode<'a> {
    ReadOnly,
    Interactive(&'a [CanvasRenderAction]),
}

struct CdpRenderOutput {
    png_bytes: Vec<u8>,
    diagnostics: CanvasRenderDiagnostics,
    page_ready: bool,
    fatal_runtime_error: bool,
    action_results: Vec<CanvasActionStepResult>,
    bridge_events: Vec<CanvasBridgeEvent>,
    simulated_ui_state: Option<Value>,
}

#[allow(clippy::too_many_arguments)]
async fn render_with_headless_browser(
    browser_path: &Path,
    document: PreparedSandboxDocument,
    bridge_context: &CanvasBridgeContext,
    ui_state: Option<&Value>,
    theme: CanvasTheme,
    viewport: CanvasRenderViewport,
    full_page: bool,
    mode: CdpRenderMode<'_>,
    total_timeout: Duration,
    deadline: Instant,
) -> Result<CdpRenderOutput> {
    if Instant::now() >= deadline {
        bail!("无头渲染超过 {} 秒总超时上限", total_timeout.as_secs());
    }
    let (browser, ws_url) = HeadlessBrowser::spawn(browser_path, viewport, deadline).await?;

    let remaining = deadline.saturating_duration_since(Instant::now());
    let result = if remaining.is_zero() {
        Err(anyhow!(
            "无头渲染超过 {} 秒总超时上限",
            total_timeout.as_secs()
        ))
    } else {
        match time::timeout(
            remaining,
            run_cdp_render_session(
                &ws_url,
                document,
                bridge_context,
                ui_state,
                theme,
                viewport,
                full_page,
                mode,
                deadline,
            ),
        )
        .await
        {
            Ok(inner) => inner,
            Err(_) => Err(anyhow!(
                "无头渲染超过 {} 秒总超时上限",
                total_timeout.as_secs()
            )),
        }
    };

    browser.shutdown().await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_cdp_render_session(
    ws_url: &str,
    document: PreparedSandboxDocument,
    bridge_context: &CanvasBridgeContext,
    ui_state: Option<&Value>,
    theme: CanvasTheme,
    viewport: CanvasRenderViewport,
    full_page: bool,
    mode: CdpRenderMode<'_>,
    deadline: Instant,
) -> Result<CdpRenderOutput> {
    let interactive = matches!(mode, CdpRenderMode::Interactive(_));
    let PreparedSandboxDocument {
        html,
        wait_for_bridge_ready,
        is_mermaid_live,
        is_app_framework,
    } = document;
    let sandbox_html_b64 = STANDARD.encode(html.as_bytes());
    drop(html);
    let client = CdpClient::connect(
        ws_url,
        sandbox_html_b64,
        interactive,
        ui_state.cloned(),
        deadline,
    )
    .await?;

    let target_res = client
        .call(None, "Target.createTarget", json!({ "url": "about:blank" }), deadline)
        .await
        .context("创建 CDP 目标页失败")?;
    let target_id = target_res
        .get("targetId")
        .and_then(Value::as_str)
        .context("CDP 未返回 targetId")?
        .to_owned();

    client.set_primary_target_id(&target_id);

    let attach_res = client
        .call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            deadline,
        )
        .await
        .context("附加 CDP 目标页失败")?;
    let session_id = attach_res
        .get("sessionId")
        .and_then(Value::as_str)
        .context("CDP 未返回 sessionId")?
        .to_owned();
    let sid = Some(session_id.as_str());

    client.set_primary_target(&target_id, &session_id);

    let (vw, vh) = viewport.dimensions();
    let (bg_r, bg_g, bg_b) = theme_background_rgb(theme);
    let preload = build_preload_monitor_script(bridge_context, ui_state, interactive);
    let auto_attach_params = json!({
        "autoAttach": true,
        "waitForDebuggerOnStart": true,
        "flatten": true,
    });
    let browser_auto_attach = auto_attach_params.clone();
    tokio::try_join!(
        client.call(sid, "Page.enable", json!({}), deadline),
        client.call(sid, "Runtime.enable", json!({}), deadline),
        client.call(sid, "Network.enable", json!({}), deadline),
        async {
            if interactive {
                client.call(sid, "DOM.enable", json!({}), deadline).await?;
            }
            Ok::<_, anyhow::Error>(Value::Null)
        },
        client.call(
            sid,
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": vw,
                "height": vh,
                "deviceScaleFactor": 1,
                "mobile": viewport.is_mobile(),
            }),
            deadline,
        ),
        client.call(
            sid,
            "Emulation.setEmulatedMedia",
            json!({
                "features": [{ "name": "prefers-color-scheme", "value": theme.as_str() }]
            }),
            deadline,
        ),
        async {
            let _ = client
                .call(
                    sid,
                    "Emulation.setDefaultBackgroundColorOverride",
                    json!({ "color": { "r": bg_r, "g": bg_g, "b": bg_b, "a": 1 } }),
                    deadline,
                )
                .await;
            Ok::<_, anyhow::Error>(Value::Null)
        },
        client.call(
            sid,
            "Runtime.addBinding",
            json!({ "name": BINDING_NAME }),
            deadline,
        ),
        client.call(
            sid,
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": preload }),
            deadline,
        ),
        client.call(
            sid,
            "Fetch.enable",
            json!({
                "patterns": [{ "urlPattern": "*", "requestStage": "Request" }]
            }),
            deadline,
        ),
        async {
            client
                .call(
                    None,
                    "Target.setAutoAttach",
                    browser_auto_attach,
                    deadline,
                )
                .await
                .context("启用浏览器级 CDP 目标自动附加失败")
        },
        async {
            client
                .call(sid, "Target.setAutoAttach", auto_attach_params, deadline)
                .await
                .context("启用页面级 CDP 目标自动附加失败")
        },
    )?;

    client
        .call(
            sid,
            "Page.navigate",
            json!({ "url": CANVAS_SANDBOX_ORIGIN }),
            deadline,
        )
        .await
        .context("导航到画布虚拟源失败")?;

    let wait_cap = if is_app_framework || is_mermaid_live {
        Duration::from_millis(6_500)
    } else {
        Duration::from_millis(3_500)
    };
    let ready_deadline = deadline
        .checked_sub(SCREENSHOT_AND_DIAG_RESERVE)
        .unwrap_or(deadline)
        .min(Instant::now() + wait_cap);

    let ready_outcome =
        wait_for_page_ready(&client, wait_for_bridge_ready, is_mermaid_live, ready_deadline).await;
    let mut timed_out = ready_outcome.timed_out;

    if !timed_out {
        let settle_deadline = deadline
            .checked_sub(Duration::from_millis(1_300))
            .unwrap_or(deadline)
            .min(Instant::now() + Duration::from_millis(1_400));
        if settle_deadline > Instant::now() {
            let _ = client
                .call(
                    sid,
                    "Runtime.evaluate",
                    json!({
                        "expression": SETTLE_FONTS_AND_FRAMES_JS,
                        "awaitPromise": true,
                        "returnByValue": true,
                    }),
                    settle_deadline,
                )
                .await;
        }
    }

    let mut action_results = Vec::new();
    if let CdpRenderMode::Interactive(actions) = mode {
        let action_deadline = deadline
            .checked_sub(SCREENSHOT_AND_DIAG_RESERVE)
            .unwrap_or(deadline);
        let (results, action_timed_out) =
            execute_cdp_actions(&client, sid, actions, action_deadline).await;
        action_results = results;
        if action_timed_out {
            timed_out = true;
        }
    }

    let dom_diag = match client
        .call(
            sid,
            "Runtime.evaluate",
            json!({
                "expression": COLLECT_DIAGNOSTICS_JS,
                "returnByValue": true,
            }),
            deadline,
        )
        .await
    {
        Ok(val) => val
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(|v| serde_json::from_value::<RawDomDiagnostics>(v.clone()).ok())
            .unwrap_or_default(),
        Err(_) => RawDomDiagnostics::default(),
    };

    let scroll_width = dom_diag.scroll_width.max(vw);
    let scroll_height = dom_diag.scroll_height.max(vh);
    let (capture_height, clipped) = if full_page {
        (
            scroll_height.min(MAX_FULL_PAGE_HEIGHT).max(vh),
            scroll_height > MAX_FULL_PAGE_HEIGHT + 1,
        )
    } else {
        (vh, scroll_height > vh + 1)
    };

    let screenshot_params = if full_page {
        json!({
            "format": "png",
            "fromSurface": true,
            "captureBeyondViewport": true,
            "clip": {
                "x": 0,
                "y": 0,
                "width": vw,
                "height": capture_height,
                "scale": 1,
            }
        })
    } else {
        json!({
            "format": "png",
            "fromSurface": true,
        })
    };

    let shot_res = client
        .call(sid, "Page.captureScreenshot", screenshot_params, deadline)
        .await
        .context("无头浏览器截图失败")?;

    let png_b64 = shot_res
        .get("data")
        .and_then(Value::as_str)
        .context("CDP 截图响应缺少图像数据")?;
    let png_bytes = STANDARD
        .decode(png_b64.as_bytes())
        .context("解码 CDP 截图 base64 失败")?;

    let (
        runtime_errors,
        failed_resources,
        bridge_events,
        simulated_ui_state,
        telemetry_bridge_ready,
        telemetry_load_fired,
        telemetry_fatal_runtime_error,
        telemetry_disconnected,
    ) = {
        let guard = client.telemetry.lock().expect("telemetry lock poisoned");
        let sim_state = if interactive && guard.simulated_ui_state_mutated {
            Some(guard.simulated_ui_state.clone().unwrap_or(Value::Null))
        } else {
            None
        };
        (
            guard.runtime_errors.clone(),
            guard.failed_resources,
            guard.bridge_events.clone(),
            sim_state,
            guard.bridge_ready,
            guard.load_fired,
            guard.fatal_runtime_error,
            guard.disconnected,
        )
    };

    let close_deadline = (Instant::now() + Duration::from_millis(150)).min(deadline);
    if close_deadline > Instant::now() {
        let _ = client
            .call(None, "Browser.close", json!({}), close_deadline)
            .await;
    }

    let fatal_runtime_error = ready_outcome.fatal_runtime_error || telemetry_fatal_runtime_error;
    let page_ready = if wait_for_bridge_ready {
        ready_outcome.page_ready && telemetry_bridge_ready && !telemetry_disconnected
    } else {
        ready_outcome.page_ready && telemetry_load_fired && !telemetry_disconnected
    };

    let visible_text_excerpt = truncate_chars(
        dom_diag.visible_text_excerpt.trim(),
        MAX_VISIBLE_TEXT_EXCERPT_CHARS,
    );
    let interactive_elements: Vec<String> = dom_diag
        .interactive_elements
        .into_iter()
        .take(MAX_INTERACTIVE_ELEMENTS)
        .map(|s| truncate_chars(s.trim(), MAX_INTERACTIVE_ELEMENT_CHARS))
        .filter(|s| !s.is_empty())
        .collect();

    let diagnostics = CanvasRenderDiagnostics {
        viewport_width: vw,
        viewport_height: vh,
        scroll_width,
        scroll_height,
        horizontal_overflow: dom_diag.horizontal_overflow || scroll_width > vw + 1,
        blank_screen: false,
        timed_out,
        clipped,
        runtime_errors,
        failed_resources,
        interactive_elements,
        visible_text_excerpt,
        compile_error: None,
    };

    Ok(CdpRenderOutput {
        png_bytes,
        diagnostics,
        page_ready,
        fatal_runtime_error,
        action_results,
        bridge_events,
        simulated_ui_state,
    })
}

async fn evaluate_js_probe_inner(
    client: &CdpClient,
    sid: Option<&str>,
    expression: &str,
    await_promise: bool,
    deadline: Instant,
) -> Result<JsActionProbe> {
    let raw = client
        .call(
            sid,
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "awaitPromise": await_promise,
                "returnByValue": true,
            }),
            deadline,
        )
        .await?;
    if let Some(exc) = raw.get("exceptionDetails") {
        let msg = exc
            .get("exception")
            .and_then(|e| e.get("description").or_else(|| e.get("value")))
            .and_then(Value::as_str)
            .or_else(|| exc.get("text").and_then(Value::as_str))
            .unwrap_or("脚本执行异常");
        bail!("{msg}");
    }
    let val = raw
        .get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null);
    serde_json::from_value::<JsActionProbe>(val).context("解析交互定位结果失败")
}

async fn evaluate_js_probe(
    client: &CdpClient,
    sid: Option<&str>,
    expression: &str,
    deadline: Instant,
) -> Result<JsActionProbe> {
    evaluate_js_probe_inner(client, sid, expression, false, deadline).await
}

async fn evaluate_js_probe_await(
    client: &CdpClient,
    sid: Option<&str>,
    expression: &str,
    deadline: Instant,
) -> Result<JsActionProbe> {
    evaluate_js_probe_inner(client, sid, expression, true, deadline).await
}

async fn dispatch_cdp_mouse_move(
    client: &CdpClient,
    sid: Option<&str>,
    x: f64,
    y: f64,
    deadline: Instant,
) -> Result<()> {
    client
        .call(
            sid,
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseMoved",
                "x": x,
                "y": y,
                "button": "none",
                "buttons": 0,
            }),
            deadline,
        )
        .await
        .context("派发鼠标移动事件失败")?;
    Ok(())
}

async fn dispatch_cdp_mouse_click(
    client: &CdpClient,
    sid: Option<&str>,
    x: f64,
    y: f64,
    deadline: Instant,
) -> Result<()> {
    dispatch_cdp_mouse_move(client, sid, x, y, deadline).await?;
    client
        .call(
            sid,
            "Input.dispatchMouseEvent",
            json!({
                "type": "mousePressed",
                "x": x,
                "y": y,
                "button": "left",
                "buttons": 1,
                "clickCount": 1,
            }),
            deadline,
        )
        .await
        .context("派发鼠标按下事件失败")?;
    client
        .call(
            sid,
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseReleased",
                "x": x,
                "y": y,
                "button": "left",
                "buttons": 0,
                "clickCount": 1,
            }),
            deadline,
        )
        .await
        .context("派发鼠标释放事件失败")?;
    Ok(())
}

async fn dispatch_cdp_key_with_commands(
    client: &CdpClient,
    sid: Option<&str>,
    spec: &CdpKeySpec,
    commands: &[&str],
    deadline: Instant,
) -> Result<()> {
    let mut down = json!({
        "type": if spec.text.is_some() { "keyDown" } else { "rawKeyDown" },
        "key": spec.key,
        "modifiers": spec.modifiers,
    });
    if !spec.code.is_empty() {
        down["code"] = Value::String(spec.code.clone());
    }
    if spec.windows_vk != 0 {
        down["windowsVirtualKeyCode"] = json!(spec.windows_vk);
        down["nativeVirtualKeyCode"] = json!(spec.windows_vk);
    }
    if let Some(text) = &spec.text {
        down["text"] = Value::String(text.clone());
        down["unmodifiedText"] = Value::String(text.clone());
    }
    if !commands.is_empty() {
        down["commands"] = json!(commands);
    }
    client
        .call(sid, "Input.dispatchKeyEvent", down, deadline)
        .await?;

    let mut up = json!({
        "type": "keyUp",
        "key": spec.key,
        "modifiers": spec.modifiers,
    });
    if !spec.code.is_empty() {
        up["code"] = Value::String(spec.code.clone());
    }
    if spec.windows_vk != 0 {
        up["windowsVirtualKeyCode"] = json!(spec.windows_vk);
        up["nativeVirtualKeyCode"] = json!(spec.windows_vk);
    }
    client
        .call(sid, "Input.dispatchKeyEvent", up, deadline)
        .await?;
    Ok(())
}

async fn dispatch_cdp_key(
    client: &CdpClient,
    sid: Option<&str>,
    spec: &CdpKeySpec,
    deadline: Instant,
) -> Result<()> {
    dispatch_cdp_key_with_commands(client, sid, spec, &[], deadline).await
}

fn must_parse_cdp_key(raw: &str) -> CdpKeySpec {
    parse_cdp_key_spec(raw).expect("valid static CDP key spec")
}

async fn cleanup_active_fill_el(client: &CdpClient, sid: Option<&str>, deadline: Instant) {
    let clean_deadline = (Instant::now() + Duration::from_millis(200)).min(deadline);
    if clean_deadline <= Instant::now() {
        return;
    }
    let _ = client
        .call(
            sid,
            "Runtime.evaluate",
            json!({
                "expression": CLEANUP_ACTIVE_FILL_JS,
                "returnByValue": true,
            }),
            clean_deadline,
        )
        .await;
}

const MAX_RANGE_ADJUST_STEPS: usize = 128;

async fn read_active_range_value(
    client: &CdpClient,
    sid: Option<&str>,
    deadline: Instant,
) -> Result<f64> {
    let probe = evaluate_js_probe(client, sid, READ_ACTIVE_FILL_STATE_JS, deadline).await?;
    if !probe.ok {
        bail!(
            "{}",
            probe
                .error
                .unwrap_or_else(|| "读取 range 控件当前值失败".to_owned())
        );
    }
    ensure!(!probe.bad_input, "range 控件处于非法输入状态（badInput）");
    let raw = probe.value.unwrap_or_default();
    let num: f64 = raw
        .trim()
        .parse()
        .with_context(|| format!("range 控件返回非数字值: {raw}"))?;
    ensure!(num.is_finite(), "range 控件返回非有限数值: {raw}");
    Ok(num)
}

async fn execute_text_fill(
    client: &CdpClient,
    sid: Option<&str>,
    value: &str,
    has_existing: bool,
    deadline: Instant,
) -> Result<()> {
    if has_existing {
        let select_all = must_parse_cdp_key(if cfg!(target_os = "macos") {
            "Meta+a"
        } else {
            "Control+a"
        });
        dispatch_cdp_key_with_commands(client, sid, &select_all, &["selectAll"], deadline)
            .await
            .context("全选输入框内容失败")?;
        dispatch_cdp_key(client, sid, &must_parse_cdp_key("Backspace"), deadline)
            .await
            .context("清空输入框失败")?;
    }
    if !value.is_empty() {
        client
            .call(sid, "Input.insertText", json!({ "text": value }), deadline)
            .await
            .context("输入文本失败")?;
    }
    let verify_js = build_verify_text_fill_js(value);
    let verify = evaluate_js_probe_await(client, sid, &verify_js, deadline)
        .await
        .context("校验文本输入结果失败")?;
    if !verify.ok {
        bail!(
            "{}",
            verify
                .error
                .unwrap_or_else(|| "文本输入结果与预期不一致".to_owned())
        );
    }
    Ok(())
}

async fn execute_range_fill(
    client: &CdpClient,
    sid: Option<&str>,
    click_x: f64,
    click_y: f64,
    range: &JsRangeProbe,
    deadline: Instant,
) -> Result<()> {
    let eps = if range.step_any {
        ((range.max - range.min).abs() * 1e-3)
            .max(range.expected.abs() * 1e-6)
            .max(1e-6)
    } else {
        (range.step * 1e-6)
            .max(range.expected.abs() * 1e-9)
            .max(1e-9)
    };

    dispatch_cdp_mouse_click(client, sid, click_x, click_y, deadline).await?;
    let mut cur = read_active_range_value(client, sid, deadline).await?;

    if range.step_any && (cur - range.expected).abs() > eps && range.max > range.min {
        let mut cur_x = click_x;
        let mut cur_y = click_y;
        let span = (range.track_end - range.track_start).max(1.0);
        for _ in 0..2 {
            if Instant::now() >= deadline {
                break;
            }
            let delta_ratio = (range.expected - cur) / (range.max - range.min);
            if range.vertical {
                let dir = if range.top_to_bottom { 1.0 } else { -1.0 };
                let margin = ((range.v_bottom - range.v_top) * 0.5).min(0.5);
                cur_y = (cur_y + dir * delta_ratio * span)
                    .clamp(range.v_top + margin, range.v_bottom - margin);
            } else {
                let dir = if range.rtl { -1.0 } else { 1.0 };
                let margin = ((range.v_right - range.v_left) * 0.5).min(0.5);
                cur_x = (cur_x + dir * delta_ratio * span)
                    .clamp(range.v_left + margin, range.v_right - margin);
            }
            dispatch_cdp_mouse_click(client, sid, cur_x, cur_y, deadline).await?;
            let next = read_active_range_value(client, sid, deadline).await?;
            let improved = (next - range.expected).abs() < (cur - range.expected).abs();
            cur = next;
            if (cur - range.expected).abs() <= eps || !improved {
                break;
            }
        }
    }

    if (cur - range.expected).abs() > eps {
        if (range.expected - range.min).abs() <= eps {
            dispatch_cdp_key(client, sid, &must_parse_cdp_key("Home"), deadline)
                .await
                .context("派发 Home 键调整 range 失败")?;
            cur = read_active_range_value(client, sid, deadline).await?;
        } else if (range.expected - range.max_reachable).abs() <= eps {
            dispatch_cdp_key(client, sid, &must_parse_cdp_key("End"), deadline)
                .await
                .context("派发 End 键调整 range 失败")?;
            cur = read_active_range_value(client, sid, deadline).await?;
        }
    }

    if (cur - range.expected).abs() > eps {
        let (mut inc_key, mut dec_key) = if range.vertical {
            if range.top_to_bottom {
                ("ArrowDown", "ArrowUp")
            } else {
                ("ArrowUp", "ArrowDown")
            }
        } else if range.rtl {
            ("ArrowLeft", "ArrowRight")
        } else {
            ("ArrowRight", "ArrowLeft")
        };

        let mut steps_used = 0usize;
        let probe_key = if range.expected > cur {
            inc_key
        } else {
            dec_key
        };
        dispatch_cdp_key(client, sid, &must_parse_cdp_key(probe_key), deadline)
            .await
            .context("派发方向键微调 range 失败")?;
        steps_used += 1;
        let mut probed = read_active_range_value(client, sid, deadline).await?;
        let moved = probed - cur;
        if moved.abs() > 1e-12 {
            if moved.signum() != (range.expected - cur).signum() {
                std::mem::swap(&mut inc_key, &mut dec_key);
            }
        } else {
            let alt_key = if probe_key == inc_key { dec_key } else { inc_key };
            dispatch_cdp_key(client, sid, &must_parse_cdp_key(alt_key), deadline)
                .await
                .context("派发方向键微调 range 失败")?;
            steps_used += 1;
            probed = read_active_range_value(client, sid, deadline).await?;
            let alt_moved = probed - cur;
            if alt_moved.abs() > 1e-12 && alt_moved.signum() == (range.expected - cur).signum() {
                std::mem::swap(&mut inc_key, &mut dec_key);
            }
        }
        cur = probed;

        while (cur - range.expected).abs() > eps
            && steps_used < MAX_RANGE_ADJUST_STEPS
            && Instant::now() < deadline
        {
            let diff = range.expected - cur;
            let key_name = if diff > 0.0 { inc_key } else { dec_key };
            let remaining_steps = if !range.step_any && range.step > 0.0 {
                (diff.abs() / range.step).round().max(1.0) as usize
            } else {
                1
            };
            let batch = if remaining_steps <= 2 {
                1
            } else {
                (remaining_steps / 2).clamp(1, 8)
            }
            .min(MAX_RANGE_ADJUST_STEPS - steps_used);
            let spec = must_parse_cdp_key(key_name);
            for _ in 0..batch {
                dispatch_cdp_key(client, sid, &spec, deadline)
                    .await
                    .context("派发方向键微调 range 失败")?;
            }
            steps_used += batch;

            let next = read_active_range_value(client, sid, deadline).await?;
            if (next - range.expected).abs() <= eps || (next - cur).abs() <= 1e-12 {
                break;
            }
            if batch == 1 && (next - range.expected).abs() >= (cur - range.expected).abs() {
                break;
            }
            cur = next;
        }
    }

    let verify = evaluate_js_probe_await(client, sid, VERIFY_ACTIVE_FILL_ASYNC_JS, deadline)
        .await
        .context("校验 range 控件最终值失败")?;
    if !verify.ok {
        bail!(
            "{}",
            verify
                .error
                .unwrap_or_else(|| "校验 range 控件最终值失败".to_owned())
        );
    }
    ensure!(!verify.bad_input, "range 控件填入后处于非法输入状态（badInput）");
    let actual_raw = verify.value.unwrap_or_default();
    let actual: f64 = actual_raw
        .trim()
        .parse()
        .with_context(|| format!("range 控件最终值不是有效数字: {actual_raw}"))?;
    if !actual.is_finite() || (actual - range.expected).abs() > eps {
        bail!(
            "range 控件最终值 {actual_raw} 与按 step 对齐后的预期值 {} 不一致",
            range.expected
        );
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedDatetimeValue {
    Empty,
    Date {
        year: u16,
        month: u8,
        day: u8,
    },
    Time {
        hour: u8,
        minute: u8,
        second: u8,
        millisecond: u16,
    },
    DateTimeLocal {
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        millisecond: u16,
    },
    Month {
        year: u16,
        month: u8,
    },
    Week {
        year: u16,
        week: u8,
    },
}

fn parse_fixed_ascii_digits(s: &str, expected_len: usize) -> Option<u32> {
    if s.len() != expected_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

const fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

const fn weeks_in_iso_year(year: u16) -> u8 {
    const fn dec31_dow(y: u32) -> u32 {
        (y + y / 4 - y / 100 + y / 400) % 7
    }
    let y = year as u32;
    if dec31_dow(y) == 4 || dec31_dow(y.saturating_sub(1)) == 3 {
        53
    } else {
        52
    }
}

fn parse_iso_date(raw: &str) -> Result<(u16, u8, u8)> {
    let b = raw.as_bytes();
    ensure!(
        raw.is_ascii() && b.len() == 10 && b[4] == b'-' && b[7] == b'-',
        "无效的 date 格式（需为 YYYY-MM-DD）: {}",
        truncate_chars(raw, 40)
    );
    let year = parse_fixed_ascii_digits(&raw[0..4], 4)
        .filter(|&y| (1..=9999).contains(&y))
        .with_context(|| format!("无效的年份: {}", truncate_chars(raw, 40)))?
        as u16;
    let month = parse_fixed_ascii_digits(&raw[5..7], 2)
        .filter(|&m| (1..=12).contains(&m))
        .with_context(|| format!("无效的月份: {}", truncate_chars(raw, 40)))?
        as u8;
    let max_day = days_in_month(year, month);
    let day = parse_fixed_ascii_digits(&raw[8..10], 2)
        .filter(|&d| (1..=u32::from(max_day)).contains(&d))
        .with_context(|| format!("无效的日期（超出当月天数）: {}", truncate_chars(raw, 40)))?
        as u8;
    Ok((year, month, day))
}

fn parse_iso_time(raw: &str) -> Result<(u8, u8, u8, u16)> {
    ensure!(
        raw.is_ascii(),
        "无效的 time 格式（需为 HH:MM 或 HH:MM:SS[.fff]）: {}",
        truncate_chars(raw, 40)
    );
    let parts: Vec<&str> = raw.split(':').collect();
    ensure!(
        parts.len() == 2 || parts.len() == 3,
        "无效的 time 格式（需为 HH:MM 或 HH:MM:SS[.fff]）: {}",
        truncate_chars(raw, 40)
    );
    let hour = parse_fixed_ascii_digits(parts[0], 2)
        .filter(|&h| h <= 23)
        .with_context(|| format!("无效的小时值: {}", truncate_chars(raw, 40)))?
        as u8;
    let minute = parse_fixed_ascii_digits(parts[1], 2)
        .filter(|&m| m <= 59)
        .with_context(|| format!("无效的分钟值: {}", truncate_chars(raw, 40)))?
        as u8;
    if parts.len() == 2 {
        return Ok((hour, minute, 0, 0));
    }
    let (sec_str, ms) = if let Some((s, frac)) = parts[2].split_once('.') {
        ensure!(
            (1..=3).contains(&frac.len()) && frac.bytes().all(|b| b.is_ascii_digit()),
            "无效的毫秒格式: {}",
            truncate_chars(raw, 40)
        );
        let parsed: u16 = frac
            .parse()
            .with_context(|| format!("无效的毫秒值: {}", truncate_chars(raw, 40)))?;
        let scaled = match frac.len() {
            1 => parsed * 100,
            2 => parsed * 10,
            _ => parsed,
        };
        (s, scaled)
    } else {
        (parts[2], 0)
    };
    let second = parse_fixed_ascii_digits(sec_str, 2)
        .filter(|&s| s <= 59)
        .with_context(|| format!("无效的秒值: {}", truncate_chars(raw, 40)))?
        as u8;
    Ok((hour, minute, second, ms))
}

fn parse_iso_month(raw: &str) -> Result<(u16, u8)> {
    let b = raw.as_bytes();
    ensure!(
        raw.is_ascii() && b.len() == 7 && b[4] == b'-',
        "无效的 month 格式（需为 YYYY-MM）: {}",
        truncate_chars(raw, 40)
    );
    let year = parse_fixed_ascii_digits(&raw[0..4], 4)
        .filter(|&y| (1..=9999).contains(&y))
        .with_context(|| format!("无效的年份: {}", truncate_chars(raw, 40)))?
        as u16;
    let month = parse_fixed_ascii_digits(&raw[5..7], 2)
        .filter(|&m| (1..=12).contains(&m))
        .with_context(|| format!("无效的月份: {}", truncate_chars(raw, 40)))?
        as u8;
    Ok((year, month))
}

fn parse_iso_week(raw: &str) -> Result<(u16, u8)> {
    let b = raw.as_bytes();
    ensure!(
        raw.is_ascii() && b.len() == 8 && &b[4..6] == b"-W",
        "无效的 week 格式（需为 YYYY-Www）: {}",
        truncate_chars(raw, 40)
    );
    let year = parse_fixed_ascii_digits(&raw[0..4], 4)
        .filter(|&y| (1..=9999).contains(&y))
        .with_context(|| format!("无效的年份: {}", truncate_chars(raw, 40)))?
        as u16;
    let max_week = weeks_in_iso_year(year);
    let week = parse_fixed_ascii_digits(&raw[6..8], 2)
        .filter(|&w| (1..=u32::from(max_week)).contains(&w))
        .with_context(|| {
            format!(
                "无效的 ISO 周数（{year} 年仅含 01..={max_week} 周）: {}",
                truncate_chars(raw, 40)
            )
        })? as u8;
    Ok((year, week))
}

fn parse_iso_datetime_value(input_type: &str, raw: &str) -> Result<ParsedDatetimeValue> {
    if raw.is_empty() {
        return Ok(ParsedDatetimeValue::Empty);
    }
    match input_type {
        "date" => {
            let (year, month, day) = parse_iso_date(raw)?;
            Ok(ParsedDatetimeValue::Date { year, month, day })
        }
        "time" => {
            let (hour, minute, second, millisecond) = parse_iso_time(raw)?;
            Ok(ParsedDatetimeValue::Time {
                hour,
                minute,
                second,
                millisecond,
            })
        }
        "datetime-local" => {
            let Some((date_part, time_part)) = raw.split_once('T') else {
                bail!(
                    "无效的 datetime-local 格式（需为 YYYY-MM-DDTHH:MM[:SS[.fff]]）: {}",
                    truncate_chars(raw, 40)
                );
            };
            let (year, month, day) = parse_iso_date(date_part)?;
            let (hour, minute, second, millisecond) = parse_iso_time(time_part)?;
            Ok(ParsedDatetimeValue::DateTimeLocal {
                year,
                month,
                day,
                hour,
                minute,
                second,
                millisecond,
            })
        }
        "month" => {
            let (year, month) = parse_iso_month(raw)?;
            Ok(ParsedDatetimeValue::Month { year, month })
        }
        "week" => {
            let (year, week) = parse_iso_week(raw)?;
            Ok(ParsedDatetimeValue::Week { year, week })
        }
        _ => bail!("不支持的日期时间输入类型: {input_type}"),
    }
}

fn datetime_values_match(
    input_type: &str,
    expected: &ParsedDatetimeValue,
    actual_raw: &str,
) -> bool {
    parse_iso_datetime_value(input_type, actual_raw).is_ok_and(|actual| actual == *expected)
}

#[derive(Debug, Clone)]
struct DatetimeShadowField {
    backend_node_id: i64,
    aria_valuemin: Option<i64>,
    aria_valuemax: Option<i64>,
}

fn collect_datetime_shadow_fields(
    node: &Value,
    fields: &mut HashMap<String, DatetimeShadowField>,
    ordered_ids: &mut Vec<i64>,
    depth: usize,
) {
    if depth >= 32 {
        return;
    }
    let mut pseudo_attr: Option<&str> = None;
    let mut aria_valuemin: Option<i64> = None;
    let mut aria_valuemax: Option<i64> = None;
    if let Some(attrs) = node.get("attributes").and_then(Value::as_array) {
        for pair in attrs.chunks_exact(2) {
            let Some(name) = pair[0].as_str() else {
                continue;
            };
            let Some(val) = pair[1].as_str() else {
                continue;
            };
            match name {
                "pseudo" => pseudo_attr = Some(val),
                "aria-valuemin" => aria_valuemin = val.trim().parse().ok(),
                "aria-valuemax" => aria_valuemax = val.trim().parse().ok(),
                _ => {}
            }
        }
    }
    let pseudo = pseudo_attr.or_else(|| node.get("pseudoIdentifier").and_then(Value::as_str));
    if let Some(pseudo_id) = pseudo
        && let Some(field_name) = pseudo_id
            .strip_prefix("-webkit-datetime-edit-")
            .and_then(|s| s.strip_suffix("-field"))
        && let Some(backend_node_id) = node
            .get("backendNodeId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0)
    {
        ordered_ids.push(backend_node_id);
        fields.entry(field_name.to_owned()).or_insert(DatetimeShadowField {
            backend_node_id,
            aria_valuemin,
            aria_valuemax,
        });
    }
    if let Some(shadow_roots) = node.get("shadowRoots").and_then(Value::as_array) {
        for child in shadow_roots {
            collect_datetime_shadow_fields(child, fields, ordered_ids, depth + 1);
        }
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_datetime_shadow_fields(child, fields, ordered_ids, depth + 1);
        }
    }
    if let Some(content_doc) = node.get("contentDocument") {
        collect_datetime_shadow_fields(content_doc, fields, ordered_ids, depth + 1);
    }
    if let Some(tpl) = node.get("templateContent") {
        collect_datetime_shadow_fields(tpl, fields, ordered_ids, depth + 1);
    }
}

fn extract_datetime_field_text(node: &Value) -> Option<&str> {
    node.get("children")
        .and_then(Value::as_array)?
        .iter()
        .find(|child| child.get("nodeType").and_then(Value::as_i64) == Some(3))
        .and_then(|child| child.get("nodeValue"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_datetime_field_value(node: &Value) -> Option<i64> {
    if let Some(attrs) = node.get("attributes").and_then(Value::as_array) {
        for pair in attrs.chunks_exact(2) {
            if pair[0].as_str() == Some("aria-valuenow")
                && let Some(val) = pair[1].as_str()
                && let Ok(parsed) = val.trim().parse::<i64>()
            {
                return Some(parsed);
            }
        }
    }
    extract_datetime_field_text(node).and_then(|txt| txt.parse::<i64>().ok())
}

async fn focus_datetime_shadow_field(
    client: &CdpClient,
    sid: Option<&str>,
    backend_node_id: i64,
    deadline: Instant,
) -> Result<()> {
    if client
        .call(
            sid,
            "DOM.focus",
            json!({ "backendNodeId": backend_node_id }),
            deadline,
        )
        .await
        .is_ok()
    {
        return Ok(());
    }

    let quads_res = client
        .call(
            sid,
            "DOM.getContentQuads",
            json!({ "backendNodeId": backend_node_id }),
            deadline,
        )
        .await
        .context("无法聚焦或获取日期时间子域坐标")?;
    let quads = quads_res
        .get("quads")
        .and_then(Value::as_array)
        .context("日期时间子域未返回有效坐标四边形")?;
    let (cx, cy) = quads
        .iter()
        .filter_map(Value::as_array)
        .filter(|q| q.len() == 8)
        .filter_map(|q| {
            let coords: Vec<f64> = q.iter().filter_map(Value::as_f64).collect();
            if coords.len() != 8 || !coords.iter().all(|v| v.is_finite()) {
                return None;
            }
            let min_x = coords[0].min(coords[2]).min(coords[4]).min(coords[6]);
            let max_x = coords[0].max(coords[2]).max(coords[4]).max(coords[6]);
            let min_y = coords[1].min(coords[3]).min(coords[5]).min(coords[7]);
            let max_y = coords[1].max(coords[3]).max(coords[5]).max(coords[7]);
            if (max_x - min_x) < 0.5 || (max_y - min_y) < 0.5 {
                return None;
            }
            let cx = (coords[0] + coords[2] + coords[4] + coords[6]) / 4.0;
            let cy = (coords[1] + coords[3] + coords[5] + coords[7]) / 4.0;
            Some((cx, cy))
        })
        .next()
        .context("日期时间子域未返回非退化坐标四边形")?;
    dispatch_cdp_mouse_click(client, sid, cx, cy, deadline)
        .await
        .context("点击日期时间子域失败")
}

async fn type_cdp_digits(
    client: &CdpClient,
    sid: Option<&str>,
    digits: &str,
    deadline: Instant,
) -> Result<()> {
    for b in digits.bytes() {
        ensure!(b.is_ascii_digit(), "内部错误：尝试输入非数字字符");
        let buf = [b];
        let key_str = std::str::from_utf8(&buf).expect("ASCII digit is valid UTF-8");
        dispatch_cdp_key(client, sid, &must_parse_cdp_key(key_str), deadline)
            .await
            .context("派发数字按键失败")?;
    }
    Ok(())
}

async fn fill_digit_shadow_field(
    client: &CdpClient,
    sid: Option<&str>,
    fields: &HashMap<String, DatetimeShadowField>,
    input_type: &str,
    field_name: &str,
    digits: &str,
    deadline: Instant,
) -> Result<()> {
    let field = fields
        .get(field_name)
        .with_context(|| format!("无法在 {input_type} 控件的 UA Shadow DOM 中定位 {field_name} 子域"))?;
    focus_datetime_shadow_field(client, sid, field.backend_node_id, deadline).await?;
    type_cdp_digits(client, sid, digits, deadline).await
}

async fn fill_month_shadow_field(
    client: &CdpClient,
    sid: Option<&str>,
    field: &DatetimeShadowField,
    month: u8,
    deadline: Instant,
) -> Result<()> {
    focus_datetime_shadow_field(client, sid, field.backend_node_id, deadline).await?;
    type_cdp_digits(client, sid, &format!("{month:02}"), deadline).await?;

    let described = client
        .call(
            sid,
            "DOM.describeNode",
            json!({ "backendNodeId": field.backend_node_id, "depth": 1 }),
            deadline,
        )
        .await
        .context("读取 month 子域输入状态失败")?;
    let node = described.get("node");
    let current = node.and_then(extract_datetime_field_value);
    if current == Some(i64::from(month)) {
        return Ok(());
    }
    let has_numeric_text = node
        .and_then(extract_datetime_field_text)
        .is_some_and(|txt| txt.bytes().all(|b| b.is_ascii_digit()));
    if current.is_some() && has_numeric_text {
        return Ok(());
    }

    // Symbolic month fields (e.g. en-US <input type="month">) ignore digit keys; step from empty.
    focus_datetime_shadow_field(client, sid, field.backend_node_id, deadline).await?;
    dispatch_cdp_key(client, sid, &must_parse_cdp_key("Backspace"), deadline).await?;
    let (key_name, count) = if month <= 6 {
        ("ArrowUp", usize::from(month))
    } else {
        ("ArrowDown", usize::from(13 - month))
    };
    let spec = must_parse_cdp_key(key_name);
    for _ in 0..count {
        dispatch_cdp_key(client, sid, &spec, deadline).await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fill_date_shadow_fields(
    client: &CdpClient,
    sid: Option<&str>,
    fields: &HashMap<String, DatetimeShadowField>,
    input_type: &str,
    year: u16,
    month: u8,
    day: u8,
    deadline: Instant,
) -> Result<()> {
    fill_digit_shadow_field(
        client,
        sid,
        fields,
        input_type,
        "year",
        &format!("{year:04}"),
        deadline,
    )
    .await?;
    let month_field = fields
        .get("month")
        .with_context(|| format!("无法在 {input_type} 控件的 UA Shadow DOM 中定位 month 子域"))?;
    fill_month_shadow_field(client, sid, month_field, month, deadline).await?;
    fill_digit_shadow_field(
        client,
        sid,
        fields,
        input_type,
        "day",
        &format!("{day:02}"),
        deadline,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fill_time_shadow_fields(
    client: &CdpClient,
    sid: Option<&str>,
    fields: &HashMap<String, DatetimeShadowField>,
    hour: u8,
    minute: u8,
    second: u8,
    millisecond: u16,
    deadline: Instant,
) -> Result<()> {
    let hour_field = fields
        .get("hour")
        .context("无法在时间控件的 UA Shadow DOM 中定位 hour 子域")?;
    let minute_field = fields
        .get("minute")
        .context("无法在时间控件的 UA Shadow DOM 中定位 minute 子域")?;

    if second > 0 && !fields.contains_key("second") {
        bail!("当前时间控件未启用秒级输入（缺少 second 子域），无法填入非零秒值");
    }
    if millisecond > 0 && !fields.contains_key("millisecond") {
        bail!("当前时间控件未启用毫秒级输入（缺少 millisecond 子域），无法填入非零毫秒值");
    }

    let has_ampm = fields.contains_key("ampm");
    let (hour_digits, is_pm_opt) = match (hour_field.aria_valuemin, hour_field.aria_valuemax, has_ampm) {
        (Some(1), Some(12), _) => {
            let is_pm = hour >= 12;
            let h12 = match hour % 12 {
                0 => 12,
                h => h,
            };
            (format!("{h12:02}"), Some(is_pm))
        }
        (Some(0), Some(11), _) => {
            let is_pm = hour >= 12;
            (format!("{:02}", hour % 12), Some(is_pm))
        }
        (_, _, true) => {
            let is_pm = hour >= 12;
            let h12 = match hour % 12 {
                0 => 12,
                h => h,
            };
            (format!("{h12:02}"), Some(is_pm))
        }
        (Some(1), Some(24), false) => {
            let h24 = if hour == 0 { 24 } else { hour };
            (format!("{h24:02}"), None)
        }
        _ => (format!("{hour:02}"), None),
    };

    focus_datetime_shadow_field(client, sid, hour_field.backend_node_id, deadline).await?;
    type_cdp_digits(client, sid, &hour_digits, deadline).await?;

    focus_datetime_shadow_field(client, sid, minute_field.backend_node_id, deadline).await?;
    type_cdp_digits(client, sid, &format!("{minute:02}"), deadline).await?;

    if let Some(sec_field) = fields.get("second") {
        focus_datetime_shadow_field(client, sid, sec_field.backend_node_id, deadline).await?;
        type_cdp_digits(client, sid, &format!("{second:02}"), deadline).await?;
    }
    if let Some(ms_field) = fields.get("millisecond") {
        focus_datetime_shadow_field(client, sid, ms_field.backend_node_id, deadline).await?;
        type_cdp_digits(client, sid, &format!("{millisecond:03}"), deadline).await?;
    }
    if let (Some(ampm_field), Some(is_pm)) = (fields.get("ampm"), is_pm_opt) {
        focus_datetime_shadow_field(client, sid, ampm_field.backend_node_id, deadline).await?;
        dispatch_cdp_key(client, sid, &must_parse_cdp_key("Backspace"), deadline).await?;
        let key_name = if is_pm { "ArrowDown" } else { "ArrowUp" };
        dispatch_cdp_key(client, sid, &must_parse_cdp_key(key_name), deadline).await?;
    }
    Ok(())
}

async fn execute_datetime_fill(
    client: &CdpClient,
    sid: Option<&str>,
    input_type: &str,
    value: &str,
    has_existing: bool,
    deadline: Instant,
) -> Result<()> {
    let parsed = parse_iso_datetime_value(input_type, value)?;

    let eval_res = client
        .call(
            sid,
            "Runtime.evaluate",
            json!({
                "expression": "window.__avaloonActiveFillEl",
                "returnByValue": false,
            }),
            deadline,
        )
        .await
        .context("获取日期时间控件远程对象失败")?;

    let Some(object_id) = eval_res
        .get("result")
        .and_then(|r| r.get("objectId"))
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        bail!("无法获取 input[{input_type}] 的远程对象句柄");
    };

    let describe_res = client
        .call(
            sid,
            "DOM.describeNode",
            json!({
                "objectId": object_id,
                "depth": -1,
                "pierce": true,
            }),
            deadline,
        )
        .await;
    let release_deadline = (Instant::now() + Duration::from_millis(200)).min(deadline);
    if release_deadline > Instant::now() {
        let _ = client
            .call(
                sid,
                "Runtime.releaseObject",
                json!({ "objectId": object_id }),
                release_deadline,
            )
            .await;
    }

    let described = describe_res.context("穿透查询日期时间控件 UA Shadow DOM 失败")?;

    let mut fields = HashMap::new();
    let mut ordered_ids = Vec::new();
    if let Some(root_node) = described.get("node") {
        collect_datetime_shadow_fields(root_node, &mut fields, &mut ordered_ids, 0);
    }

    if ordered_ids.is_empty() {
        bail!("未能在 input[{input_type}] 的 UA Shadow DOM 中找到可编辑日期时间子域");
    }

    if has_existing || matches!(parsed, ParsedDatetimeValue::Empty) {
        let backspace = must_parse_cdp_key("Backspace");
        for &node_id in &ordered_ids {
            focus_datetime_shadow_field(client, sid, node_id, deadline).await?;
            dispatch_cdp_key(client, sid, &backspace, deadline).await?;
        }
    }

    match &parsed {
        ParsedDatetimeValue::Empty => {}
        ParsedDatetimeValue::Date { year, month, day } => {
            fill_date_shadow_fields(client, sid, &fields, "date", *year, *month, *day, deadline)
                .await?;
        }
        ParsedDatetimeValue::Time {
            hour,
            minute,
            second,
            millisecond,
        } => {
            fill_time_shadow_fields(
                client,
                sid,
                &fields,
                *hour,
                *minute,
                *second,
                *millisecond,
                deadline,
            )
            .await?;
        }
        ParsedDatetimeValue::DateTimeLocal {
            year,
            month,
            day,
            hour,
            minute,
            second,
            millisecond,
        } => {
            fill_date_shadow_fields(
                client,
                sid,
                &fields,
                "datetime-local",
                *year,
                *month,
                *day,
                deadline,
            )
            .await?;
            fill_time_shadow_fields(
                client,
                sid,
                &fields,
                *hour,
                *minute,
                *second,
                *millisecond,
                deadline,
            )
            .await?;
        }
        ParsedDatetimeValue::Month { year, month } => {
            fill_digit_shadow_field(
                client,
                sid,
                &fields,
                "month",
                "year",
                &format!("{year:04}"),
                deadline,
            )
            .await?;
            let month_field = fields
                .get("month")
                .context("无法在 month 控件的 UA Shadow DOM 中定位 month 子域")?;
            fill_month_shadow_field(client, sid, month_field, *month, deadline).await?;
        }
        ParsedDatetimeValue::Week { year, week } => {
            fill_digit_shadow_field(
                client,
                sid,
                &fields,
                "week",
                "year",
                &format!("{year:04}"),
                deadline,
            )
            .await?;
            fill_digit_shadow_field(
                client,
                sid,
                &fields,
                "week",
                "week",
                &format!("{week:02}"),
                deadline,
            )
            .await?;
        }
    }

    let verify = evaluate_js_probe_await(client, sid, VERIFY_ACTIVE_FILL_ASYNC_JS, deadline)
        .await
        .context("校验日期时间控件最终值失败")?;
    if !verify.ok {
        bail!(
            "{}",
            verify
                .error
                .unwrap_or_else(|| "校验日期时间控件最终值失败".to_owned())
        );
    }
    ensure!(
        !verify.bad_input,
        "input[{input_type}] 填入后处于非法输入状态（badInput）"
    );
    let actual = verify.value.unwrap_or_default();
    if !datetime_values_match(input_type, &parsed, &actual) {
        bail!("input[{input_type}] 最终值 \"{actual}\" 与预期值 \"{value}\" 不一致");
    }
    Ok(())
}

async fn settle_action_frames(client: &CdpClient, sid: Option<&str>, deadline: Instant) {
    let settle_deadline = (Instant::now() + Duration::from_millis(300)).min(deadline);
    if settle_deadline <= Instant::now() {
        return;
    }
    let _ = client
        .call(
            sid,
            "Runtime.evaluate",
            json!({
                "expression": SETTLE_ACTION_FRAMES_JS,
                "awaitPromise": true,
                "returnByValue": true,
            }),
            settle_deadline,
        )
        .await;
}

async fn execute_cdp_actions(
    client: &CdpClient,
    sid: Option<&str>,
    actions: &[CanvasRenderAction],
    action_deadline: Instant,
) -> (Vec<CanvasActionStepResult>, bool) {
    let mut results = Vec::with_capacity(actions.len());
    let mut timed_out = false;

    for (index, action) in actions.iter().enumerate() {
        if Instant::now() >= action_deadline {
            timed_out = true;
            results.push(CanvasActionStepResult {
                index,
                action: action.kind,
                ok: false,
                target: None,
                error: Some("交互动作执行超过总超时预算".to_owned()),
            });
            break;
        }

        let (step_res, step_timed_out) =
            execute_single_cdp_action(client, sid, index, action, action_deadline).await;
        if step_timed_out {
            timed_out = true;
        }
        let ok = step_res.ok;
        results.push(step_res);
        if !ok {
            break;
        }
        settle_action_frames(client, sid, action_deadline).await;
    }

    (results, timed_out)
}

#[allow(clippy::too_many_arguments)]
async fn eval_action_probe(
    client: &CdpClient,
    sid: Option<&str>,
    index: usize,
    action: CanvasRenderActionKind,
    js: &str,
    eval_err_prefix: &str,
    fallback_err: &str,
    deadline: Instant,
) -> std::result::Result<JsActionProbe, (CanvasActionStepResult, bool)> {
    let probe = match evaluate_js_probe(client, sid, js, deadline).await {
        Ok(p) => p,
        Err(err) => {
            return Err((
                CanvasActionStepResult {
                    index,
                    action,
                    ok: false,
                    target: None,
                    error: Some(truncate_chars(&format!("{eval_err_prefix}: {err}"), 240)),
                },
                Instant::now() >= deadline,
            ));
        }
    };
    if !probe.ok {
        let msg = probe.error.as_deref().unwrap_or(fallback_err);
        return Err((
            CanvasActionStepResult {
                index,
                action,
                ok: false,
                target: probe.target,
                error: Some(truncate_chars(msg.trim(), 240)),
            },
            false,
        ));
    }
    Ok(probe)
}

async fn execute_single_cdp_action(
    client: &CdpClient,
    sid: Option<&str>,
    index: usize,
    action: &CanvasRenderAction,
    deadline: Instant,
) -> (CanvasActionStepResult, bool) {
    let fail = |target: Option<String>, msg: String| CanvasActionStepResult {
        index,
        action: action.kind,
        ok: false,
        target,
        error: Some(truncate_chars(msg.trim(), 240)),
    };
    let pass = |target: Option<String>| CanvasActionStepResult {
        index,
        action: action.kind,
        ok: true,
        target,
        error: None,
    };

    match action.kind {
        CanvasRenderActionKind::Click | CanvasRenderActionKind::Hover => {
            let is_click = action.kind == CanvasRenderActionKind::Click;
            let js = build_point_action_js(action, action.kind.as_str(), is_click);
            let probe = match eval_action_probe(
                client,
                sid,
                index,
                action.kind,
                &js,
                "定位元素失败",
                "未找到可操作目标元素",
                deadline,
            )
            .await
            {
                Ok(p) => p,
                Err(res) => return res,
            };
            let (Some(x), Some(y)) = (probe.x, probe.y) else {
                return (fail(probe.target, "无法计算目标元素视口坐标".to_owned()), false);
            };
            if !x.is_finite() || !y.is_finite() {
                return (fail(probe.target, "目标元素视口坐标无效".to_owned()), false);
            }
            let dispatch_res = if is_click {
                dispatch_cdp_mouse_click(client, sid, x, y, deadline).await
            } else {
                dispatch_cdp_mouse_move(client, sid, x, y, deadline).await
            };
            if let Err(err) = dispatch_res {
                return (
                    fail(probe.target, err.to_string()),
                    Instant::now() >= deadline,
                );
            }
            (pass(probe.target), false)
        }
        CanvasRenderActionKind::Fill => {
            let value = action.value.as_deref().unwrap_or("");
            let js = build_prepare_fill_js(action, value);
            let probe = match eval_action_probe(
                client,
                sid,
                index,
                action.kind,
                &js,
                "准备输入框失败",
                "无法填充目标输入框",
                deadline,
            )
            .await
            {
                Ok(p) => p,
                Err(res) => return res,
            };
            let fill_res = match probe.mode.as_deref() {
                Some("text") => {
                    execute_text_fill(client, sid, value, probe.has_existing, deadline).await
                }
                Some("range") => match (probe.x, probe.y, probe.range.as_ref()) {
                    (Some(x), Some(y), Some(range)) if x.is_finite() && y.is_finite() => {
                        execute_range_fill(client, sid, x, y, range, deadline).await
                    }
                    _ => Err(anyhow!("无法获取 range 控件滑轨参数")),
                },
                Some("datetime") => {
                    let input_type = probe.input_type.as_deref().unwrap_or("");
                    execute_datetime_fill(
                        client,
                        sid,
                        input_type,
                        value,
                        probe.has_existing,
                        deadline,
                    )
                    .await
                }
                other => Err(anyhow!(
                    "不支持的输入填充模式: {}",
                    other.unwrap_or("unknown")
                )),
            };
            match fill_res {
                Ok(()) => (pass(probe.target), false),
                Err(err) => {
                    let timed_out = Instant::now() >= deadline;
                    cleanup_active_fill_el(client, sid, deadline).await;
                    (fail(probe.target, err.to_string()), timed_out)
                }
            }
        }
        CanvasRenderActionKind::Select => {
            let value = action.value.as_deref().unwrap_or("");
            let js = build_select_action_js(action, value);
            let probe = match eval_action_probe(
                client,
                sid,
                index,
                action.kind,
                &js,
                "选择下拉项失败",
                "无法选中目标选项",
                deadline,
            )
            .await
            {
                Ok(p) => p,
                Err(res) => return res,
            };
            (pass(probe.target), false)
        }
        CanvasRenderActionKind::Press => {
            let key_raw = action.key.as_deref().unwrap_or("");
            let key_spec = match parse_cdp_key_spec(key_raw) {
                Ok(spec) => spec,
                Err(err) => return (fail(None, err.to_string()), false),
            };
            let has_locator =
                action.element_ref.is_some() || action.text.is_some() || action.selector.is_some();
            let target = if has_locator {
                let js = build_focus_action_js(action);
                match eval_action_probe(
                    client,
                    sid,
                    index,
                    action.kind,
                    &js,
                    "聚焦按键目标失败",
                    "未找到按键目标元素",
                    deadline,
                )
                .await
                {
                    Ok(p) => p.target,
                    Err(res) => return res,
                }
            } else {
                client
                    .call(
                        sid,
                        "Runtime.evaluate",
                        json!({
                            "expression": REFRESH_REFS_ACTIVE_TARGET_JS,
                            "returnByValue": true,
                        }),
                        deadline,
                    )
                    .await
                    .ok()
                    .and_then(|v| {
                        v.get("result")
                            .and_then(|r| r.get("value"))
                            .and_then(|val| val.get("target"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
            };
            if let Err(err) = dispatch_cdp_key(client, sid, &key_spec, deadline).await {
                return (
                    fail(target, format!("派发键盘按键失败: {err}")),
                    Instant::now() >= deadline,
                );
            }
            (pass(target), false)
        }
        CanvasRenderActionKind::Scroll => {
            let js = build_scroll_action_js(action);
            let probe = match eval_action_probe(
                client,
                sid,
                index,
                action.kind,
                &js,
                "滚动操作失败",
                "滚动目标不可用",
                deadline,
            )
            .await
            {
                Ok(p) => p,
                Err(res) => return res,
            };
            (pass(probe.target), false)
        }
        CanvasRenderActionKind::Wait => {
            let has_condition = action.text.is_some() || action.selector.is_some();
            if !has_condition {
                let wait_ms = action.ms.unwrap_or(0);
                let target_dur = Duration::from_millis(wait_ms);
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining < target_dur {
                    if !remaining.is_zero() {
                        time::sleep(remaining).await;
                    }
                    return (
                        fail(
                            Some(format!("{wait_ms}ms")),
                            "等待超过交互总超时预算".to_owned(),
                        ),
                        true,
                    );
                }
                time::sleep(target_dur).await;
                return (pass(Some(format!("{wait_ms}ms"))), false);
            }

            let timeout_ms = action.ms.unwrap_or(DEFAULT_CONDITION_WAIT_MS);
            let wait_deadline = (Instant::now() + Duration::from_millis(timeout_ms)).min(deadline);
            let js = build_wait_probe_js(action);
            let mut last_err = "目标元素尚未出现".to_owned();

            loop {
                match evaluate_js_probe(client, sid, &js, wait_deadline.max(Instant::now() + Duration::from_millis(100)).min(deadline)).await {
                    Ok(probe) if probe.ok => {
                        return (pass(probe.target), false);
                    }
                    Ok(probe) => {
                        if let Some(err) = probe.error {
                            last_err = err;
                        }
                    }
                    Err(err) => {
                        last_err = err.to_string();
                    }
                }

                let now_inst = Instant::now();
                if now_inst >= wait_deadline {
                    let hit_global = now_inst >= deadline;
                    return (
                        fail(None, format!("等待超时: {last_err}")),
                        hit_global,
                    );
                }
                let sleep_for = WAIT_POLL_INTERVAL.min(wait_deadline.saturating_duration_since(now_inst));
                if !sleep_for.is_zero() {
                    time::sleep(sleep_for).await;
                }
            }
        }
    }
}

struct PageReadyOutcome {
    timed_out: bool,
    page_ready: bool,
    fatal_runtime_error: bool,
}

async fn wait_for_page_ready(
    client: &CdpClient,
    wait_for_bridge_ready: bool,
    is_mermaid_live: bool,
    ready_deadline: Instant,
) -> PageReadyOutcome {
    let mut notify_rx = client.notify_rx.clone();
    let mut ready_seen_at: Option<Instant> = None;
    let mut fatal_seen_at: Option<Instant> = None;
    let post_ready_grace = Duration::from_millis(1_500);
    let post_fatal_grace = if is_mermaid_live {
        Duration::from_millis(150)
    } else {
        Duration::from_millis(600)
    };

    loop {
        let _ = notify_rx.borrow_and_update();
        let (bridge_ready, load_fired, fatal_err, disconnected) = {
            let guard = client.telemetry.lock().expect("telemetry lock poisoned");
            (
                guard.bridge_ready,
                guard.load_fired,
                guard.fatal_runtime_error,
                guard.disconnected,
            )
        };

        if disconnected {
            return PageReadyOutcome {
                timed_out: true,
                page_ready: false,
                fatal_runtime_error: fatal_err,
            };
        }

        let now_inst = Instant::now();
        if !wait_for_bridge_ready {
            if load_fired {
                return PageReadyOutcome {
                    timed_out: false,
                    page_ready: true,
                    fatal_runtime_error: fatal_err,
                };
            }
        } else {
            if bridge_ready && load_fired {
                return PageReadyOutcome {
                    timed_out: false,
                    page_ready: true,
                    fatal_runtime_error: fatal_err,
                };
            }
            if bridge_ready {
                let first = *ready_seen_at.get_or_insert(now_inst);
                if now_inst.saturating_duration_since(first) >= post_ready_grace {
                    return PageReadyOutcome {
                        timed_out: false,
                        page_ready: true,
                        fatal_runtime_error: fatal_err,
                    };
                }
            }
            if fatal_err {
                let first = *fatal_seen_at.get_or_insert(now_inst);
                if now_inst.saturating_duration_since(first) >= post_fatal_grace {
                    return PageReadyOutcome {
                        timed_out: false,
                        page_ready: bridge_ready,
                        fatal_runtime_error: true,
                    };
                }
            }
        }

        if now_inst >= ready_deadline {
            return PageReadyOutcome {
                timed_out: true,
                page_ready: if wait_for_bridge_ready {
                    bridge_ready
                } else {
                    load_fired
                },
                fatal_runtime_error: fatal_err,
            };
        }

        let mut next_wake = ready_deadline;
        if let Some(t) = ready_seen_at {
            next_wake = next_wake.min(t + post_ready_grace);
        }
        if let Some(t) = fatal_seen_at {
            next_wake = next_wake.min(t + post_fatal_grace);
        }

        let wait_dur = next_wake.saturating_duration_since(Instant::now());
        if wait_dur.is_zero() {
            continue;
        }
        if let Ok(Err(_)) = time::timeout(wait_dur, notify_rx.changed()).await {
            return PageReadyOutcome {
                timed_out: true,
                page_ready: false,
                fatal_runtime_error: fatal_err,
            };
        }
    }
}

struct EncodedScreenshot {
    width: u32,
    height: u32,
    jpeg_bytes: Vec<u8>,
    pixel_blank: bool,
}

fn theme_background_rgb(theme: CanvasTheme) -> (u8, u8, u8) {
    match theme {
        CanvasTheme::Light => (0xf6, 0xf5, 0xf1),
        CanvasTheme::Dark => (0x14, 0x15, 0x14),
    }
}

fn flatten_image_to_rgb(img: DynamicImage, theme: CanvasTheme) -> RgbImage {
    if !img.color().has_alpha() {
        return img.into_rgb8();
    }
    let (bg_r, bg_g, bg_b) = theme_background_rgb(theme);
    let rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);
    for (src, dst) in rgba.pixels().zip(rgb.pixels_mut()) {
        let [r, g, b, a] = src.0;
        let alpha = u16::from(a);
        let inv = 255 - alpha;
        let blend = |fg: u8, bg: u8| ((u16::from(fg) * alpha + u16::from(bg) * inv) / 255) as u8;
        *dst = Rgb([blend(r, bg_r), blend(g, bg_g), blend(b, bg_b)]);
    }
    rgb
}

fn is_rgb_blank(rgb: &RgbImage) -> bool {
    let mut pixels = rgb.pixels();
    let Some(first) = pixels.next() else {
        return true;
    };
    let [r0, g0, b0] = first.0;
    let mut differing = 0usize;
    for px in pixels {
        let [r, g, b] = px.0;
        if r.abs_diff(r0) > 3 || g.abs_diff(g0) > 3 || b.abs_diff(b0) > 3 {
            differing += 1;
            if differing >= 16 {
                return false;
            }
        }
    }
    true
}

fn encode_jpeg_with_quality(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .encode_image(rgb)
        .context("编码画布 JPEG 截图失败")?;
    Ok(out)
}

fn compress_screenshot_png(png_bytes: &[u8], theme: CanvasTheme) -> Result<EncodedScreenshot> {
    ensure!(!png_bytes.is_empty(), "截图数据为空");
    let mut reader = ImageReader::with_format(Cursor::new(png_bytes), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let decoded = reader.decode().context("解码 PNG 截图失败")?;
    let full_rgb = flatten_image_to_rgb(decoded, theme);
    let pixel_blank = is_rgb_blank(&full_rgb);

    let mut current = DynamicImage::ImageRgb8(full_rgb);
    if current.width() > MAX_SNAPSHOT_EDGE || current.height() > MAX_SNAPSHOT_EDGE {
        current = current.resize(MAX_SNAPSHOT_EDGE, MAX_SNAPSHOT_EDGE, FilterType::Triangle);
    }

    for scale_step in 0..4 {
        let owned_rgb;
        let rgb = match &current {
            DynamicImage::ImageRgb8(rgb) => rgb,
            _ => {
                owned_rgb = current.to_rgb8();
                &owned_rgb
            }
        };
        for quality in [84u8, 74, 64, 52, 42, 32] {
            let jpeg = encode_jpeg_with_quality(rgb, quality)?;
            if !jpeg.is_empty() && jpeg.len() <= MAX_SNAPSHOT_IMAGE_BYTES {
                return Ok(EncodedScreenshot {
                    width: rgb.width(),
                    height: rgb.height(),
                    jpeg_bytes: jpeg,
                    pixel_blank,
                });
            }
        }
        if scale_step < 3 {
            let next_w = ((current.width() as f64) * 0.8).round().max(64.0) as u32;
            let next_h = ((current.height() as f64) * 0.8).round().max(64.0) as u32;
            current = current.resize(next_w, next_h, FilterType::Triangle);
        }
    }

    bail!("压缩后的画布截图仍超过 512 KiB 上限")
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_owned();
    }
    raw.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain_outbound(rx: &mut mpsc::UnboundedReceiver<Message>) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            if let Message::Text(text) = msg {
                out.push(serde_json::from_str(text.as_str()).expect("valid JSON command"));
            }
        }
        out
    }

    #[test]
    fn primary_target_attached_event_before_reply_captures_primary_session() {
        let next_id = Arc::new(AtomicU64::new(1));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(CdpPendingState::default()));
        let telemetry = Mutex::new(PageTelemetry::new(false, None));
        telemetry
            .lock()
            .expect("telemetry lock")
            .primary_target_id = Some("target-primary".to_owned());
        let (notify_tx, _notify_rx) = watch::channel(0u64);

        handle_cdp_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "session-primary",
                "targetInfo": { "targetId": "target-primary", "type": "page" },
                "waitingForDebugger": false,
            }),
            None,
            "",
            &next_id,
            &tx,
            &pending,
            &telemetry,
            &notify_tx,
        );

        let sent = drain_outbound(&mut rx);
        assert!(sent.is_empty(), "primary attach must not emit close/detach: {sent:?}");
        let guard = telemetry.lock().expect("telemetry lock");
        assert_eq!(guard.primary_session_id.as_deref(), Some("session-primary"));
        assert!(!guard.blocked_sessions.contains("session-primary"));
    }

    #[test]
    fn duplicate_primary_target_attach_detaches_without_closing_target() {
        let next_id = Arc::new(AtomicU64::new(1));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(CdpPendingState::default()));
        let telemetry = Mutex::new(PageTelemetry::new(false, None));
        {
            let mut guard = telemetry.lock().expect("telemetry lock");
            guard.primary_target_id = Some("target-primary".to_owned());
            guard.primary_session_id = Some("session-primary".to_owned());
        }
        let (notify_tx, _notify_rx) = watch::channel(0u64);

        handle_cdp_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "session-dup",
                "targetInfo": { "targetId": "target-primary", "type": "page" },
                "waitingForDebugger": true,
            }),
            None,
            "",
            &next_id,
            &tx,
            &pending,
            &telemetry,
            &notify_tx,
        );

        let sent = drain_outbound(&mut rx);
        assert_eq!(sent.len(), 2, "expected resume + detach, got {sent:?}");
        assert_eq!(sent[0]["method"], "Runtime.runIfWaitingForDebugger");
        assert_eq!(sent[0]["sessionId"], "session-dup");
        assert_eq!(sent[1]["method"], "Target.detachFromTarget");
        assert_eq!(sent[1]["params"]["sessionId"], "session-dup");
        let guard = telemetry.lock().expect("telemetry lock");
        assert_eq!(guard.primary_session_id.as_deref(), Some("session-primary"));
        assert!(!guard.blocked_sessions.contains("session-dup"));
    }

    #[test]
    fn foreign_page_target_is_blocked_and_closed() {
        let next_id = Arc::new(AtomicU64::new(1));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(CdpPendingState::default()));
        let telemetry = Mutex::new(PageTelemetry::new(false, None));
        {
            let mut guard = telemetry.lock().expect("telemetry lock");
            guard.primary_target_id = Some("target-primary".to_owned());
            guard.primary_session_id = Some("session-primary".to_owned());
        }
        let (notify_tx, _notify_rx) = watch::channel(0u64);

        handle_cdp_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "session-popup",
                "targetInfo": { "targetId": "target-popup", "type": "page" },
                "waitingForDebugger": false,
            }),
            None,
            "",
            &next_id,
            &tx,
            &pending,
            &telemetry,
            &notify_tx,
        );

        let sent = drain_outbound(&mut rx);
        assert_eq!(sent.len(), 2, "expected Fetch.enable + Target.closeTarget: {sent:?}");
        assert_eq!(sent[0]["method"], "Fetch.enable");
        assert_eq!(sent[0]["sessionId"], "session-popup");
        assert_eq!(sent[1]["method"], "Target.closeTarget");
        assert_eq!(sent[1]["params"]["targetId"], "target-popup");
        assert!(
            telemetry
                .lock()
                .expect("telemetry lock")
                .blocked_sessions
                .contains("session-popup")
        );
    }

    #[test]
    fn primary_session_detach_fails_pending_calls_immediately() {
        let next_id = Arc::new(AtomicU64::new(1));
        let (tx, _rx) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(CdpPendingState::default()));
        let telemetry = Mutex::new(PageTelemetry::new(false, None));
        {
            let mut guard = telemetry.lock().expect("telemetry lock");
            guard.primary_target_id = Some("target-primary".to_owned());
            guard.primary_session_id = Some("session-primary".to_owned());
        }
        let (notify_tx, notify_rx) = watch::channel(0u64);

        let (_id1, mut rx1) = send_cdp_command_with_reply(
            &next_id,
            &tx,
            &pending,
            Some("session-primary"),
            "Emulation.setDeviceMetricsOverride",
            json!({}),
        )
        .expect("enqueue primary command");
        let (_id2, mut rx2) = send_cdp_command_with_reply(
            &next_id,
            &tx,
            &pending,
            None,
            "Target.getTargets",
            json!({}),
        )
        .expect("enqueue browser command");

        handle_cdp_event(
            "Inspector.detached",
            &json!({ "reason": "Render process gone." }),
            Some("session-primary"),
            "",
            &next_id,
            &tx,
            &pending,
            &telemetry,
            &notify_tx,
        );

        let err = rx1
            .try_recv()
            .expect("primary call must fail immediately")
            .expect_err("expected detach error");
        assert!(
            err.to_string().contains("Render process gone."),
            "unexpected error: {err}"
        );
        assert!(rx2.try_recv().is_err(), "browser-level call should remain pending");
        assert!(telemetry.lock().expect("telemetry lock").disconnected);
        assert_ne!(*notify_rx.borrow(), 0);

        let follow_up = send_cdp_command_with_reply(
            &next_id,
            &tx,
            &pending,
            Some("session-primary"),
            "Page.navigate",
            json!({}),
        );
        assert!(follow_up.is_err(), "detached session must reject new calls");
    }

    #[tokio::test]
    async fn headless_browser_renders_desktop_mobile_and_full_page() {
        let Ok(browser_path) = resolve_headless_browser_path() else {
            return;
        };
        let html = r#"<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8"><style>
body { margin: 0; font-family: sans-serif; background: #f6f5f1; color: #1e201f; }
.card { margin: 24px; padding: 24px; border-radius: 12px; background: #ffffff; border: 1px solid #d4d3cb; }
.tall { height: 1400px; background: linear-gradient(#e3efef, #f6f5f1); }
</style></head>
<body>
  <div class="card"><h1>Prototype Render Check</h1><button id="act">Apply</button></div>
  <div class="tall"></div>
</body>
</html>"#;

        let mut bridge_context = CanvasBridgeContext::default();
        bridge_context.canvas_id = "test-canvas".to_owned();
        bridge_context.slug = "render-smoke".to_owned();
        bridge_context.title = "Render Smoke".to_owned();
        bridge_context.kind = CanvasKind::Html;
        bridge_context.version = 1;
        bridge_context.theme = CanvasTheme::Light;
        bridge_context.view_mode = CanvasViewSurface::Stage;
        bridge_context.read_only = true;

        for (viewport, full_page) in [
            (CanvasRenderViewport::Desktop, true),
            (CanvasRenderViewport::Mobile, true),
            (CanvasRenderViewport::Desktop, false),
        ] {
            let SandboxPreparation::Ready(doc) = prepare_sandbox_document(
                CanvasKind::Html,
                html,
                None,
                None,
                true,
                None,
                CanvasTheme::Light,
                viewport,
            ) else {
                panic!("expected ready HTML sandbox document");
            };
            let deadline = Instant::now() + RENDER_TOTAL_TIMEOUT;
            let out = render_with_headless_browser(
                &browser_path,
                doc,
                &bridge_context,
                None,
                CanvasTheme::Light,
                viewport,
                full_page,
                CdpRenderMode::ReadOnly,
                RENDER_TOTAL_TIMEOUT,
                deadline,
            )
            .await
            .unwrap_or_else(|err| {
                panic!("render failed for viewport={viewport}, full_page={full_page}: {err:#}")
            });

            let encoded =
                compress_screenshot_png(&out.png_bytes, CanvasTheme::Light).expect("compress png");
            let (expected_w, expected_h) = viewport.dimensions();
            assert_eq!(out.diagnostics.viewport_width, expected_w);
            assert_eq!(out.diagnostics.viewport_height, expected_h);
            assert!(!out.diagnostics.timed_out, "viewport={viewport} full_page={full_page}");
            assert_eq!(out.diagnostics.failed_resources, 0, "viewport={viewport} full_page={full_page}");
            assert!(out.page_ready, "page_ready must remain true after render");
            assert!(!encoded.pixel_blank, "rendered prototype should not be blank");
            assert!(!encoded.jpeg_bytes.is_empty());
        }
    }
}
