//! 一个前台采集器。实时请求续短租约，导出仅持有一次性读者计数。
//! 窗口变化单独采样和排序，慢页面用独立游标读取，不积压逐帧数据。
use crate::{fps_csv, fps_process, fps_window};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(4);
const WINDOW_KEYS: [&str; 4] = ["pid", "windowMode", "isFullscreen", "confidence"];
static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let mut schema = fps_csv::schema();
    for (key, ty, desc) in [
        ("pid", "number", "当前前台窗口进程 ID"),
        (
            "windowMode",
            "string",
            "windowed / borderless / exclusive / fullscreen_unknown / unknown",
        ),
        ("isFullscreen", "boolean", "前台是否全屏，未知为 null"),
        ("confidence", "string", "窗口模式判定的依据或可信程度"),
    ] {
        schema[key] = json!({"type":ty,"unit":"","description":desc,"condition":"可识别的前台窗口，呈现模式仅在采集时可用"});
    }
    schema
});
pub fn schema() -> &'static Value {
    &SCHEMA
}

#[derive(Default)]
struct Capture {
    enabled: bool,
    admin: bool,
    epoch: u64,
    closing: bool,
    running: bool,
    live: Option<Instant>,
    readers: usize,
    error: Option<String>,
    latest: Option<(u32, Instant, Value)>,
}
impl Capture {
    fn wanted(&self, now: Instant) -> bool {
        self.enabled
            && !self.closing
            && self.error.is_none()
            && (self.readers > 0 || self.live.is_some_and(|t| t > now))
    }
    fn reset(&mut self, enabled: bool, admin: bool) {
        self.enabled = enabled;
        self.admin = admin;
        self.epoch += 1;
        self.error = None;
        self.latest = None;
        self.live = None;
    }
    fn frame(&self, pid: u32, now: Instant) -> Option<&Value> {
        self.latest
            .as_ref()
            .filter(|(p, t, _)| {
                pid != 0 && pid == *p && now.duration_since(*t) < Duration::from_millis(1250)
            })
            .map(|(_, _, v)| v)
    }
    fn status(&self, has_frame: bool) -> (&'static str, &str) {
        if !self.enabled {
            ("disabled", "FPS 采集已关闭")
        } else if let Some(error) = &self.error {
            ("error", error)
        } else if has_frame {
            ("live", "正在采集前台程序")
        } else if self.running {
            ("waiting", "正在等待前台程序的有效帧")
        } else {
            ("idle", "等待素材申请或导出快照")
        }
    }
}
static CAPTURE: LazyLock<Mutex<Capture>> = LazyLock::new(Mutex::default);
static WAKE: Condvar = Condvar::new();
fn capture() -> MutexGuard<'static, Capture> {
    CAPTURE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn configure() {
    let settings = crate::settings::current();
    let mut c = capture();
    if (c.enabled, c.admin) != (settings.fps_enabled, settings.fps_admin) {
        c.reset(settings.fps_enabled, settings.fps_admin);
        WAKE.notify_all();
    }
}
pub fn install() -> Result<String, String> {
    static INSTALL: Mutex<()> = Mutex::new(());
    let _guard = INSTALL.try_lock().map_err(|_| "正在下载采集器")?;
    fps_process::install()
        .inspect_err(|e| crate::logging::warn(&format!("PresentMon 安装失败：{e}")))?;
    capture().error = None;
    Ok("PresentMon 2.6.1 校验通过".into())
}
pub fn status() -> Value {
    let installed = fps_process::installed();
    let pid = fps_window::foreground();
    let c = capture();
    let (status, message) = c.status(c.frame(pid, Instant::now()).is_some());
    json!({"status":status,"message":message,"installed":installed})
}
fn start(c: &mut Capture) {
    if c.running || !c.wanted(Instant::now()) {
        return;
    }
    c.running = true;
    let (epoch, admin) = (c.epoch, c.admin);
    if let Err(e) = thread::Builder::new()
        .name("fps-capture".into())
        .spawn(move || {
            let mut csv = fps_csv::WindowCollector::default();
            let mut next = Instant::now();
            let mut refresh = Instant::now();
            let mut window_pid = fps_window::foreground();
            let mut allowed = fps_window::process_tree(window_pid);
            let result = fps_process::run(
                admin,
                || {
                    let c = capture();
                    epoch != c.epoch || !c.wanted(Instant::now())
                },
                |line| {
                    let now = Instant::now();
                    // 目标窗口与其子进程每秒刷新一次：窗口化程序由 GPU/渲染子进程提交帧，
                    // 目标窗口进程本身往往没有 PresentMon 行。
                    if now >= refresh {
                        refresh = now + Duration::from_secs(1);
                        window_pid = fps_window::foreground();
                        allowed = fps_window::process_tree(window_pid);
                    }
                    csv.push(line, &allowed, now);
                    if now < next {
                        return;
                    }
                    next = now + Duration::from_millis(100);
                    let sample = csv.latest(&allowed, now);
                    let mut c = capture();
                    if epoch == c.epoch && c.wanted(now) {
                        c.latest = sample.map(|(_presenting, at, values)| (window_pid, at, values));
                        WAKE.notify_all();
                    }
                },
            );
            let mut c = capture();
            c.running = false;
            c.latest = None;
            if epoch == c.epoch && (c.wanted(Instant::now()) || (admin && result.is_err())) {
                // 取消 UAC 或异常退出后锁存错误，避免页面轮询反复弹窗。
                c.error = Some(
                    result
                        .err()
                        .unwrap_or_else(|| "PresentMon 已退出，请关闭再开启 FPS 采集".into()),
                );
            }
            WAKE.notify_all();
        })
    {
        c.running = false;
        c.error = Some(e.to_string());
    }
}
pub fn shutdown() {
    let mut c = capture();
    if c.closing {
        return;
    }
    c.closing = true;
    WAKE.notify_all();
    let _wait = WAKE.wait_timeout_while(c, Duration::from_millis(1000), |c| c.running);
    // 退出后顺手清掉残留采集会话（含上次异常退出的）；只清本程序前缀。
    let stopped = crate::fps_process::cleanup_stale_sessions();
    if stopped > 0 {
        crate::logging::info(&format!("退出：已清理 {stopped} 个残留 FPS 采集会话"));
    }
}

