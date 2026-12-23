//! PresentMon Console v2.6.1 的 stdout CSV。表头决定列位置，原始字段取主链最新一行。
//! https://github.com/GameTechDev/PresentMon/blob/v2.6.1/PresentMon/CsvOutput.cpp
//! OutputThread.cpp:488-536 传入 FrameData。实际表头见 CsvOutput.cpp:154-208、530-672，
//! 行见 308-386、1121-1351，stdout 与文件共用格式，表头和每行都会 fflush。
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

// CommandLine.cpp:392-416、449-486。默认已采集 GPU、显示、输入。显式 --v2_metrics
// 会切换到旧版 V2 列，丢失 MsBetweenPresents 等。硬件测量未增加 CSV 列，
// --track_etw_status 也不在当前 FrameData 的常规输出路径上写列。
pub const CSV_ARGS: &[&str] = &[
    "--track_gpu_video",
    "--track_frame_type",
    "--track_app_timing",
    "--track_hybrid_present",
    "--track_pc_latency",
    "--write_display_metadata",
    "--write_display_time",
    "--write_frame_id",
];

const WINDOW: Duration = Duration::from_secs(1);
const MAX_CHAINS: usize = 16;
const MAX_SAMPLES: usize = 4096;
const MAX_LINE: usize = 16 * 1024;
const MAX_COLUMNS: usize = 128;

// 所有格式的并集，保留 V1 的小写 ms 前缀。标志保留 CSV 的 0/1，地址保持十六进制文本。
const N: &str = "number";
const S: &str = "string";
const BASE: &str = "各格式的前台进程帧";
const MODERN: &str = "默认格式或 --v2_metrics";
const DEFAULT: &str = "默认格式";
const V2: &str = "仅 --v2_metrics";
const V1: &str = "仅 --v1_metrics";
const ETW: &str = "--track_etw_status，v2.6.1 的 FrameData 输出路径无此行数据";

