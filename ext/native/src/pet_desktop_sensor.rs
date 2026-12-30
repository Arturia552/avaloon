//! Windows Win32 desktop sensor (`PetDesktopSensor`) for floating pet awareness.
//!
//! Exposes a lightweight synchronous poll snapshot covering global cursor position,
//! active foreground window frame bounds, fullscreen distraction detection, and
//! genuine OS user idle time. Non-Windows targets return a safe unavailable stub.

use nsh_core::prelude::{JsObject, module};

/// Maximum Unicode characters retained for foreground window short title.
#[cfg(windows)]
const MAX_WINDOW_TITLE_CHARS: usize = 64;

/// Bounding rectangle and status of the active OS foreground window in logical points.
#[derive(Clone, Debug, Default, JsObject)]
#[non_exhaustive]
pub struct PetForegroundWindow {
    /// Left edge in screen logical points.
    pub x: f64,
    /// Top edge in screen logical points.
    pub y: f64,
    /// Window width in logical points.
    pub width: f64,
    /// Window height in logical points.
    pub height: f64,
    /// Whether the foreground window belongs to the current Avaloon process.
    pub is_own_process: bool,
    /// Whether the foreground window is currently minimized.
    pub minimized: bool,
    /// Optional truncated foreground window title (never persisted or transmitted externally).
    pub title: Option<String>,
}

/// Snapshot returned by [`PetDesktopSensor::poll`].
#[derive(Clone, Debug, Default, JsObject)]
#[non_exhaustive]
pub struct PetDesktopSensorSnapshot {
    /// Whether native OS desktop sensing is available on this platform.
    pub available: bool,
    /// Global pointer X coordinate in screen logical points.
    pub cursor_x: f64,
    /// Global pointer Y coordinate in screen logical points.
    pub cursor_y: f64,
    /// Milliseconds elapsed since the last OS keyboard or mouse input.
    pub idle_ms: f64,
    /// Whether an external fullscreen app, video, game, or presentation is active.
    pub fullscreen_active: bool,
    /// Active foreground window rectangle suitable for top-edge perching, if any.
    pub foreground_window: Option<PetForegroundWindow>,
}

/// Native module providing lightweight desktop cursor, foreground-window, and idle sensing.
#[module]
pub struct PetDesktopSensor;

#[module]
impl PetDesktopSensor {
    /// Polls the current desktop cursor, foreground window, fullscreen status, and idle duration.
    pub fn poll() -> PetDesktopSensorSnapshot {
        poll_snapshot()
    }
}

#[cfg(not(windows))]
fn poll_snapshot() -> PetDesktopSensorSnapshot {
    PetDesktopSensorSnapshot::default()
}

#[cfg(windows)]
fn poll_snapshot() -> PetDesktopSensorSnapshot {
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `pt` is a valid mutable stack `POINT` passed to Win32 `GetCursorPos`.
    let cursor_ok = unsafe { GetCursorPos(&mut pt) != 0 };
    let (cursor_x, cursor_y) = if cursor_ok {
        let (scale_x, scale_y) = monitor_scale_for_point(pt);
        (f64::from(pt.x) / scale_x, f64::from(pt.y) / scale_y)
    } else {
        (0.0, 0.0)
    };

    let mut last_input = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `last_input` has `cbSize` initialized to `size_of::<LASTINPUTINFO>()`.
    let idle_ms = if unsafe { GetLastInputInfo(&mut last_input) != 0 } {
        // SAFETY: `GetTickCount` has no preconditions.
        let now_tick = unsafe { GetTickCount() };
        f64::from(now_tick.wrapping_sub(last_input.dwTime))
    } else {
        0.0
    };

    let (foreground_window, fullscreen_active) = query_foreground_window();

    PetDesktopSensorSnapshot {
        available: true,
        cursor_x,
        cursor_y,
        idle_ms,
        fullscreen_active,
        foreground_window,
    }
}

#[cfg(windows)]
fn monitor_scale_for_point(pt: windows_sys::Win32::Foundation::POINT) -> (f64, f64) {
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    // SAFETY: `MonitorFromPoint` accepts any screen coordinate and returns an `HMONITOR` or null.
    let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    dpi_scale_for_monitor(monitor)
}

#[cfg(windows)]
fn dpi_scale_for_monitor(monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> (f64, f64) {
    use windows_sys::Win32::Foundation::S_OK;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    if monitor.is_null() {
        return (1.0, 1.0);
    }
    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    // SAFETY: `dpi_x` and `dpi_y` are valid mutable pointers; `monitor` is non-null.
    let hr = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    if hr == S_OK && dpi_x > 0 && dpi_y > 0 {
        (f64::from(dpi_x) / 96.0, f64::from(dpi_y) / 96.0)
    } else {
        (1.0, 1.0)
    }
}

#[cfg(windows)]
fn query_monitor_info(
    monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR,
) -> Option<windows_sys::Win32::Graphics::Gdi::MONITORINFO> {
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};

    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rcWork: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dwFlags: 0,
    };
    // SAFETY: `info.cbSize` is initialized to `size_of::<MONITORINFO>()` and `monitor` is non-null.
    if unsafe { GetMonitorInfoW(monitor, &mut info) != 0 } {
        Some(info)
    } else {
        None
    }
}

