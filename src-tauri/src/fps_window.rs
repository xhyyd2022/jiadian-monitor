//! 前台窗口快照。只读 HWND、类名、PID 和几何，不读取窗口标题。
//! PresentMon 的 PresentMode 描述单帧路径。同 PID 仍可能有多个交换链，
//! 因此模式是推断，不能替代应用对自身交换链调用 GetFullscreenState。
//! https://github.com/GameTechDev/PresentMon/blob/main/README-ConsoleApplication.md#csv-columns
//! https://learn.microsoft.com/windows/win32/direct3ddxgi/for-best-performance--use-dxgi-flip-model

use serde_json::{Value, json};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HWND, INVALID_HANDLE_VALUE, RECT},
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow},
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowInfo,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible, WINDOWINFO, WS_CAPTION,
            WS_MAXIMIZE, WS_THICKFRAME,
        },
    },
};

fn shell_class(name: &[u16]) -> bool {
    [
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
    ]
    .iter()
    .any(|class| name.iter().copied().eq(class.encode_utf16()))
}

/// 前台窗口（旧语义，作为名单无窗口时的回落）。
fn foreground_current() -> Option<(HWND, u32)> {
    let mut pid = 0;
    let mut class = [0u16; 256];
    let mut cloaked = 0u32;
    // SAFETY: 句柄仅借用。输出缓冲区覆盖 API 要求的字符数或字节数。
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null()
            || hwnd == GetDesktopWindow()
            || hwnd == GetShellWindow()
            || IsIconic(hwnd) != 0
            || IsWindowVisible(hwnd) == 0
            || GetWindowThreadProcessId(hwnd, &mut pid) == 0
            || pid == 0
        {
            return None;
        }
        let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        if len <= 0 || shell_class(&class[..len as usize]) {
            return None;
        }
        // 隐藏到其他虚拟桌面时 WS_VISIBLE 仍可能为真。
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        ) < 0
            || cloaked != 0
            || GetForegroundWindow() != hwnd
        {
            return None;
        }
        Some((hwnd, pid))
    }
}

/// 是否可作为 FPS 目标窗口：可见、非壳层/桌面、未 cloaked，且 PID 匹配。
fn valid_window(hwnd: HWND, pid: u32) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let mut class = [0u16; 256];
    let mut cloaked = 0u32;
    unsafe {
        if hwnd == GetDesktopWindow()
            || hwnd == GetShellWindow()
            || IsWindowVisible(hwnd) == 0
        {
            return false;
        }
        let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        if len <= 0 || shell_class(&class[..len as usize]) {
            return false;
        }
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        ) < 0
            || cloaked != 0
        {
            return false;
        }
    }
    let mut actual = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut actual) };
    actual == pid && pid != 0
}

/// FPS 实际观察的窗口：**程序名单里的窗口优先**（前台优先，否则名单中
/// 未最小化且最大的可见窗口）；名单未启用或没有对应窗口时回落到前台窗口。
fn current() -> Option<(HWND, u32)> {
    if let Some((hwnd, pid)) = crate::activity::fps_target_window() {
        if valid_window(hwnd, pid) {
            return Some((hwnd, pid));
        }
    }
    foreground_current()
}

/// 仅供优先级选择使用的“几何全屏”判断：客户端区域与所在显示器一致且不带标题栏/边框。
/// 与 `/activity` 输出的真实全屏状态共享同一套几何规则，但不读取 PresentMode、不对外返回状态。
pub fn is_fullscreen_window(hwnd: HWND) -> bool {
    let Some(g) = geometry(hwnd) else {
        return false;
    };
    matches!(
        classify(g, 0, None),
        Mode::FullscreenUnknown | Mode::Borderless | Mode::Exclusive
    )
}

/// 当前目标窗口的进程号。
pub fn foreground() -> u32 {
    current().map_or(0, |(_, pid)| pid)
}

/// 根进程及其全部子进程：浏览器 / Electron / WebView2 的帧通常由 GPU 子进程提交。
pub fn process_tree(root: u32) -> std::collections::HashSet<u32> {
    use std::collections::{HashMap, HashSet};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut out = HashSet::new();
    if root == 0 {
        return out;
    }
    let mut rows: Vec<(u32, u32)> = Vec::new();
    let mut session = 0u32;
    unsafe {
        if windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(
            std::process::id(),
            &mut session,
        ) == 0
        {
            return out;
        }
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            let mut sid = 0u32;
            if entry.th32ProcessID != 0
                && windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(entry.th32ProcessID, &mut sid) != 0
                && sid == session
            {
                rows.push((entry.th32ProcessID, entry.th32ParentProcessID));
            }
            ok = Process32NextW(snap, &mut entry);
        }
        let complete = GetLastError() == ERROR_NO_MORE_FILES;
        CloseHandle(snap);
        if !complete {
            return out;
        }
    }
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, parent) in rows {
        children.entry(parent).or_default().push(pid);
    }
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if !out.insert(pid) {
            continue;
        }
        if let Some(list) = children.get(&pid) {
            stack.extend(list.iter().copied());
        }
    }
    out
}