type Field = (&'static str, &'static str, &'static str, &'static str, &'static str);
#[rustfmt::skip]
const FIELDS: &[Field] = &[
    ("Application", S, "", "应用程序文件名", BASE),
    ("ProcessID", N, "", "呈现进程 ID", BASE),
    ("SwapChainAddress", S, "", "交换链地址", BASE),
    ("PresentRuntime", S, "", "呈现运行时，如 DXGI 或 D3D9", MODERN),
    ("SyncInterval", N, "", "请求的同步间隔（刷新周期数）", BASE),
    ("PresentFlags", N, "", "Present 调用标志位", BASE),
    ("VidPnSourceId", N, "", "显示源 ID", "非 V1，--write_display_metadata"),
    ("LayerIndex", N, "", "显示层索引", "非 V1，--write_display_metadata"),
    ("AllowsTearing", N, "", "是否允许画面撕裂（0/1）", "启用显示跟踪"),
    ("PresentMode", S, "", "帧实际使用的呈现模式", "启用显示跟踪"),
    ("FrameType", S, "", "应用帧或驱动生成帧的类型", "非 V1，--track_frame_type，区分生成帧需要应用或驱动支持"),
    ("HybridPresent", N, "", "是否跨显卡复制呈现（0/1）", "非 V1，--track_hybrid_present"),
    ("TimeInMs", N, "ms", "Present 开始相对会话起点的时间", DEFAULT),
    ("TimeInQPC", N, "ticks", "Present 开始时的性能计数器值", "默认格式，--qpc_time"),
    ("TimeInDateTime", S, "", "Present 开始的本地日期时间", "默认格式，--date_time"),
    ("TimeInSeconds", "number|string", "s / ms", "Present 开始时间，V1 为秒或本地日期时间，默认格式的 --qpc_time_ms 实际写毫秒", "V1 或默认格式配 --qpc_time_ms"),
    ("MsBetweenSimulationStart", N, "ms", "相邻模拟开始时间之差", "默认格式，有可用的模拟时间"),
    ("MsBetweenPresents", N, "ms", "相邻 Present 调用开始时间之差", DEFAULT),
    ("MsBetweenDisplayChange", N, "ms", "距上次画面变化的时间", "默认格式，显示跟踪且有显示间隔"),
    ("MsInPresentAPI", N, "ms", "Present API 调用耗时", DEFAULT),
    ("MsRenderPresentLatency", N, "ms", "从 Present 开始到渲染就绪的时间差", DEFAULT),
    ("MsUntilDisplayed", N, "ms", "从 Present 开始到显示的时间差", "默认格式，帧已显示"),
    ("MsPCLatency", N, "ms", "PC Latency 事件估算的输入至显示延迟", "默认格式，显示跟踪和 --track_pc_latency，需要应用支持"),
    ("CPUStartTimeInMs", N, "ms", "CPU 帧开始相对会话起点的时间", DEFAULT),
    ("CPUStartTimeInSeconds", N, "s", "CPU 帧开始相对会话起点的时间", "默认格式的备用时间单位分支"),
    ("CPUStartQPC", N, "ticks", "CPU 帧开始时的性能计数器值", "非 V1，--qpc_time"),
    ("CPUStartQPCTimeInMs", N, "ms", "CPU 帧开始的 QPC 换算时间", "默认格式，--qpc_time_ms"),
    ("CPUStartDateTime", S, "", "CPU 帧开始的本地日期时间", "非 V1，--date_time"),
    ("MsBetweenAppStart", N, "ms", "CPU 帧耗时，忙碌与等待之和", DEFAULT),
    ("MsCPUBusy", N, "ms", "CPU 帧忙碌时间", DEFAULT),
    ("MsCPUWait", N, "ms", "CPU 帧等待时间", DEFAULT),
    ("MsGPULatency", N, "ms", "从 CPU 帧开始到 GPU 工作开始的时间差", "默认格式，GPU 跟踪"),
    ("MsGPUTime", N, "ms", "GPU 帧耗时，忙碌与等待之和", "默认格式，GPU 跟踪"),
    ("MsGPUBusy", N, "ms", "GPU 忙碌时间", "默认格式，GPU 跟踪"),
    ("MsGPUWait", N, "ms", "GPU 等待时间", "默认格式，GPU 跟踪"),
    ("MsVideoBusy", N, "ms", "GPU 视频引擎忙碌时间", "默认格式，--track_gpu_video"),
    ("MsAnimationError", N, "ms", "模拟间隔减显示间隔", "默认格式，有相邻已显示应用帧的时间数据"),
    ("AnimationTime", N, "ms", "相对模拟或会话起点的动画时间", "非 V1，显示跟踪"),
    ("MsFlipDelay", N, "ms", "翻转延迟", "非 V1，显示跟踪且驱动提供数据"),
    ("MsAllInputToPhotonLatency", N, "ms", "输入至显示的延迟", "默认格式，输入跟踪且有相关输入"),
    ("MsClickToPhotonLatency", N, "ms", "鼠标点击至显示的延迟", "默认格式，输入跟踪且有相关点击"),
    ("MsInstrumentedLatency", N, "ms", "应用休眠结束或模拟开始至显示的延迟", "默认格式，--track_app_timing，需要应用插桩"),
    ("DisplayTimeAbs", N, "ms", "显示时刻相对会话起点的时间", "非 V1，--write_display_time，帧已显示"),
    ("FrameId", N, "", "PresentMon 帧 ID", "--write_frame_id"),
    ("PresentId", N, "", "显示呈现 ID", "非 V1，--write_display_metadata"),
    ("AppFrameId", N, "", "应用插桩帧 ID", "非 V1，--write_frame_id 和 --track_app_timing"),
    ("PCLFrameId", N, "", "PC Latency 帧 ID", "非 V1，--write_frame_id 和 --track_pc_latency"),
    ("CPUStartTime", N, "ms", "CPU 帧开始相对会话起点的时间", V2),
    ("CPUStartQPCTime", N, "ms", "CPU 帧开始的 QPC 换算时间", "--v2_metrics 和 --qpc_time_ms"),
    ("FrameTime", N, "ms", "CPU 帧耗时，忙碌与等待之和", V2),
    ("CPUBusy", N, "ms", "CPU 帧忙碌时间", V2),
    ("CPUWait", N, "ms", "CPU 帧等待时间", V2),
    ("GPULatency", N, "ms", "从 CPU 帧开始到 GPU 工作开始的时间差", "--v2_metrics，GPU 跟踪"),
    ("GPUTime", N, "ms", "GPU 帧耗时", "--v2_metrics，GPU 跟踪"),
    ("GPUBusy", N, "ms", "GPU 忙碌时间", "--v2_metrics，GPU 跟踪"),
    ("GPUWait", N, "ms", "GPU 等待时间", "--v2_metrics，GPU 跟踪"),
    ("VideoBusy", N, "ms", "GPU 视频引擎忙碌时间", "--v2_metrics 和 --track_gpu_video"),
    ("DisplayLatency", N, "ms", "CPU 帧开始至显示的延迟", "--v2_metrics，帧已显示"),
    ("DisplayedTime", N, "ms", "当前画面持续到下一次显示变化的时间", "--v2_metrics，有后续显示时刻"),
    ("AnimationError", N, "ms", "模拟间隔减显示间隔", "--v2_metrics，有相邻已显示应用帧的时间数据"),
    ("AllInputToPhotonLatency", N, "ms", "输入至显示的延迟", "--v2_metrics，输入跟踪且有相关输入"),
    ("ClickToPhotonLatency", N, "ms", "鼠标点击至显示的延迟", "--v2_metrics，输入跟踪且有相关点击"),
    ("InstrumentedLatency", N, "ms", "应用插桩至显示的延迟", "--v2_metrics 和 --track_app_timing，需要应用插桩"),
    ("Runtime", S, "", "呈现运行时", V1),
    ("Dropped", N, "", "帧未显示时为 1，已显示时为 0", V1),
    ("msInPresentAPI", N, "ms", "Present API 调用耗时", V1),
    ("msBetweenPresents", N, "ms", "相邻 Present 调用开始时间之差", V1),
    ("msUntilRenderComplete", N, "ms", "从 Present 开始到渲染就绪的时间差", "V1，显示跟踪"),
    ("msUntilDisplayed", N, "ms", "从 Present 开始到显示的时间差", "V1，显示跟踪"),
    ("msBetweenDisplayChange", N, "ms", "距上次画面变化的时间", "V1，显示跟踪"),
    ("msFlipDelay", N, "ms", "翻转延迟，V1 缺失时源端写 0", "V1，显示跟踪"),
    ("msUntilRenderStart", N, "ms", "从 Present 开始到 GPU 工作开始的时间差", "V1，GPU 跟踪"),
    ("msGPUActive", N, "ms", "GPU 活动时间", "V1，GPU 跟踪"),
    ("msGPUVideoActive", N, "ms", "GPU 视频引擎活动时间", "V1，--track_gpu_video"),
    ("msSinceInput", N, "ms", "距输入的时间", "V1，输入跟踪"),
    ("QPCTime", N, "ticks / s", "Present 开始时的 QPC 值，V1 的 --qpc_time_ms 实际换算成秒", "V1，--qpc_time 或 --qpc_time_ms"),
    ("msDisplayTime", N, "s", "显示时刻相对会话起点的时间，V1 源端乘以 0.001", "V1，--write_display_time，帧已显示"),
    ("EtwBufferFillPct", N, "%", "ETW 缓冲区填充率", ETW),
    ("EtwBuffersInUse", N, "", "使用中的 ETW 缓冲区数", ETW),
    ("EtwTotalBuffers", N, "", "ETW 缓冲区总数", ETW),
    ("EtwEventsLost", N, "", "丢失的 ETW 事件数", ETW),
    ("EtwBuffersLost", N, "", "丢失的 ETW 缓冲区数", ETW),
    ("OverflowedPresents", N, "", "缓冲溢出的呈现数", ETW),
];

pub fn schema() -> Value {
    let rates = [
        ("presentedFps", N, "FPS", "主链近 1 秒提交间隔均值的倒数，含未显示的提交", "有效的 MsBetweenPresents、V1 msBetweenPresents 或 V2 FrameTime"),
        ("displayedFps", N, "FPS", "主链近 1 秒显示间隔均值的倒数，包含实际显示的生成帧", "有效的 MsBetweenDisplayChange、V1 msBetweenDisplayChange 或 V2 DisplayedTime"),
    ];
    FIELDS.iter().chain(&rates).map(|&(key, ty, unit, desc, cond)| {
        (key.to_owned(), json!({"type":ty,"unit":unit,"description":desc,"condition":cond}))
    }).collect()
}

// 普通 stdout 行只借用输入，兼容带引号、双引号转义和空列的 CSV。
fn split(mut line: &str) -> Option<Vec<Cow<'_, str>>> {
    let mut cells = Vec::with_capacity(48);
    loop {
        if cells.len() == MAX_COLUMNS { return None; }
        line = line.trim_start();
        let cell = if let Some(quoted) = line.strip_prefix('"') {
            let mut pos = 0;
            loop {
                pos += quoted[pos..].find('"')?;
                if !quoted[pos + 1..].starts_with('"') { break; }
                pos += 2;
            }
            line = quoted[pos + 1..].trim_start();
            let text = &quoted[..pos];
            if text.contains('"') { Cow::Owned(text.replace("\"\"", "\"")) } else { Cow::Borrowed(text) }
        } else {
            let (cell, rest) = line.split_at(line.find(',').unwrap_or(line.len()));
            if cell.contains('"') { return None; }
            line = rest;
            Cow::Borrowed(cell.trim_end())
        };
        cells.push(cell);
        if line.is_empty() { return Some(cells); }
        line = line.strip_prefix(',')?;
    }
}

