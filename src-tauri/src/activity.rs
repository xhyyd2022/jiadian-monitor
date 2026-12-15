//! 程序检测：按应用内维护的可执行文件名名单，报告运行 / 前台 / 全屏状态。
//!
//! 只在当前 Windows 会话内匹配 EXE 文件名，不读窗口标题、命令行或进程内存。
//! 名单保存在 exe 同级 `activity.json`；接口只返回名单标识对应的状态，
//! 不返回整机程序清单、路径或进程号。是否切页、如何排优先级由素材决定。
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HWND, INVALID_HANDLE_VALUE, LPARAM, RECT,
    },
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    System::{Diagnostics::ToolHelp::*, RemoteDesktop::ProcessIdToSessionId},
    UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        WS_EX_TOOLWINDOW,
    },
};

const MAX_LISTS: usize = 16;
const MAX_NAMES: usize = 64;
const MAX_TITLE: usize = 96;

/// 一份名单：`id` 由应用生成并保持不变，素材按它读取状态。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    pub id: String,
    pub name: String,
    pub exe: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// 指定应用检测总开关。关闭时名单仍保留，但状态返回 null。
    pub enabled: bool,
    /// 全屏检测开关。关闭时不读取前台窗口几何。
    pub fullscreen: bool,
    pub lists: Vec<List>,
}

#[derive(Serialize)]
pub struct Candidate {
    pub exe: String,
    pub title: String,
    /// 该 EXE 当前打开的窗口数。
    pub instances: u32,
}

fn path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.to_path_buf()))
        .map(|p| p.join("activity.json"))
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);

fn normalize(mut c: Config) -> Result<Config, String> {
    if c.lists.len() > MAX_LISTS {
        return Err(format!("名单最多 {MAX_LISTS} 份"));
    }
    let mut ids = HashSet::new();
    let mut total = 0usize;
    for list in &mut c.lists {
        list.id = list.id.trim().to_string();
        list.name = list.name.trim().chars().take(24).collect();
        let id_lower = list.id.to_ascii_lowercase();
        if list.id.is_empty()
            || list.id.len() > 32
            || !list
                .id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
            || matches!(id_lower.as_str(), "__proto__" | "constructor" | "prototype")
        {
            return Err("名单标识无效，请在界面中重新添加".into());
        }
        if !ids.insert(id_lower) {
            return Err("名单标识重复".into());
        }
        if list.name.is_empty() {
            list.name = list.exe.first().cloned().unwrap_or_else(|| "未命名".into());
        }
        if list.exe.len() > 64 {
            return Err(format!("「{}」的程序过多，最多 64 个", list.name));
        }
        let mut seen = HashSet::new();
        let mut cleaned = Vec::new();
        for raw in &list.exe {
            let name = raw.trim().to_string();
            let lower = name.to_ascii_lowercase();
            if !(lower.len() > 4
                && lower.len() <= 260
                && lower.ends_with(".exe")
                && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
                && !name.chars().any(char::is_control))
            {
                return Err(if name.is_empty() {
                    "程序名不能为空".to_string()
                } else {
                    format!("「{}」中的程序名无效：{name}（只填 EXE 文件名）", list.name)
                });
            }
            if seen.insert(lower) {
                cleaned.push(name);
            }
        }
        list.exe = cleaned;
        if list.exe.is_empty() {
            // 新建名单允许暂时为空：保存后素材读到 false，不会当成检出。
            continue;
        }
        total += list.exe.len();
    }
    if total > MAX_NAMES {
        return Err(format!("程序总数最多 {MAX_NAMES} 个"));
    }
    Ok(c)
}

fn read_file(p: &std::path::Path) -> Config {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|text| serde_json::from_str::<Config>(&text).ok())
        .and_then(|c| normalize(c).ok())
        .unwrap_or_default()
}

/// 当前配置（首次访问读盘；文件损坏按默认值处理，不阻止界面打开）。
pub fn config() -> Config {
    let mut cache = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = cache.as_ref() {
        return c.clone();
    }
    let loaded = path().map(|p| read_file(&p)).unwrap_or_default();
    *cache = Some(loaded.clone());
    loaded
}

fn write_file(p: &std::path::Path, c: &Config) -> Result<(), String> {
    let tmp = p.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(c).map_err(|e| format!("生成名单失败：{e}"))?;
    std::fs::write(&tmp, text.as_bytes()).map_err(|e| format!("写 {} 失败：{e}", tmp.display()))?;
    std::fs::rename(&tmp, p).map_err(|e| format!("替换 {} 失败：{e}", p.display()))
}