pub(crate) fn current_window() -> Value {
    let pid = fps_window::foreground();
    let mode = capture()
        .frame(pid, Instant::now())
        .and_then(|v| v["PresentMode"].as_str())
        .map(str::to_owned);
    fps_window::state(mode.as_deref().map(|m| (pid, m)))
}
fn select(keys: &[String], window: &Value, frame: Option<&Value>) -> Value {
    let mut out = json!({});
    for key in keys {
        if schema().get(key).is_none() {
            continue;
        }
        out[key] = window
            .get(key)
            .or_else(|| frame.and_then(|v| v.get(key)))
            .cloned()
            .unwrap_or(Value::Null);
    }
    out
}
fn needs_csv(keys: &[String]) -> bool {
    keys.iter()
        .any(|key| !WINDOW_KEYS.contains(&key.as_str()) && schema().get(key).is_some())
}
pub fn filtered(keys: &[String]) -> Value {
    let window = current_window();
    let pid = window["pid"].as_u64().unwrap_or(0) as u32;
    let mut c = capture();
    if c.enabled && needs_csv(keys) {
        c.live = Some(Instant::now() + TTL);
        start(&mut c);
    }
    select(keys, &window, c.frame(pid, Instant::now()))
}

fn full(window: Value, frame: Option<&Value>, status: &str, message: &str) -> Value {
    let mut fields = schema().clone();
    for (key, item) in fields.as_object_mut().unwrap() {
        let val = window
            .get(key)
            .or_else(|| frame.and_then(|v| v.get(key)))
            .cloned()
            .unwrap_or(Value::Null);
        if val.is_null() {
            item["reason"] = if WINDOW_KEYS.contains(&key.as_str()) {
                json!("无法确认前台窗口状态")
            } else if frame.is_none() {
                json!(message)
            } else if let Some(cond) = item["condition"].as_str() {
                json!(format!("当前样本未提供有效值。{cond}"))
            } else {
                json!("当前帧未提供有效值")
            };
        }
        item["value"] = val;
    }
    json!({"source":"PresentMon CLI 2.6.1 + Win32", "exportedAt":crate::logging::timestamp(),"status":status,"message":message,"fields":fields})
}
/// 只在专用 HTTP 或 Tauri blocking 线程上调用。不续实时租约。
pub fn snapshot() -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut c = capture();
    let epoch = c.epoch;
    c.readers += 1;
    start(&mut c);
    while epoch == c.epoch && c.wanted(Instant::now()) && Instant::now() < deadline {
        drop(c);
        let pid = fps_window::foreground();
        c = capture();
        if c.frame(pid, Instant::now())
            .is_some_and(|v| !v["presentedFps"].is_null())
        {
            break;
        }
        c = WAKE
            .wait_timeout(c, Duration::from_millis(150))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    drop(c);
    let window = current_window();
    let pid = window["pid"].as_u64().unwrap_or(0) as u32;
    let mut c = capture();
    c.readers -= 1;
    let frame = c.frame(pid, Instant::now()).cloned();
    let (status, message) = c.status(frame.is_some());
    let message = message.to_owned();
    drop(c);
    full(window, frame.as_ref(), status, &message)
}