fn parse(field: &Field, s: &str) -> Option<Value> {
    if s.is_empty() || s.eq_ignore_ascii_case("NA") || s.eq_ignore_ascii_case("N/A") { return None; }
    if field.1 == S || (field.0 == "TimeInSeconds" && s.contains(':')) {
        return Some(Value::from(s));
    }
    // 整型 ID 和 QPC 不经 f64 中转。
    if let Ok(v) = s.parse::<u64>() { return Some(v.into()); }
    let v = s.parse::<f64>().ok()?;
    v.is_finite().then(|| v.into())
}

#[derive(Default)]
struct Header {
    columns: Vec<Option<&'static Field>>,
    pid: usize,
    address: usize,
    v1_short: bool,
}

impl Header {
    fn new(names: &[Cow<'_, str>]) -> Option<Self> {
        let index = |s: &str| names.iter().position(|n| n == s);
        let pid = index("ProcessID")?;
        let address = index("SwapChainAddress")?;
        let columns = names.iter().map(|s| FIELDS.iter().find(|f| f.0 == s)).collect();
        // V1 的 FrameData 重载漏写了表头末尾的 6 个 ETW 字段。
        let v1_short = index("Dropped").is_some() && index("EtwBufferFillPct").is_some_and(|i| i + 6 == names.len());
        Some(Self { columns, pid, address, v1_short })
    }

    #[cfg(test)]
    fn row(&self, cells: Vec<Cow<'_, str>>, pid: u32) -> Option<(u64, Map<String, Value>)> {
        self.row_any(cells, |p| p == pid).map(|(_, address, row)| (address, row))
    }

    fn row_any(
        &self,
        mut cells: Vec<Cow<'_, str>>,
        accept: impl Fn(u32) -> bool,
    ) -> Option<(u32, u64, Map<String, Value>)> {
        // V1 缺少 ETW 数据且文件名含多个逗号时，不能只凭总列数判断格式。
        // 尝试两种宽度，用右侧对齐后的 PID 和地址确认，避免吞掉正文列。
        let application_first = self.columns.first().copied().flatten().is_some_and(|f| f.0 == "Application");
        let (extra, pid, address) = [Some(self.columns.len()), self.v1_short.then(|| self.columns.len() - 6)]
            .into_iter().flatten().find_map(|width| {
                let extra = cells.len().checked_sub(width)?;
                if extra != 0 && !application_first { return None; }
                let offset = |index| index + if index == 0 { 0 } else { extra };
                let pid = cells.get(offset(self.pid))?.parse::<u32>().ok()?;
                if !accept(pid) { return None; }
                let addr = cells.get(offset(self.address))?;
                let address = match addr.strip_prefix("0x").or_else(|| addr.strip_prefix("0X")) {
                    Some(hex) => u64::from_str_radix(hex, 16).ok()?,
                    None => addr.parse::<u64>().ok()?,
                };
                Some((extra, pid, address))
            })?;
        if extra != 0 {
            // 官方 %s 不转义文件名内的逗号，其他列均不含逗号。从右侧对齐。
            let name = cells[..=extra].join(",");
            cells.drain(..extra);
            cells[0] = Cow::Owned(name);
        }
        let row = self.columns.iter().zip(cells).filter_map(|(column, cell)| {
            let field = column.as_ref()?;
            Some((field.0.to_owned(), parse(field, &cell)?))
        }).collect();
        Some((pid, address, row))
    }
}

struct Sample {
    at: Instant,
    presented: f64,
    displayed: f64,
}

#[derive(Default)]
struct Chain {
    latest: Map<String, Value>,
    samples: VecDeque<Sample>,
}

fn fresh(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) < WINDOW
}

impl Chain {
    fn push(&mut self, row: Map<String, Value>, now: Instant) {
        while self.samples.front().is_some_and(|s| !fresh(s.at, now)) || self.samples.len() >= MAX_SAMPLES {
            self.samples.pop_front();
        }
        // MetricsCalculator.cpp:187-227 一次提交可输出多次显示，基础提交间隔会重复。
        // 相同 Present 时刻只记一次提交，显示间隔逐行记。V2 FrameTime 只在应用帧有效。
        let repeated = !self.samples.is_empty() && ["TimeInMs", "TimeInQPC", "TimeInDateTime", "TimeInSeconds"]
            .iter().any(|&k| row.contains_key(k) && row.get(k) == self.latest.get(k));
        let interval = |names: &[&str]| names.iter().find_map(|&k| row.get(k)?.as_f64()).filter(|&v| v > 0.0).unwrap_or_default();
        let presented = if repeated { 0.0 } else { interval(&["MsBetweenPresents", "msBetweenPresents", "FrameTime"]) };
        let displayed = if row.get("Dropped").and_then(Value::as_u64) == Some(1) { 0.0 } else {
            interval(&["MsBetweenDisplayChange", "msBetweenDisplayChange", "DisplayedTime"])
        };
        self.samples.push_back(Sample { at: now, presented, displayed });
        self.latest = row;
    }
}