#[tauri::command]
pub fn activity_config() -> Config {
    config()
}

#[tauri::command]
pub fn activity_save(config: Config) -> Result<Config, String> {
    let next = normalize(config)?;
    let p = path().ok_or("无法定位 activity.json，名单未保存")?;
    write_file(&p, &next)?;
    *CONFIG.lock().unwrap_or_else(|e| e.into_inner()) = Some(next.clone());
    Ok(next)
}

/// 当前会话里有窗口打开的程序：只按可见窗口枚举，同一 EXE 聚合。
///
/// 不要求窗口有标题：部分应用（自绘标题、启动画面）标题为空，但仍可被选中。
/// 托盘程序、后台服务没有窗口，不会出现在这里。
#[tauri::command]
pub fn activity_candidates() -> Vec<Candidate> {
    let Some(names) = enumerate() else {
        return Vec::new();
    };
    let mut found: HashMap<String, Candidate> = HashMap::new();
    struct State<'a> {
        names: &'a HashMap<u32, String>,
        found: &'a mut HashMap<String, Candidate>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        unsafe {
            let state = &mut *(lparam as *mut State);
            if IsWindowVisible(hwnd) == 0
                || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0
            {
                return 1;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            ) == 0
                && cloaked != 0
            {
                return 1;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let Some(exe) = state.names.get(&pid) else {
                return 1;
            };
            let entry = state
                .found
                .entry(exe.to_ascii_lowercase())
                .or_insert_with(|| Candidate {
                    exe: exe.clone(),
                    title: String::new(),
                    instances: 0,
                });
            entry.instances += 1;
            if !entry.title.is_empty() {
                return 1;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return 1;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            let title: String = String::from_utf16_lossy(&buf[..n.max(0) as usize])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !title.is_empty() {
                entry.title = title.chars().take(MAX_TITLE).collect();
            }
            1
        }
    }
    let mut state = State {
        names: &names,
        found: &mut found,
    };
    unsafe { EnumWindows(Some(each), (&raw mut state) as isize) };
    let mut out: Vec<_> = found.into_values().collect();
    out.sort_by(|a, b| {
        b.title
            .is_empty()
            .cmp(&a.title.is_empty())
            .then_with(|| a.exe.to_ascii_lowercase().cmp(&b.exe.to_ascii_lowercase()))
    });
    out
}

/// 从候选里选 FPS 目标：**全屏优先**，同优先级按名单顺序（先识别到的）取第一个。
/// 输入 `(是否全屏, 名单顺序, EnumWindows 顺序)`；返回值仅用于单测验证优先级。
#[cfg(test)]
fn pick_fps_candidate(candidates: &[(bool, usize, usize)]) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .min_by_key(|(_, c)| (!c.0, c.1, c.2))
        .map(|(i, _)| i)
}

/// FPS 采集优先看的窗口：程序名单里的窗口。
///
/// 优先级：同时有多个名单窗口时，**任一个处于全屏（优先级辅助判断，不对外输出状态）就以它为准**；
/// 否则以名单顺序中先识别到的那个窗口为准（同一程序多个窗口按 EnumWindows 顺序）。
/// 名单未启用或没有对应窗口时返回 None，调用方回落到前台窗口。
/// 注意：这里的全屏只是选择目标的辅助信号，与 `/activity` 对外输出的真实全屏状态是两回事，
/// 但底层都使用 `fps_window` 的几何判定。
pub fn fps_target_window() -> Option<(HWND, u32)> {
    let cfg = config();
    if !cfg.enabled || cfg.lists.is_empty() {
        return None;
    }
    // 名单顺序：列表顺序 → 程序顺序（先加入的优先）
    let mut rank: HashMap<String, usize> = HashMap::new();
    let mut next = 0usize;
    for l in &cfg.lists {
        for e in &l.exe {
            rank.entry(e.to_ascii_lowercase()).or_insert_with(|| {
                let r = next;
                next += 1;
                r
            });
        }
    }
    if rank.is_empty() {
        return None;
    }
    let names = enumerate()?;

    struct State<'a> {
        names: &'a HashMap<u32, String>,
        rank: &'a HashMap<String, usize>,
        order: usize,
        best: Option<(bool, usize, usize, HWND, u32)>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        unsafe {
            let state = &mut *(lparam as *mut State);
            if IsWindowVisible(hwnd) == 0
                || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0
            {
                return 1;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            ) == 0
                && cloaked != 0
            {
                return 1;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return 1;
            }
            let Some(exe) = state.names.get(&pid) else {
                return 1;
            };
            let Some(&exe_rank) = state.rank.get(&exe.to_ascii_lowercase()) else {
                return 1;
            };
            let order = state.order;
            state.order += 1;
            // 全屏只用于选目标：内部复用窗口几何判定，不写进 activity 状态输出。
            let fullscreen = crate::fps_window::is_fullscreen_window(hwnd);
            let candidate = (fullscreen, exe_rank, order, hwnd, pid);
            let better = match state.best {
                None => true,
                Some((bf, br, bo, _, _)) => (!fullscreen, exe_rank, order) < (!bf, br, bo),
            };
            if better {
                state.best = Some(candidate);
            }
            1
        }
    }
    let mut state = State {
        names: &names,
        rank: &rank,
        order: 0,
        best: None,
    };
    unsafe { EnumWindows(Some(each), (&raw mut state) as isize) };
    state.best.map(|(_, _, _, hwnd, pid)| (hwnd, pid))
}