#[cfg(windows)]
fn is_shell_desktop_window(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;

    let mut buf = [0u16; 64];
    // SAFETY: `buf` has length `buf.len()` UTF-16 code units; `hwnd` is non-null.
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return false;
    }
    let class_name = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        class_name.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
    )
}

#[cfg(windows)]
fn is_window_cloaked(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::S_OK;
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};

    let mut cloaked: u32 = 0;
    // SAFETY: `cloaked` is a valid `u32` matching `DWMWA_CLOAKED`'s DWORD attribute size.
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    hr == S_OK && cloaked != 0
}

#[cfg(windows)]
fn read_window_title(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;

    let mut buf = [0u16; 128];
    // SAFETY: `buf` holds up to 128 UTF-16 code units including null terminator.
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return None;
    }
    let raw = String::from_utf16_lossy(&buf[..len as usize]);
    let mut sanitized = String::new();
    let mut chars = 0usize;
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if chars >= MAX_WINDOW_TITLE_CHARS {
            break;
        }
        sanitized.push(ch);
        chars += 1;
    }
    let trimmed = sanitized.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(windows)]
fn query_window_rect(
    hwnd: windows_sys::Win32::Foundation::HWND,
) -> Option<(windows_sys::Win32::Foundation::RECT, bool)> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::{RECT, S_OK};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `rect` is a valid `RECT` matching `DWMWA_EXTENDED_FRAME_BOUNDS`.
    let dwm_hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut rect).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm_hr == S_OK && rect.right > rect.left && rect.bottom > rect.top {
        return Some((rect, true));
    }
    // SAFETY: `rect` is a valid mutable `RECT`.
    if unsafe { GetWindowRect(hwnd, &mut rect) != 0 }
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        return Some((rect, false));
    }
    None
}

#[cfg(windows)]
fn query_foreground_window() -> (Option<PetForegroundWindow>, bool) {
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed,
    };

    // SAFETY: `GetForegroundWindow` has no preconditions and returns a handle or null.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null()
        // SAFETY: `hwnd` is non-null.
        || unsafe { IsWindowVisible(hwnd) == 0 }
        || is_shell_desktop_window(hwnd)
        || is_window_cloaked(hwnd)
    {
        return (None, false);
    }

    let mut pid: u32 = 0;
    // SAFETY: `pid` is a valid mutable pointer and `hwnd` is non-null.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    // SAFETY: `GetCurrentProcessId` has no preconditions.
    let is_own_process = pid != 0 && pid == unsafe { GetCurrentProcessId() };
    // SAFETY: `hwnd` is non-null.
    let minimized = unsafe { IsIconic(hwnd) != 0 };

    let Some((mut rect, from_dwm)) = query_window_rect(hwnd) else {
        return (None, false);
    };

    // SAFETY: `hwnd` is non-null.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let (scale_x, scale_y) = dpi_scale_for_monitor(monitor);
    let monitor_info = query_monitor_info(monitor);

    // Strip invisible resize-border overhang if `GetWindowRect` was used for a maximized window.
    // SAFETY: `hwnd` is non-null.
    let zoomed = unsafe { IsZoomed(hwnd) != 0 };
    if !from_dwm && zoomed && let Some(info) = monitor_info {
        rect.left = rect.left.max(info.rcWork.left);
        rect.top = rect.top.max(info.rcWork.top);
        rect.right = rect.right.min(info.rcWork.right);
        rect.bottom = rect.bottom.min(info.rcWork.bottom);
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return (None, false);
        }
    }

    let mut fullscreen_active = false;
    if !is_own_process && !minimized && let Some(info) = monitor_info {
        let mon = info.rcMonitor;
        const TOLERANCE: i32 = 2;
        let covers_monitor = rect.left <= mon.left + TOLERANCE
            && rect.top <= mon.top + TOLERANCE
            && rect.right >= mon.right - TOLERANCE
            && rect.bottom >= mon.bottom - TOLERANCE;
        fullscreen_active = covers_monitor;
    }

    let title = read_window_title(hwnd);
    let window = PetForegroundWindow {
        x: f64::from(rect.left) / scale_x,
        y: f64::from(rect.top) / scale_y,
        width: f64::from(rect.right - rect.left) / scale_x,
        height: f64::from(rect.bottom - rect.top) / scale_y,
        is_own_process,
        minimized,
        title,
    };

    (Some(window), fullscreen_active)
}