struct Geometry {
    client: RECT,
    monitor: RECT,
    style: u32,
}

fn geometry(hwnd: HWND) -> Option<Geometry> {
    let mut window = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 两个结构均已初始化。只在本线程同步读取期间切换 DPI 上下文，
    // 中间没有提前返回、异步挂起或可 panic 的操作。Windows 10 1607+。
    let ok = unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
        if previous.is_null() {
            return None;
        }
        let display = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        let ok = !display.is_null()
            && GetMonitorInfoW(display, &mut monitor) != 0
            && GetWindowInfo(hwnd, &mut window) != 0;
        SetThreadDpiAwarenessContext(previous);
        ok
    };
    // WINDOWINFO.rcClient 已是屏幕坐标，排除不可见缩放边框；不用 rcWork。
    ok.then_some(Geometry {
        client: window.rcClient,
        monitor: monitor.rcMonitor,
        style: window.dwStyle,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Unknown,
    Windowed,
    FullscreenUnknown,
    Borderless,
    Exclusive,
}

impl Mode {
    fn value(self, pid: Option<u32>) -> Value {
        let (name, fullscreen, confidence) = match self {
            Self::Unknown => ("unknown", None, "unknown"),
            Self::Windowed => ("windowed", Some(false), "high"),
            Self::FullscreenUnknown => ("fullscreen_unknown", Some(true), "low"),
            Self::Borderless => ("borderless", Some(true), "medium"),
            Self::Exclusive => ("exclusive", Some(true), "medium"),
        };
        json!({"pid": pid, "isFullscreen": fullscreen, "windowMode": name, "confidence": confidence})
    }
}

fn classify(g: Geometry, pid: u32, hint: Option<(u32, &str)>) -> Mode {
    let (c, m) = (g.client, g.monitor);
    if c.left >= c.right || c.top >= c.bottom || m.left >= m.right || m.top >= m.bottom {
        return Mode::Unknown;
    }
    // 参考 OBS 的近似矩形。只接受对齐左上角、向右/下多覆盖 1–2 个物理像素的无边框窗口。
    // 少覆盖或平移仍判窗口化，明显跨屏继续保留未知。
    if g.style & WS_MAXIMIZE != 0 && g.style & WS_CAPTION != 0 {
        return Mode::Windowed;
    }
    if c.left > m.left || c.top > m.top || c.right < m.right || c.bottom < m.bottom {
        return Mode::Windowed;
    }
    if c.left != m.left || c.top != m.top || c.right.abs_diff(m.right) > 2 || c.bottom.abs_diff(m.bottom) > 2 {
        return Mode::Unknown;
    }
    // 自绘边框、隐藏任务栏后的最大化等场景可能恰好铺满屏幕。
    if g.style & (WS_CAPTION | WS_THICKFRAME | WS_MAXIMIZE) != 0 {
        return Mode::Unknown;
    }
    let Some((_, mode)) = hint.filter(|&(source, _)| source == pid && pid != 0) else {
        return Mode::FullscreenUnknown;
    };
    // 官方表中只有两种 Legacy 路径表明应用取得屏幕所有权。
    // Independent Flip 在窗口化模式下也可直接扫描输出。
    match mode.trim() {
        "Hardware: Legacy Flip" | "Hardware: Legacy Copy to front buffer" => Mode::Exclusive,
        "Hardware: Independent Flip"
        | "Hardware Composed: Independent Flip"
        | "Composed: Flip"
        | "Composed: Copy with GPU GDI"
        | "Composed: Copy with CPU GDI" => Mode::Borderless,
        _ => Mode::FullscreenUnknown,
    }
}

pub fn state(present_mode: Option<(u32, &str)>) -> Value {
    let Some((hwnd, pid)) = current() else {
        return Mode::Unknown.value(None);
    };
    let bounds = geometry(hwnd);
    // Alt+Tab 或同进程切换窗口时，丢弃横跨两个窗口的快照。
    if current() != Some((hwnd, pid)) {
        return Mode::Unknown.value(None);
    }
    bounds
        .map_or(Mode::Unknown, |g| classify(g, pid, present_mode))
        .value(Some(pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::WS_POPUP;

    const SCREEN: RECT = RECT {
        left: -2560,
        top: -360,
        right: 0,
        bottom: 1080,
    };
    const LEGACY: &str = "Hardware: Legacy Flip";

    fn screen(client: RECT, style: u32) -> Geometry {
        Geometry {
            client,
            monitor: SCREEN,
            style,
        }
    }

    #[test]
    fn ownership_needs_matching_pid_and_known_path() {
        for mode in [LEGACY, "Hardware: Legacy Copy to front buffer"] {
            assert_eq!(
                classify(screen(SCREEN, WS_POPUP), 42, Some((42, mode))),
                Mode::Exclusive
            );
        }
        for hint in [
            None,
            Some((7, LEGACY)),
            Some((7, "Composed: Flip")),
            Some((42, "Hardware: Legacy Flip?")),
        ] {
            assert_eq!(
                classify(screen(SCREEN, WS_POPUP), 42, hint),
                Mode::FullscreenUnknown
            );
        }
    }

    #[test]
    fn independent_and_composed_are_not_exclusive() {
        for mode in [
            "Hardware: Independent Flip",
            "Hardware Composed: Independent Flip",
            "Composed: Flip",
            "Composed: Copy with GPU GDI",
            "Composed: Copy with CPU GDI",
        ] {
            assert_eq!(
                classify(screen(SCREEN, 0), 42, Some((42, mode))),
                Mode::Borderless
            );
        }
    }

    #[test]
    fn check_all_edges_and_ignore_legacy_for_nonfullscreen_windows() {
        for client in [
            RECT {
                bottom: 1040,
                ..SCREEN
            }, // 工作区
            RECT {
                left: -2500,
                right: 60,
                ..SCREEN
            }, // 同尺寸但偏移
            RECT {
                top: -359,
                ..SCREEN
            },
            RECT {
                right: -1,
                ..SCREEN
            },
        ] {
            assert_eq!(
                classify(screen(client, WS_POPUP), 42, Some((42, LEGACY))),
                Mode::Windowed
            );
        }
    }

    #[test]
    fn modest_overscan_is_not_a_spanning_window() {
        for extra in [1, 2, 3, 1920] {
            let client = RECT { right: SCREEN.right+extra, bottom: SCREEN.bottom+extra, ..SCREEN };
            assert_eq!(classify(screen(client, WS_POPUP), 42, Some((42, "Composed: Flip"))),
                if extra <= 2 { Mode::Borderless } else { Mode::Unknown });
        }
        assert_eq!(classify(screen(SCREEN, WS_MAXIMIZE | WS_CAPTION), 42, Some((42, LEGACY))), Mode::Windowed);
        for client in [RECT{ right: -1280,..SCREEN }, RECT{left:-1280,..SCREEN}] {
            assert_eq!(classify(screen(client, WS_POPUP), 42, None), Mode::Windowed);
        }
    }

    #[test]
    fn ambiguous_or_invalid_bounds_stay_unknown() {
        for g in [
            screen(RECT::default(), 0),
            screen(
                RECT {
                    right: 1920,
                    ..SCREEN
                },
                0,
            ),
            screen(SCREEN, WS_CAPTION),
            screen(SCREEN, WS_THICKFRAME),
            screen(SCREEN, WS_MAXIMIZE),
        ] {
            assert_eq!(classify(g, 42, Some((42, LEGACY))), Mode::Unknown);
        }
    }

    #[test]
    fn desktop_and_taskbars_are_filtered_without_rejecting_explorer_windows() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
        ] {
            assert!(shell_class(&class.encode_utf16().collect::<Vec<_>>()));
        }
        assert!(!shell_class(
            &"CabinetWClass".encode_utf16().collect::<Vec<_>>()
        ));
    }

    #[test]
    fn flat_nullable_result() {
        assert_eq!(
            Mode::Unknown.value(None),
            json!({
                "pid": null, "isFullscreen": null, "windowMode": "unknown", "confidence": "unknown"
            })
        );
        for (mode, name, full) in [
            (Mode::Windowed, "windowed", false),
            (Mode::FullscreenUnknown, "fullscreen_unknown", true),
            (Mode::Borderless, "borderless", true),
            (Mode::Exclusive, "exclusive", true),
        ] {
            let result = mode.value(Some(42));
            assert_eq!(result.as_object().unwrap().len(), 4);
            assert_eq!(result["pid"], 42);
            assert_eq!(result["isFullscreen"], full);
            assert_eq!(result["windowMode"], name);
            assert!(result["confidence"].is_string());
        }
    }
    #[test]
    fn process_tree_contains_self_and_is_empty_for_zero() {
        let me = std::process::id();
        let tree = process_tree(me);
        assert!(tree.contains(&me), "own process must be in its tree");
        assert!(process_tree(0).is_empty());
    }
}