type Processes = HashMap<u32, String>;

// SAFETY: owned snapshot, caller never retains a Windows handle. No process memory reads.
fn enumerate() -> Option<Processes> {
    let mut session = 0;
    unsafe {
        if ProcessIdToSessionId(std::process::id(), &mut session) == 0 {
            return None;
        }
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut row = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut row);
        let mut names = HashMap::new();
        while ok != 0 {
            let mut sid = 0;
            if row.th32ProcessID != 0
                && ProcessIdToSessionId(row.th32ProcessID, &mut sid) != 0
                && sid == session
            {
                let len = row
                    .szExeFile
                    .iter()
                    .position(|&ch| ch == 0)
                    .unwrap_or(row.szExeFile.len());
                names.insert(
                    row.th32ProcessID,
                    String::from_utf16_lossy(&row.szExeFile[..len]),
                );
            }
            ok = Process32NextW(snap, &mut row);
        }
        let complete = GetLastError() == ERROR_NO_MORE_FILES;
        CloseHandle(snap);
        (complete && names.contains_key(&std::process::id())).then_some(names)
    }
}

struct Cache {
    at: Instant,
    names: Option<Processes>,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// 当前会话里有可见窗口的进程号。托盘程序、后台服务不在其中。
fn windowed_pids() -> Option<HashSet<u32>> {
    struct State {
        pids: HashSet<u32>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        unsafe {
            let state = &mut *(lparam as *mut State);
            if IsWindowVisible(hwnd) == 0
                || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0
            {
                return 1;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            ) == 0
                && cloaked != 0
            {
                return 1;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != 0 {
                state.pids.insert(pid);
            }
            1
        }
    }
    let mut state = State {
        pids: HashSet::new(),
    };
    unsafe { EnumWindows(Some(each), (&raw mut state) as isize) };
    Some(state.pids)
}

/// 同一轮内多个素材共用一次快照，避免每秒多次枚举。
///
/// 只保留**有窗口打开**的进程：只剩托盘图标、没有窗口的程序不算运行。
fn processes() -> Option<Processes> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache
        .as_ref()
        .is_none_or(|c| c.at.elapsed() >= Duration::from_millis(900))
    {
        let names = enumerate().and_then(|all| {
            let visible = windowed_pids()?;
            Some(
                all.into_iter()
                    .filter(|(pid, _)| visible.contains(pid))
                    .collect(),
            )
        });
        *cache = Some(Cache {
            at: Instant::now(),
            names,
        });
    }
    cache.as_ref().and_then(|c| c.names.clone())
}

fn evaluate(cfg: &Config, window: &Value, names: Option<&Processes>) -> Value {
    let foreground = window["pid"]
        .as_u64()
        .and_then(|pid| names?.get(&(pid as u32)))
        .map(|s| s.to_ascii_lowercase());
    let running: Option<HashSet<String>> =
        names.map(|p| p.values().map(|s| s.to_ascii_lowercase()).collect());
    let mut lists = serde_json::Map::new();
    if cfg.enabled {
        for list in &cfg.lists {
            let keys: Vec<String> = list.exe.iter().map(|s| s.to_ascii_lowercase()).collect();
            let active = running.as_ref().map(|p| keys.iter().any(|k| p.contains(k)));
            let focused = foreground.as_ref().map(|f| keys.contains(f));
            lists.insert(
                list.id.clone(),
                json!({ "name": list.name, "running": active, "foreground": focused }),
            );
        }
    }
    let fullscreen = if cfg.fullscreen {
        window["isFullscreen"].clone()
    } else {
        Value::Null
    };
    json!({
        "enabled": cfg.enabled,
        "fullscreenEnabled": cfg.fullscreen,
        "isFullscreen": fullscreen,
        "windowMode": if cfg.fullscreen { window["windowMode"].clone() } else { Value::Null },
        "confidence": if cfg.fullscreen { window["confidence"].clone() } else { Value::Null },
        // 进程快照失败时为 null，素材可区分「未命中」与「暂时无法判断」。
        "processes": names.is_some(),
        "lists": lists,
    })
}

/// `GET /activity` 的响应。关闭检测时仍返回开关状态，名单状态为空对象。
pub fn snapshot() -> Value {
    let cfg = config();
    if !cfg.enabled && !cfg.fullscreen {
        return evaluate(&cfg, &Value::Null, None);
    }
    let names = if cfg.enabled { processes() } else { None };
    evaluate(&cfg, &crate::fps::current_window(), names.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            enabled: true,
            fullscreen: true,
            lists: vec![
                List {
                    id: "games".into(),
                    name: "游戏".into(),
                    exe: vec!["Arena.EXE".into(), "Racer.exe".into()],
                },
                List {
                    id: "stream".into(),
                    name: "直播".into(),
                    exe: vec!["arena.exe".into()],
                },
                List {
                    id: "video".into(),
                    name: "视频".into(),
                    exe: vec!["Player.exe".into()],
                },
            ],
        }
    }