#[derive(Default)]
struct Events {
    seq: u64,
    items: VecDeque<Value>,
    until: Option<Instant>,
}
impl Events {
    fn record(&mut self, state: Value) {
        if self.items.back().is_some_and(|v| v["state"] == state) {
            return;
        }
        self.seq += 1;
        if self.items.len() >= 64 {
            self.items.pop_front();
        }
        self.items.push_back(json!({"seq":self.seq,"state":state}));
    }
    fn read(&self, since: Option<u64>) -> Value {
        let oldest = self
            .items
            .front()
            .and_then(|v| v["seq"].as_u64())
            .unwrap_or(self.seq);
        let reset = since.is_none_or(|n| n > self.seq || n.saturating_add(1) < oldest);
        let after = if reset {
            self.seq.saturating_sub(1)
        } else {
            since.unwrap_or(0)
        };
        let events: Vec<_> = self
            .items
            .iter()
            .filter(|v| v["seq"].as_u64().unwrap_or(0) > after)
            .collect();
        json!({"seq":self.seq,"reset":reset,"events":events,"state":self.items.back().map(|v|&v["state"])})
    }
}
pub fn changes(since: Option<u64>) -> Value {
    static LOG: LazyLock<Mutex<Events>> = LazyLock::new(Mutex::default);
    let mut log = LOG.lock().unwrap();
    if log.until.is_none() {
        log.record(current_window());
        if thread::Builder::new()
            .name("window-events".into())
            .spawn(|| {
                loop {
                    thread::sleep(Duration::from_millis(150));
                    let mut log = LOG.lock().unwrap();
                    if log.until.is_none_or(|t| t <= Instant::now()) || capture().closing {
                        log.until = None;
                        log.items.clear();
                        break;
                    }
                    log.record(current_window());
                }
            })
            .is_ok()
        {
            log.until = Some(Instant::now());
        }
    }
    if log.until.is_some() {
        log.until = Some(Instant::now() + TTL);
    }
    log.read(since)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_foreground_stall_background_noise_switch_and_resume() {
        let mut csv = fps_csv::Collector::default();
        let mut capture = Capture::default();
        let t = Instant::now();
        csv.push("Application,ProcessID,SwapChainAddress,MsBetweenPresents,PresentMode", 42, t);
        csv.push("a,42,0x1,20,Hardware: Legacy Flip", 42, t);
        for ms in 1..=950 {
            csv.push("wallpaper,99,0x2,2,Composed: Flip",42,t+Duration::from_millis(ms));
        }
        let now=t+Duration::from_millis(950);
        capture.latest=csv.latest_sample(42,now).map(|(at,v)|(42,at,v));
        assert_eq!(capture.frame(42,now).unwrap()["presentedFps"],50.0);
        assert!(capture.frame(99,now).is_none());
        assert!(capture.frame(42,t+Duration::from_millis(1250)).is_none());
        csv.push("a,42,0x1,20,Hardware: Legacy Flip", 0, now);
        assert!(csv.latest_sample(42,now).is_none());
        csv.push("a,42,0x1,20,Hardware: Legacy Flip", 7, now);
        assert!(csv.latest_sample(7,now).is_none());
        csv.push("b,7,0x1,10,Composed: Flip", 7, now);
        assert_eq!(csv.latest_sample(7,now).unwrap().1["presentedFps"],100.0);
        csv.push("a,42,0x1,25,Composed: Flip", 42, now);
        let resumed = csv.latest_sample(42,now).unwrap().1;
        assert_eq!(resumed["presentedFps"],40.0);
        assert_eq!(resumed["PresentMode"],"Composed: Flip");
    }

    #[test]
    fn two_consumers_get_only_requested_fields() {
        let w = json!({"pid":5,"windowMode":"windowed","isFullscreen":false});
        let f = json!({"presentedFps":0,"displayedFps":59,"Application":"game.exe"});
        assert_eq!(
            select(&["presentedFps".into(), "unknown".into()], &w, Some(&f)),
            json!({"presentedFps":0})
        );
        assert_eq!(
            select(&["isFullscreen".into()], &w, Some(&f)),
            json!({"isFullscreen":false})
        );
        assert!(!needs_csv(&[
            "isFullscreen".into(),
            "windowMode".into(),
            "bogus".into()
        ]));
        assert!(needs_csv(&["displayedFps".into()]));
        assert_eq!(
            select(&["displayedFps".into()], &w, None),
            json!({"displayedFps":null})
        );
    }
    #[test]
    fn export_lists_all_fields_even_disabled() {
        let v = full(json!({"isFullscreen":false}), None, "disabled", "已关闭");
        for (key, meta) in schema().as_object().unwrap() {
            for name in ["type", "description", "unit", "condition"] {
                assert!(meta.get(name).is_some(), "{key} {name}");
            }
            let field = &v["fields"][key];
            assert!(field.get("value").is_some());
            assert!(!field["value"].is_null() || field["reason"].is_string());
        }
    }
    #[test]
    #[ignore = "manual performance comparison against local Windows foreground and export workload"]
    fn profile_fps_paths() {
        use std::hint::black_box;
        let window = current_window();
        let mut log = Events::default();
        log.record(window.clone());
        let fields = vec!["displayedFps".to_owned(), "presentedFps".to_owned()];
        let frame = json!({"displayedFps":59.94,"presentedFps":60.01});
        let last = select(&fields, &window, Some(&frame));
        let build = || full(window.clone(), Some(&frame), "live", "正在采集前台程序");
        let sample = json!({"displayedFps":59.94,"presentedFps":60.01,"MsBetweenPresents":16.654,
            "MsBetweenDisplayChange":16.71,"MsGPUBusy":8.63,"MsGPUTime":9.77,"MsCPUBusy":4.33,
            "MsCPUWait":8.19,"MsGPUWait":1.14,"MsGPULatency":3.69,"MsUntilDisplayed":20.51,
            "MsInPresentAPI":0.28,"MsRenderPresentLatency":9.23,"PresentMode":"Composed: Flip",
            "FrameType":"Application","PresentRuntime":"DXGI"});
        let names = [
            "displayedFps",
            "presentedFps",
            "MsBetweenPresents",
            "MsBetweenDisplayChange",
            "MsGPUBusy",
            "MsGPUTime",
            "MsCPUBusy",
            "MsCPUWait",
            "MsGPUWait",
            "MsGPULatency",
            "MsUntilDisplayed",
            "MsInPresentAPI",
            "MsRenderPresentLatency",
            "PresentMode",
            "FrameType",
            "PresentRuntime",
        ];
        for n in [2, 3, 12, 16] {
            let keys: Vec<String> = names[..n].iter().map(|k| k.to_string()).collect();
            let data = select(&keys, &window, Some(&sample));
            assert!(data.as_object().unwrap().values().all(|v| !v.is_null()));
            let body = json!({"fields":keys}).to_string();
            let mut times = Vec::new();
            for _ in 0..10000 {
                let start = Instant::now();
                black_box(select(&keys, &window, Some(&sample)).to_string());
                times.push(start.elapsed().as_nanos());
            }
            times.sort_unstable();
            eprintln!(
                "fields={n} request={} response={} project_p50_ns={} p95_ns={}",
                body.len(),
                data.to_string().len(),
                times[5000],
                times[9500]
            );
        }
        eprintln!(
            "payload_bytes data={} unchanged={} schema={} snapshot={}",
            last.to_string().len(),
            log.read(Some(1)).to_string().len(),
            schema().to_string().len(),
            build().to_string().len()
        );
        let bench = |label: &str, n: usize, f: &dyn Fn()| {
            let mut times = Vec::with_capacity(n);
            for _ in 0..n {
                let now = Instant::now();
                f();
                times.push(now.elapsed().as_nanos());
            }
            times.sort_unstable();
            eprintln!(
                "{label} n={n} p50_ns={} p95_ns={} p99_ns={}",
                times[n / 2],
                times[n * 95 / 100],
                times[n * 99 / 100]
            );
        };
        bench("window", 1000, &|| {
            black_box(current_window());
        });
        bench("fields_json", 1000, &|| {
            black_box(select(&fields, &window, Some(&frame)).to_string());
        });
        bench("unchanged_json", 1000, &|| {
            black_box(log.read(Some(1)).to_string());
        });
        bench("snapshot_json", 250, &|| {
            black_box(build().to_string());
        });
        for concurrency in [1, 4, 16] {
            let barrier = std::sync::Barrier::new(concurrency);
            let mut durations = thread::scope(|scope| {
                let workers: Vec<_> = (0..concurrency)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            (0..250)
                                .map(|_| {
                                    let t = Instant::now();
                                    black_box(filtered(&fields).to_string());
                                    t.elapsed().as_nanos()
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .flat_map(|h| h.join().unwrap())
                    .collect::<Vec<_>>()
            });
            durations.sort_unstable();
            eprintln!(
                "readers={concurrency} p95_ns={} p99_ns={}",
                durations[durations.len() * 95 / 100],
                durations[durations.len() * 99 / 100]
            );
        }
    }

    #[test]
    fn disabled_snapshot_has_exact_schema_and_starts_no_collector() {
        let result = snapshot();
        assert_eq!(result["status"], "disabled");
        let fields = result["fields"].as_object().unwrap();
        let dictionary = schema().as_object().unwrap();
        assert_eq!(fields.len(), 89);
        assert!(fields.keys().eq(dictionary.keys()));
        assert!(fields["displayedFps"]["value"].is_null());
        assert!(fields["displayedFps"]["reason"].is_string());
        let c = capture();
        assert!(!c.running && c.live.is_none() && c.readers == 0);
    }

    #[test]
    fn snapshot_and_realtime_have_independent_lifetimes() {
        let now = Instant::now();
        let mut c = Capture {
            enabled: true,
            readers: 1,
            ..Default::default()
        };
        assert!(c.wanted(now));
        c.readers = 0;
        assert!(!c.wanted(now));
        c.live = Some(now + TTL);
        c.readers += 1;
        c.readers -= 1;
        assert!(c.wanted(now));
        assert!(!c.wanted(now + TTL));
        c.latest = Some((9, now, json!({"displayedFps":60})));
        assert!(c.frame(8, now).is_none());
        assert!(c.frame(9, now + TTL).is_none());
        c.error = Some("cancelled".into());
        assert!(!c.wanted(now));
        c.reset(false, true);
        assert!(c.latest.is_none() && c.live.is_none() && c.error.is_none());
    }
    #[test]
    fn independent_cursors_replay_and_overflow() {
        let mut log = Events::default();
        for mode in ["windowed", "windowed", "exclusive", "borderless"] {
            log.record(json!({"windowMode":mode}));
        }
        assert_eq!(log.read(None)["events"].as_array().unwrap().len(), 1);
        assert_eq!(log.read(Some(1))["events"].as_array().unwrap().len(), 2);
        assert_eq!(
            log.read(Some(2))["events"][0]["state"]["windowMode"],
            "borderless"
        );
        assert_eq!(log.read(Some(3))["events"], json!([]));
        for id in 0..100 {
            log.record(json!({"pid":id}));
        }
        assert_eq!(log.items.len(), 64);
        assert_eq!(log.read(Some(1))["reset"], true);
    }
}