#[derive(Default, Clone, Copy)]
struct Rate {
    count: usize,
    ms: f64,
}
impl Rate {
    fn add(&mut self, ms: f64) {
        if ms > 0.0 { self.count += 1; self.ms += ms; }
    }
    fn insert(self, row: &mut Map<String, Value>, key: &str) {
        if self.count != 0 {
            let fps = 1000.0 * self.count as f64 / self.ms;
            if fps.is_finite() && fps > 0.0 { row.insert(key.into(), fps.into()); }
        }
    }
}

#[derive(Default)]
#[cfg(test)]
pub struct Collector {
    pid: u32,
    header: Option<Header>,
    chains: BTreeMap<u64, Chain>,
}

#[cfg(test)]
impl Collector {
    pub fn push(&mut self, line: &str, pid: u32, now: Instant) {
        if pid != self.pid {
            self.chains.clear();
            self.pid = pid;
        }
        if line.len() > MAX_LINE { return; }
        let line = line.trim().trim_start_matches('\u{feff}');
        let Some(cells) = split(line) else { return; };
        if line.contains("ProcessID") && cells.iter().any(|s| s == "ProcessID") {
            self.header = Header::new(&cells);
            self.chains.clear();
            return;
        }
        if pid == 0 { return; }
        let Some((address, row)) = self.header.as_ref().and_then(|h| h.row(cells, pid)) else { return; };
        if self.chains.len() >= MAX_CHAINS && !self.chains.contains_key(&address) {
            let oldest = self.chains.iter().min_by_key(|(_, c)| c.samples.back().map(|s| s.at)).map(|(&addr, _)| addr);
            if let Some(key) = oldest { self.chains.remove(&key); }
        }
        self.chains.entry(address).or_default().push(row, now);
    }

    #[cfg(test)]
    pub fn values(&self, pid: u32, now: Instant) -> Value {
        self.latest_sample(pid, now).map_or_else(|| json!({}), |(_, v)| v)
    }

    // Preserve the time of the last row on the selected chain. Unrelated background
    // traffic must not refresh the age of a stalled foreground frame.
    pub fn latest_sample(&self, pid: u32, now: Instant) -> Option<(Instant, Value)> {
        if pid == 0 || pid != self.pid { return None; }
        // ETW 经 stdout 成批到达，按接收时刻截取一秒，速率使用源端的实际帧间隔。
        // 优先显示样本多的链，再比较提交样本数、最近活动时刻，完全平局按地址确定。
        let best = self.chains.values().filter_map(|chain| {
            let last = chain.samples.back()?.at;
            if !fresh(last, now) { return None; }
            let (mut p, mut d) = (Rate::default(), Rate::default());
            for s in chain.samples.iter().rev().take_while(|s| fresh(s.at, now)) {
                p.add(s.presented);
                d.add(s.displayed);
            }
            Some(((d.count, p.count, last), chain, p, d))
        }).max_by_key(|c| c.0);
        let ((_, _, last), chain, p, d) = best?;
        let mut result = chain.latest.clone();
        p.insert(&mut result, "presentedFps");
        d.insert(&mut result, "displayedFps");
        Some((last, Value::Object(result)))
    }
}

/// 面向「多个候选进程（窗口进程 + 其子进程）」的采集器。
///
/// 浏览器 / Electron / WebView2 等窗口化程序常由 GPU 子进程提交帧：
/// 窗口属于主进程，PresentMon 行却来自子进程。这里按进程树收集全部候选，
/// 再选当前最活跃的链，避免只按前台窗口 PID 匹配而拿不到帧率。
#[derive(Default)]
pub struct WindowCollector {
    header: Option<Header>,
    chains: BTreeMap<(u32, u64), Chain>,
    /// 当前主链。多条链计数接近时不来回切换，只有挑战者明显更活跃才换。
    preferred: Option<(u32, u64)>,
}

impl WindowCollector {
    pub fn push(&mut self, line: &str, allowed: &std::collections::HashSet<u32>, now: Instant) {
        if line.len() > MAX_LINE { return; }
        let line = line.trim().trim_start_matches('\u{feff}');
        let Some(cells) = split(line) else { return; };
        if line.contains("ProcessID") && cells.iter().any(|s| s == "ProcessID") {
            self.header = Header::new(&cells);
            self.chains.clear();
            self.preferred = None;
            return;
        }
        if allowed.is_empty() { return; }
        let Some((pid, address, row)) = self.header.as_ref().and_then(|h| h.row_any(cells, |p| allowed.contains(&p))) else { return; };
        let key = (pid, address);
        if self.chains.len() >= MAX_CHAINS && !self.chains.contains_key(&key) {
            let oldest = self.chains.iter().min_by_key(|(_, c)| c.samples.back().map(|s| s.at)).map(|(k, _)| *k);
            if let Some(k) = oldest { self.chains.remove(&k); }
        }
        self.chains.entry(key).or_default().push(row, now);
    }