    #[test]
    fn lists_are_independent_across_focus_minimize_and_exit() {
        let mut processes = Processes::from([
            (10, "arena.exe".into()),
            (11, "arena.exe".into()),
            (12, "player.exe".into()),
        ]);
        let mut window = json!({ "pid": 10, "isFullscreen": true, "windowMode": "borderless", "confidence": "medium" });
        let first = evaluate(&cfg(), &window, Some(&processes));
        assert_eq!(
            first["lists"]["games"],
            json!({ "name": "游戏", "running": true, "foreground": true })
        );
        assert_eq!(first["lists"]["stream"]["running"], true);
        assert!(!first.to_string().contains("arena.exe") && first.get("page").is_none());
        processes.remove(&10);
        window["pid"] = json!(12);
        let switched = evaluate(&cfg(), &window, Some(&processes));
        assert_eq!(switched["lists"]["games"]["running"], true);
        assert_eq!(switched["lists"]["games"]["foreground"], false);
        assert_eq!(switched["lists"]["video"]["foreground"], true);
        assert_eq!(switched["isFullscreen"], true);
        processes.remove(&11);
        assert_eq!(
            evaluate(&cfg(), &window, Some(&processes))["lists"]["games"]["running"],
            false
        );
        assert!(evaluate(&cfg(), &window, None)["lists"]["games"]["running"].is_null());
        assert_eq!(evaluate(&cfg(), &window, None)["processes"], false);
        assert!(
            evaluate(&cfg(), &json!({}), Some(&processes))["lists"]["video"]["foreground"]
                .is_null()
        );
    }

    #[test]
    fn disabled_detection_reports_null_instead_of_false() {
        let off = Config::default();
        let out = evaluate(&off, &json!({ "isFullscreen": true }), None);
        assert_eq!(out["enabled"], false);
        assert_eq!(out["isFullscreen"], Value::Null);
        assert_eq!(out["lists"], json!({}));
    }

    #[test]
    fn fullscreen_can_be_reported_without_process_detection() {
        let only_screen = Config {
            enabled: false,
            fullscreen: true,
            lists: Vec::new(),
        };
        let out = evaluate(
            &only_screen,
            &json!({ "isFullscreen": true, "windowMode": "fullscreen_unknown", "confidence": "low" }),
            None,
        );
        assert_eq!(out["isFullscreen"], true);
        assert_eq!(out["windowMode"], "fullscreen_unknown");
        assert_eq!(out["lists"], json!({}));
    }

    #[test]
    fn only_exact_executable_names() {
        let bad = |names: Vec<&str>| Config {
            lists: vec![List {
                id: "games".into(),
                name: "游戏".into(),
                exe: names.into_iter().map(str::to_string).collect(),
            }],
            ..Config::default()
        };
        for name in ["*", "*.exe", "a.exe.bak", "dir/a.exe", "C:\\a.exe", ""] {
            assert!(normalize(bad(vec![name])).is_err(), "{name}");
        }
        assert!(normalize(bad(vec!["game.exe"; 65])).is_err());
        assert!(normalize(bad(vec!["C:\\Games\\Ok.exe"])).is_err());
        let ok = normalize(Config {
            lists: vec![List {
                id: "l-1".into(),
                name: " ".into(),
                exe: vec!["Game.EXE".into(), "game.exe".into()],
            }],
            ..Config::default()
        })
        .unwrap();
        assert_eq!(ok.lists[0].exe, vec!["Game.EXE"]);
        assert_eq!(ok.lists[0].name, "Game.EXE");
    }

    #[test]
    fn ids_must_be_unique_and_safe() {
        let dup = Config {
            lists: vec![
                List {
                    id: "a".into(),
                    name: "一".into(),
                    exe: vec!["a.exe".into()],
                },
                List {
                    id: "A".into(),
                    name: "二".into(),
                    exe: vec!["b.exe".into()],
                },
            ],
            ..Config::default()
        };
        assert!(normalize(dup).is_err());
        for id in ["", "__proto__", "a b", "a.b"] {
            assert!(
                normalize(Config {
                    lists: vec![List {
                        id: id.into(),
                        name: "x".into(),
                        exe: vec!["a.exe".into()]
                    }],
                    ..Config::default()
                })
                .is_err()
            );
        }
    }

    #[test]
    fn saved_config_round_trips_and_survives_damage() {
        let dir = std::env::temp_dir().join(format!(
            "jiadian-activity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("activity.json");
        assert_eq!(read_file(&file), Config::default());
        let saved = normalize(Config {
            enabled: true,
            fullscreen: true,
            lists: vec![List {
                id: "games".into(),
                name: " 游戏 ".into(),
                exe: vec!["Game.EXE".into(), "game.exe".into()],
            }],
        })
        .unwrap();
        write_file(&file, &saved).unwrap();
        let back = read_file(&file);
        assert_eq!(back, saved);
        assert_eq!(back.lists[0].name, "游戏");
        assert_eq!(back.lists[0].exe, vec!["Game.EXE"]);
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(read_file(&file), Config::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidates_are_bare_executable_names() {
        let list = activity_candidates();
        // 系统进程数量波动大，只校验格式与上限，不绑定具体程序。
        assert!(list.len() < 2000);
        for c in &list {
            assert!(c.exe.to_ascii_lowercase().ends_with(".exe"), "{}", c.exe);
            assert!(!c.exe.contains(['\\', '/']), "{}", c.exe);
            assert!(!c.title.contains('\n'));
            assert!(c.title.chars().count() <= MAX_TITLE);
            assert!(c.instances >= 1);
        }
    }

    #[test]
    fn actual_process_snapshot_matches_only_our_own_test_name() {
        let exe = std::env::current_exe().unwrap();
        let mut c = cfg();
        c.lists = vec![List {
            id: "test".into(),
            name: "测试".into(),
            exe: vec![exe.file_name().unwrap().to_string_lossy().into_owned()],
        }];
        let window = json!({ "pid": std::process::id(), "isFullscreen": false });
        let live = processes().unwrap();
        assert!(live.contains_key(&std::process::id()) == false);
        let out = evaluate(&c, &window, Some(&live));
        assert_eq!(out["lists"]["test"]["running"], false);
        // 测试进程没有窗口，前台进程不在窗口集合里，只能返回未知。
        assert_eq!(out["lists"]["test"]["foreground"], Value::Null);
    }
    #[test]
    fn fps_candidate_priority_prefers_fullscreen_then_list_order() {
        // 名单顺序 0 先于 1；非全屏时先识别到的为准；任一个全屏则全屏优先。
        assert_eq!(pick_fps_candidate(&[(false, 1, 0), (false, 0, 1)]), Some(1));
        assert_eq!(pick_fps_candidate(&[(false, 0, 0), (true, 2, 1)]), Some(1));
        assert_eq!(pick_fps_candidate(&[(true, 3, 0), (true, 1, 1)]), Some(1));
        assert_eq!(pick_fps_candidate(&[]), None);
    }
}