    /// 在候选进程里挑最活跃的一条链，返回 (提交帧的进程号, 最近帧时间, 字段)。
    ///
    /// 若当前主链仍新鲜，挑战者必须在提交或显示样本数上都不少于它、且至少一项达到
    /// 1.5 倍才切换（滞回），避免 144/165 这类相邻帧率或多条 UI 链造成主值抖动。
    pub fn latest(
        &mut self,
        allowed: &std::collections::HashSet<u32>,
        now: Instant,
    ) -> Option<(u32, Instant, Value)> {
        if allowed.is_empty() { return None; }
        let ranked: Vec<_> = self.chains.iter().filter_map(|(&(pid, address), chain)| {
            if !allowed.contains(&pid) { return None; }
            let last = chain.samples.back()?.at;
            if !fresh(last, now) { return None; }
            let (mut p, mut d) = (Rate::default(), Rate::default());
            for s in chain.samples.iter().rev().take_while(|s| fresh(s.at, now)) {
                p.add(s.presented);
                d.add(s.displayed);
            }
            Some((((d.count, p.count, last, address)), (pid, address), chain, p, d))
        }).collect();
        let best = ranked.iter().max_by_key(|c| c.0)?;
        let current = self.preferred.and_then(|key| ranked.iter().find(|c| c.1 == key));
        let chosen = match current {
            Some(cur) if cur.1 != best.1 => {
                // 滞回：挑战者的显示/提交样本都不少于当前主链，且至少一项达到 1.5 倍才换主链。
                let ((cd, cp, _, _), _, _, _, _) = cur;
                let ((bd, bp, _, _), _, _, _, _) = best;
                if bd >= cd && bp >= cp && (bd * 2 >= cd * 3 || bp * 2 >= cp * 3) {
                    best
                } else {
                    cur
                }
            }
            Some(cur) => cur,
            None => best,
        };
        let ((_, _, last, _), key, chain, p, d) = chosen;
        let mut result = chain.latest.clone();
        p.insert(&mut result, "presentedFps");
        d.insert(&mut result, "displayedFps");
        self.preferred = Some(*key);
        Some((key.0, *last, Value::Object(result)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const PID: u32 = 42;
    const DEFAULT_HEADER: &str = "Application,ProcessID,SwapChainAddress,TimeInMs,MsBetweenPresents,MsBetweenDisplayChange,MsGPUBusy";
    const ETW_HEADER: &str = "EtwBufferFillPct,EtwBuffersInUse,EtwTotalBuffers,EtwEventsLost,EtwBuffersLost,OverflowedPresents";

    fn collector(header: &str, now: Instant) -> Collector {
        let mut collector = Collector::default();
        collector.push(header, PID, now);
        collector
    }

    fn assert_rate(values: &Value, key: &str, expected: f64) {
        let actual = values[key].as_f64().unwrap_or_else(|| panic!("missing {key} in {values}"));
        assert!((actual - expected).abs() < 1e-9, "{key}: {actual} != {expected}");
    }

    #[test]
    fn csv_supports_quotes_escapes_empty_cells_and_unicode() {
        let cells = split("  \"游戏,\"\"测试\"\".exe\" , 42,,DXGI, ").unwrap();
        assert_eq!(cells, vec!["游戏,\"测试\".exe", "42", "", "DXGI", ""]);
        assert!(matches!(cells[0], Cow::Owned(_)));
        let plain = split("game.exe,42").unwrap();
        assert!(plain.iter().all(|cell| matches!(cell, Cow::Borrowed(_))));
        assert_eq!(split("\"a\",\"b\"").unwrap(), vec!["a", "b"]);
    }

    #[test]
    fn csv_rejects_broken_quotes_and_excessive_columns() {
        for line in ["\"unfinished", "un\"quoted", "\"closed\"tail,42", "\"a\"\""] {
            assert!(split(line).is_none(), "accepted {line}");
        }
        assert_eq!(split(&vec!["x"; MAX_COLUMNS].join(",")).unwrap().len(), MAX_COLUMNS);
        assert!(split(&vec!["x"; MAX_COLUMNS + 1].join(",")).is_none());
    }

    #[test]
    fn default_format_uses_source_intervals_and_latest_raw_fields() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        // Both samples arrive in one stdout batch, so arrival spacing cannot determine FPS.
        collector.push("game.exe,42,0xA,100,10,5,2", PID, now);
        collector.push("game.exe,42,0xA,120,30,15,7", PID, now);
        let values = collector.values(PID, now);
        assert_rate(&values, "presentedFps", 50.0);
        assert_rate(&values, "displayedFps", 100.0);
        assert_eq!(values["TimeInMs"], 120);
        assert_eq!(values["MsBetweenPresents"], 30);
        assert_eq!(values["MsGPUBusy"], 7);
        assert_eq!(values["SwapChainAddress"], "0xA");
    }

    #[test]
    fn v1_dropped_frames_count_only_towards_presented_rate() {
        let now = Instant::now();
        let mut collector = collector("Application,ProcessID,SwapChainAddress,Runtime,Dropped,TimeInSeconds,msBetweenPresents,msBetweenDisplayChange,msDisplayTime", now);
        collector.push("game.exe,42,0xA,DXGI,0,1.0,10,20,1.01", PID, now);
        collector.push("game.exe,42,0xA,DXGI,1,1.01,30,999,NA", PID, now);
        let values = collector.values(PID, now);
        assert_rate(&values, "presentedFps", 50.0);
        assert_rate(&values, "displayedFps", 50.0);
        assert_eq!(values["Dropped"], 1);
        assert_eq!(values["Runtime"], "DXGI");
        assert!(values.get("msDisplayTime").is_none());
        assert!(values.get("PresentRuntime").is_none());
    }

    #[test]
    fn v2_frame_time_excludes_zero_generated_frames_but_keeps_their_display_time() {
        let now = Instant::now();
        let mut collector = collector("Application,ProcessID,SwapChainAddress,PresentRuntime,CPUStartTime,FrameType,FrameTime,DisplayedTime", now);
        collector.push("game.exe,42,10,DXGI,100,Application,20,10", PID, now);
        collector.push("game.exe,42,10,DXGI,100,Intel XeSS-FG,0,10", PID, now);
        let values = collector.values(PID, now);
        assert_rate(&values, "presentedFps", 50.0);
        assert_rate(&values, "displayedFps", 100.0);
        assert_eq!(values["FrameType"], "Intel XeSS-FG");
        assert_eq!(values["FrameTime"], 0);
    }

    #[test]
    fn repeated_present_timestamps_count_once_for_every_default_time_format() {
        let now = Instant::now();
        for (key, first, second) in [
            ("TimeInMs", "100", "120"),
            ("TimeInQPC", "18446744073709551614", "18446744073709551615"),
            ("TimeInDateTime", "2026-12-14 12:00:00.001", "2026-12-14 12:00:00.021"),
            ("TimeInSeconds", "1.0", "1.02"),
        ] {
            let header = format!("Application,ProcessID,SwapChainAddress,{key},MsBetweenPresents,MsBetweenDisplayChange");
            let mut collector = collector(&header, now);
            for timestamp in [first, first, second] {
                collector.push(&format!("game.exe,42,0xA,{timestamp},20,10"), PID, now);
            }
            let chain = collector.chains.get(&10).unwrap();
            assert_eq!(chain.samples.iter().filter(|s| s.presented > 0.0).count(), 2, "{key}");
            assert_rate(&collector.values(PID, now), "displayedFps", 100.0);
        }
    }

    #[test]
    fn reordered_header_unknown_columns_bom_and_exact_integer_ids_are_supported() {
        let now = Instant::now();
        let mut collector = collector("\u{feff}FutureColumn,PresentId,SwapChainAddress,MsBetweenPresents,ProcessID,Application,TimeInQPC\r\n", now);
        collector.push("ignored,18446744073709551615,0XFF,12.5,42,游戏.exe,9007199254740993\r\n", PID, now);
        let values = collector.values(PID, now);
        assert_eq!(values["PresentId"].as_u64(), Some(u64::MAX));
        assert_eq!(values["TimeInQPC"].as_u64(), Some(9_007_199_254_740_993));
        assert_eq!(values["Application"], "游戏.exe");
        assert!(values.get("FutureColumn").is_none());
        assert_rate(&values, "presentedFps", 80.0);
    }

    #[test]
    fn official_unescaped_application_commas_are_rejoined_from_the_right() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        collector.push("game,测试,edition.exe,42,0xA,100,10,5,2", PID, now);
        assert_eq!(collector.values(PID, now)["Application"], "game,测试,edition.exe");
        collector.push("\"game,\"\"测试\"\".exe\",42,0xA,110,10,5,2", PID, now);
        assert_eq!(collector.values(PID, now)["Application"], "game,\"测试\".exe");
    }

    #[test]
    fn v1_frame_data_accepts_missing_six_etw_cells_and_full_rows() {
        let now = Instant::now();
        let header = format!("Application,ProcessID,SwapChainAddress,Dropped,TimeInSeconds,msBetweenPresents,{ETW_HEADER}");
        let mut collector = collector(&header, now);
        collector.push("game,edition.exe,42,0xA,0,1,20", PID, now);
        let values = collector.values(PID, now);
        assert_rate(&values, "presentedFps", 50.0);
        assert_eq!(values["Application"], "game,edition.exe");
        assert!(values.get("EtwBufferFillPct").is_none());
        // Seven commas make this short row wider than the complete ETW header.
        collector.push("a,b,c,d,e,f,g,h.exe,42,0xA,0,1.5,20", PID, now);
        assert_eq!(collector.values(PID, now)["Application"], "a,b,c,d,e,f,g,h.exe");
        assert!(collector.values(PID, now).get("EtwBufferFillPct").is_none());
        collector.push("game.exe,42,0xA,0,2,20,1.5,2,3,4,5,6", PID, now);
        assert_eq!(collector.values(PID, now)["OverflowedPresents"], 6);
        assert_eq!(collector.values(PID, now)["EtwBufferFillPct"], 1.5);
    }

    #[test]
    fn missing_invalid_and_nonfinite_metrics_are_omitted_without_reusing_previous_values() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        collector.push("game.exe,42,0xA,100,20,10,2", PID, now);
        collector.push("game.exe,42,0xA,120,NA,NaN,N/A", PID, now);
        let values = collector.values(PID, now);
        for key in ["MsBetweenPresents", "MsBetweenDisplayChange", "MsGPUBusy"] {
            assert!(values.get(key).is_none(), "{key}");
        }
        assert_rate(&values, "presentedFps", 50.0);
        assert_rate(&values, "displayedFps", 100.0);
        for metric in ["", "na", "n/a", "NaN", "inf", "-inf", "1e999", "garbage"] {
            let field = FIELDS.iter().find(|f| f.0 == "MsGPUBusy").unwrap();
            assert_eq!(parse(field, metric), None, "{metric}");
        }
    }

    #[test]
    fn zero_and_negative_intervals_do_not_produce_rates_but_remain_raw() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        collector.push("game.exe,42,0xA,100,0,-5,0", PID, now);
        let values = collector.values(PID, now);
        assert!(values.get("presentedFps").is_none());
        assert!(values.get("displayedFps").is_none());
        assert_eq!(values["MsBetweenPresents"], 0);
        assert_eq!(values["MsBetweenDisplayChange"].as_f64(), Some(-5.0));
        assert_eq!(values["MsGPUBusy"], 0);
    }

    #[test]
    fn malformed_rows_other_processes_and_oversized_lines_do_not_replace_latest() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        collector.push("game.exe,42,0xA,100,20,10,2", PID, now);
        let original = collector.values(PID, now);
        for row in [
            "game.exe,43,0xA,200,10,5,3",
            "game.exe,not-a-pid,0xA,200,10,5,3",
            "game.exe,42,0xNOPE,200,10,5,3",
            "game.exe,42,18446744073709551616,200,10,5,3",
            "game.exe,42,0xA,200,10,5",
            "\"unfinished,42,0xA,200,10,5,3",
            "PresentMon diagnostic text",
            "",
        ] {
            collector.push(row, PID, now);
            assert_eq!(collector.values(PID, now), original, "{row}");
        }
        collector.push(&"x".repeat(MAX_LINE + 1), PID, now);
        assert_eq!(collector.values(PID, now), original);
    }

    #[test]
    fn absent_invalid_and_replaced_headers_cannot_leak_previous_samples() {
        let now = Instant::now();
        let mut collector = Collector::default();
        collector.push("game.exe,42,0xA,100,20,10,2", PID, now);
        assert_eq!(collector.values(PID, now), json!({}));
        collector.push(DEFAULT_HEADER, PID, now);
        collector.push("game.exe,42,0xA,100,20,10,2", PID, now);
        collector.push("Application,ProcessID,MsBetweenPresents", PID, now);
        assert_eq!(collector.values(PID, now), json!({}));
        collector.push("game.exe,42,20", PID, now);
        assert_eq!(collector.values(PID, now), json!({}));
        collector.push(DEFAULT_HEADER, PID, now);
        collector.push("game.exe,42,0xA,120,40,20,3", PID, now);
        assert_rate(&collector.values(PID, now), "presentedFps", 25.0);
        collector.push(DEFAULT_HEADER, PID, now);
        assert_eq!(collector.values(PID, now), json!({}));
    }

    #[test]
    fn foreground_changes_clear_chains_but_reuse_the_header() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        collector.push("game.exe,42,0xA,100,10,5,2", PID, now);
        assert_eq!(collector.values(43, now), json!({}));
        assert_eq!(collector.values(0, now), json!({}));
        collector.push("other.exe,43,0xB,200,40,20,3", 43, now);
        assert_rate(&collector.values(43, now), "presentedFps", 25.0);
        assert_eq!(collector.values(PID, now), json!({}));
        collector.push("game.exe,42,0xA,300,20,10,4", PID, now);
        assert_rate(&collector.values(PID, now), "presentedFps", 50.0);
        collector.push("diagnostic", 0, now);
        assert_eq!(collector.values(PID, now), json!({}));
        assert!(collector.chains.is_empty());
    }

    #[test]
    fn samples_expire_at_exactly_one_second_and_queries_do_not_refresh_them() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        collector.push("game.exe,42,0xA,100,10,5,2", PID, now);
        let later = now + Duration::from_millis(500);
        collector.push("game.exe,42,0xA,120,30,15,3", PID, later);
        assert_rate(&collector.values(PID, now + WINDOW - Duration::from_nanos(1)), "presentedFps", 50.0);
        assert_rate(&collector.values(PID, now + WINDOW), "presentedFps", 1000.0 / 30.0);
        assert_eq!(collector.values(PID, later + WINDOW), json!({}));
        collector.push("game.exe,42,0xA,120,40,20,4", PID, later + WINDOW);
        assert_rate(&collector.values(PID, later + WINDOW), "presentedFps", 25.0);
        assert_eq!(collector.chains[&10].samples.len(), 1);
    }

    #[test]
    fn main_chain_prefers_display_count_then_present_count_then_recency_then_address() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        collector.push("game.exe,42,0xA,100,10,5,2", PID, now);
        for timestamp in 1..=3 {
            collector.push(&format!("game.exe,42,0xB,{timestamp},1,NA,3"), PID, now);
        }
        assert_eq!(collector.values(PID, now)["SwapChainAddress"], "0xA");
        collector.push("game.exe,42,0xB,4,20,10,3", PID, now);
        assert_eq!(collector.values(PID, now)["SwapChainAddress"], "0xB");

        let mut collector = self::collector(DEFAULT_HEADER, now);
        collector.push("game.exe,42,0xB,100,20,10,3", PID, now);
        collector.push("game.exe,42,0xA,100,10,5,2", PID, now + Duration::from_millis(1));
        assert_eq!(collector.values(PID, now + Duration::from_millis(1))["SwapChainAddress"], "0xA");
        collector.push("game.exe,42,0xB,100,NA,NA,3", PID, now + Duration::from_millis(1));
        assert_eq!(collector.values(PID, now + Duration::from_millis(1))["SwapChainAddress"], "0xB");
        assert_rate(&collector.values(PID, now + Duration::from_millis(1)), "presentedFps", 50.0);
    }

    #[test]
    fn expired_high_activity_chain_does_not_hide_a_fresh_chain() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        for timestamp in 1..=3 {
            collector.push(&format!("game.exe,42,0xA,{timestamp},10,5,2"), PID, now);
        }
        collector.push("game.exe,42,0xB,100,40,20,3", PID, now + WINDOW);
        let values = collector.values(PID, now + WINDOW);
        assert_eq!(values["SwapChainAddress"], "0xB");
        assert_rate(&values, "presentedFps", 25.0);
    }

    #[test]
    fn chain_and_sample_counts_remain_bounded() {
        let now = Instant::now();
        let mut collector = collector(DEFAULT_HEADER, now);
        for address in 0..=MAX_CHAINS {
            collector.push(&format!("game.exe,42,{address},100,10,5,2"), PID, now + Duration::from_millis(address as u64));
        }
        assert_eq!(collector.chains.len(), MAX_CHAINS);
        assert!(!collector.chains.contains_key(&0));
        let later = now + Duration::from_millis(100);
        for timestamp in 0..=MAX_SAMPLES {
            collector.push(&format!("game.exe,42,1,{timestamp},10,5,2"), PID, later);
        }
        assert_eq!(collector.chains[&1].samples.len(), MAX_SAMPLES);
        assert_rate(&collector.values(PID, later), "presentedFps", 100.0);
    }

    #[test]
    fn schema_has_unique_complete_metadata_and_preserves_source_names_and_units() {
        let schema = schema();
        let fields = schema.as_object().unwrap();
        let unique: BTreeSet<_> = FIELDS.iter().map(|f| f.0).collect();
        assert_eq!(unique.len(), FIELDS.len());
        assert_eq!(fields.len(), FIELDS.len() + 2);
        for &(key, ty, unit, description, condition) in FIELDS {
            assert_eq!(fields[key], json!({"type": ty, "unit": unit, "description": description, "condition": condition}));
            assert!(!description.is_empty() && !condition.is_empty(), "{key}");
            assert!(["number", "string", "number|string"].contains(&ty));
        }
        for key in ["presentedFps", "displayedFps"] {
            assert_eq!(fields[key]["type"], "number");
            assert_eq!(fields[key]["unit"], "FPS");
        }
        assert_eq!(fields["TimeInSeconds"]["type"], "number|string");
        assert_eq!(fields["msDisplayTime"]["unit"], "s");
        assert_eq!(fields["CPUStartQPCTime"]["unit"], "ms");
        assert_eq!(fields["QPCTime"]["unit"], "ticks / s");
        assert!(fields.contains_key("MsBetweenPresents") && fields.contains_key("msBetweenPresents"));
        assert!(!CSV_ARGS.contains(&"--v2_metrics") && !CSV_ARGS.contains(&"--v1_metrics"));
    }

    #[test]
    fn schema_covers_the_v261_default_v2_and_v1_header_union() {
        // Literal column lists transcribed from CsvOutput.cpp WriteCsvHeader, not from FIELDS.
        let headers = [
            "Application,ProcessID,SwapChainAddress,PresentRuntime,SyncInterval,PresentFlags,VidPnSourceId,LayerIndex,AllowsTearing,PresentMode,FrameType,HybridPresent,TimeInMs,MsBetweenSimulationStart,MsBetweenPresents,MsBetweenDisplayChange,MsInPresentAPI,MsRenderPresentLatency,MsUntilDisplayed,MsPCLatency,CPUStartTimeInMs,MsBetweenAppStart,MsCPUBusy,MsCPUWait,MsGPULatency,MsGPUTime,MsGPUBusy,MsGPUWait,MsVideoBusy,MsAnimationError,AnimationTime,MsFlipDelay,MsAllInputToPhotonLatency,MsClickToPhotonLatency,MsInstrumentedLatency,DisplayTimeAbs,FrameId,PresentId,AppFrameId,PCLFrameId",
            "CPUStartTime,FrameTime,CPUBusy,CPUWait,GPULatency,GPUTime,GPUBusy,GPUWait,VideoBusy,DisplayLatency,DisplayedTime,AnimationError,AllInputToPhotonLatency,ClickToPhotonLatency,InstrumentedLatency",
            "Runtime,Dropped,TimeInSeconds,msInPresentAPI,msBetweenPresents,msUntilRenderComplete,msUntilDisplayed,msBetweenDisplayChange,msFlipDelay,msUntilRenderStart,msGPUActive,msGPUVideoActive,msSinceInput,QPCTime,msDisplayTime",
            "TimeInQPC,TimeInDateTime,CPUStartTimeInSeconds,CPUStartQPC,CPUStartQPCTimeInMs,CPUStartDateTime,CPUStartQPCTime",
            ETW_HEADER,
        ];
        let schema = schema();
        let mut expected = BTreeSet::new();
        for header in headers {
            for key in header.split(',') {
                assert!(schema.get(key).is_some(), "missing {key}");
                expected.insert(key);
            }
        }
        assert_eq!(expected.len(), FIELDS.len());
    }

    #[test]
    fn v1_datetime_is_text_while_numeric_seconds_are_numbers() {
        let field = FIELDS.iter().find(|f| f.0 == "TimeInSeconds").unwrap();
        let datetime = "2026-12-14 12:34:56.123456789";
        assert_eq!(parse(field, datetime), Some(json!(datetime)));
        assert_eq!(parse(field, "1.25"), Some(json!(1.25)));
    }
    #[test]
    fn window_collector_hysteresis_keeps_main_chain_until_challenger_is_clearly_busier() {
        let now = Instant::now();
        let mut wc = WindowCollector::default();
        let header = "Application,ProcessID,SwapChainAddress,TimeInMs,MsBetweenPresents,MsBetweenDisplayChange";
        wc.push(header, &Default::default(), now);
        let allowed: std::collections::HashSet<u32> = [10u32, 20].into_iter().collect();
        for i in 0..10 {
            wc.push(&format!("app.exe,10,0xA,{},10,10", i * 10), &allowed, now);
        }
        for i in 0..9 {
            wc.push(&format!("child.exe,20,0xB,{},10,10", i * 10), &allowed, now);
        }
        assert_eq!(wc.latest(&allowed, now).unwrap().0, 10);
        // 挑战者仅略多（12 vs 10，未到 1.5 倍），保持当前主链。
        for i in 9..12 {
            wc.push(&format!("child.exe,20,0xB,{},10,10", i * 10), &allowed, now);
        }
        assert_eq!(wc.latest(&allowed, now).unwrap().0, 10);
        // 挑战者达到 16 vs 10，明显更活跃，切换。
        for i in 12..16 {
            wc.push(&format!("child.exe,20,0xB,{},10,10", i * 10), &allowed, now);
        }
        assert_eq!(wc.latest(&allowed, now).unwrap().0, 20);
    }

    #[test]
    fn window_collector_picks_most_active_child_presenter_and_respects_allowed() {
        let now = Instant::now();
        let mut wc = WindowCollector::default();
        let header = "Application,ProcessID,SwapChainAddress,TimeInMs,MsBetweenPresents,MsBetweenDisplayChange";
        wc.push(header, &Default::default(), now);
        let allowed: std::collections::HashSet<u32> = [10u32, 20].into_iter().collect();
        // 窗口主进程 10 不提交帧；GPU 子进程 20 以 6.9ms 间隔提交。
        for i in 0..8 {
            let t = 100 + i * 7;
            wc.push(&format!("app.exe,20,0xA,{t},6.9,6.9"), &allowed, now);
        }
        let (pid, _, v) = wc.latest(&allowed, now).expect("child presenter");
        assert_eq!(pid, 20);
        assert!((v["presentedFps"].as_f64().unwrap() - 144.9).abs() < 3.0);
        // 只允许主进程时不得把子进程的帧算到主进程。
        let only_root: std::collections::HashSet<u32> = [10u32].into_iter().collect();
        assert!(wc.latest(&only_root, now).is_none());
        // 切到另一个候选窗口：旧窗口的行被忽略。
        let other: std::collections::HashSet<u32> = [30u32].into_iter().collect();
        wc.push("other.exe,30,0xB,100,16.7,16.7", &other, now);
        wc.push("other.exe,30,0xB,117,16.7,16.7", &other, now);
        assert!(wc.latest(&other, now).is_some());
    }
}
