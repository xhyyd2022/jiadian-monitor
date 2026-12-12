//! 外设电量：TOML 协议库的加载、端点匹配、收发执行与后台轮询。
//!
//! 数据在 exe 同级的 `peripherals/`（开发时是 `app/peripherals/`），格式见那里的 `README.md`。
//! 本模块只做四件事：
//!
//! 1. `dir()` + `load_cached()`：读盘并把 TOML 解析成结构（文件没变就用缓存）；
//! 2. `resolve()`：拿 HID 端点去 `index.toml` 查品牌与协议档位，再用 `match` 校验；
//! 3. `run_protocol()`：照协议发指令、挑回包、算电量与附加字段；
//! 4. `spawn()`：后台线程定时枚举 + 轮询，结果放进 `STATE` 给界面和 HTTP API 用。
//!
//! 设计底线：**读不到就报错，不猜**。任何解析失败都变成一条 `error`，界面显示「未知」。

pub mod expr;
pub mod hid;
pub mod model;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use model::{HexByte, MatchSpec, Protocol, RxSpec, Transport, TxFrame};

// ---------------------------------------------------------------- 目录与缓存

/// 协议库目录：exe 同级的 `peripherals` → 当前目录的 `peripherals` → 开发树。
///
/// 这里返回的是**运行时**解析出来的绝对路径，任何地方都不写死盘符或安装目录：
/// 换台机器、换个目录跑，结果自然跟着变。
pub fn dir() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            cands.push(p.join("peripherals"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        cands.push(cwd.join("peripherals"));
    }
    #[cfg(debug_assertions)]
    {
        cands.push(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("peripherals"),
        );
    }
    cands.into_iter().find(|p| p.is_dir())
}

/// 相对当前进程的路径标签，形如 `<程序目录>\peripherals`。
///
/// 界面、日志、截图里一律用这个：不把本机的盘符和安装位置写死到任何地方，
/// 换台机器换个目录，标签自动跟着变。要给人真正打开目录时走资源管理器
/// （见 `lib.rs` 的 `peripherals_open_dir` 命令），而不是把绝对路径印在界面上。
pub fn dir_label(dir: &Path) -> String {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(base) = exe_dir {
        if let Ok(rel) = dir.strip_prefix(&base) {
            let rel = rel.to_string_lossy().replace('/', "\\");
            if !rel.is_empty() {
                return format!("<程序目录>\\{rel}");
            }
        }
    }
    dir.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "peripherals".to_string())
}

/// 当前可执行文件名（`jiadian-monitor.exe`）。界面上的示例命令行用它，不写死。
pub fn exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "jiadian-monitor.exe".to_string())
}

/// 读盘结果的缓存。键是「index.toml + brands/ 下全部文件的 mtime+大小」。
struct Cache {
    stamp: String,
    loaded: Option<Arc<Loaded>>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    stamp: String::new(),
    loaded: None,
});

/// 解析好的协议库。
pub struct Loaded {
    pub dir: PathBuf,
    pub index: model::Index,
    pub brands: BTreeMap<String, model::BrandFile>,
    pub errors: Vec<String>,
}

fn file_stamp(p: &Path) -> String {
    match std::fs::metadata(p) {
        Ok(m) => {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{t}:{}", m.len())
        }
        Err(_) => "missing".into(),
    }
}

fn dir_stamp(dir: &Path) -> String {
    let mut parts = vec![file_stamp(&dir.join("index.toml"))];
    if let Ok(rd) = std::fs::read_dir(dir.join("brands")) {
        let mut v: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .map(|e| {
                format!(
                    "{}={}",
                    e.file_name().to_string_lossy(),
                    file_stamp(&e.path())
                )
            })
            .collect();
        v.sort();
        parts.extend(v);
    }
    parts.join("|")
}

fn load_dir(dir: &Path) -> Result<Loaded, String> {
    // 报错里只写文件名、不写绝对路径 —— 这些字符串会直接出现在界面上。
    let p = dir.join("index.toml");
    if !p.is_file() && dir.join("index.json").is_file() {
        return Err(
            "检测到旧版 JSON 协议库。新版只读取 TOML：请用新版覆盖安装后运行「清除旧版协议」，或手动删除 peripherals 下的 *.json"
                .to_string(),
        );
    }
    let src = std::fs::read_to_string(&p).map_err(|e| format!("读不到 index.toml：{e}"))?;
    let index: model::Index =
        toml::from_str(&src).map_err(|e| format!("index.toml 解析失败：{e}"))?;

    let mut brands = BTreeMap::new();
    let mut errors = Vec::new();
    for (key, r) in &index.brands {
        let bp = dir.join(&r.file);
        match std::fs::read_to_string(&bp) {
            Ok(s) => match toml::from_str::<model::BrandFile>(&s) {
                Ok(bf) => {
                    brands.insert(key.clone(), bf);
                }
                Err(e) => errors.push(format!("{} 解析失败：{e}", r.file)),
            },
            Err(e) => errors.push(format!("读不到 {}：{e}", r.file)),
        }
    }
    Ok(Loaded {
        dir: dir.to_path_buf(),
        index,
        brands,
        errors,
    })
}

/// 读盘（带缓存）。文件有改动立刻生效，不需要重启。
pub fn load_cached() -> Result<Arc<Loaded>, String> {
    let dir = dir().ok_or_else(|| {
        "找不到 peripherals 目录（应在 exe 同级，或当前目录下的 peripherals）".to_string()
    })?;
    let stamp = dir_stamp(&dir);
    {
        let c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if c.stamp == stamp {
            if let Some(ld) = &c.loaded {
                return Ok(ld.clone());
            }
        }
    }
    let ld = Arc::new(load_dir(&dir)?);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.stamp = stamp;
    c.loaded = Some(ld.clone());
    Ok(ld)
}

// ---------------------------------------------------------------- 匹配解析

/// 一个 HID 端点匹配到的完整读取方案。
#[derive(Clone, Copy)]
struct Resolved<'a> {
    brand_key: &'a str,
    brand_name: &'a str,
    protocol_name: &'a str,
    protocol: &'a Protocol,
    /// `index.toml` 里命中的条目；走公版兜底时为 `None`（没登记就没有型号/分类可继承）。
    entry: Option<&'a model::DeviceEntry>,
}

fn match_endpoint(m: Option<&MatchSpec>, ep: &hid::Endpoint) -> bool {
    let Some(m) = m else { return true };
    if let Some(v) = m.usage_page {
        if ep.usage_page != v.0 {
            return false;
        }
    }
    if let Some(v) = m.usage {
        if ep.usage != v.0 {
            return false;
        }
    }
    if let Some(v) = m.input_length {
        if ep.input_len != v {
            return false;
        }
    }
    if let Some(v) = m.output_length {
        if ep.output_len != v {
            return false;
        }
    }
    if let Some(v) = m.feature_length {
        if ep.feature_len != v {
            return false;
        }
    }
    if let Some(s) = &m.product_like {
        let needle = s.to_lowercase();
        if !ep.product.to_lowercase().contains(&needle) {
            return false;
        }
    }
    true
}

/// 给一个 HID 端点选品牌与协议档位：精确 VID:PID 优先于通配，指名档位优先于其它。
/// 公版兜底：`index.toml` 里没登记的设备，只要端点对得上 `brands/generic.toml` 的档位就照读。
///
/// 约定是「默认公版，读不到再报错」——不是「没收录就消失」。标准 HID 电量
/// （UsagePage 0006 / Usage 0020）本来就是协议自带的，不少无线键鼠/手柄直接按这个报，
/// 没理由因为查不到 VID:PID 就把整台设备丢掉。
fn generic_fallback<'a>(ld: &'a Loaded, ep: &hid::Endpoint) -> Option<Resolved<'a>> {
    let bf = ld.brands.get("generic")?;
    let brand_name = ld
        .index
        .brands
        .get("generic")
        .map(|b| if b.name.is_empty() { "generic" } else { b.name.as_str() })
        .unwrap_or("通用 HID");
    let mut names: Vec<&str> = Vec::new();
    if let Some(p) = bf.default.as_deref() {
        names.push(p);
    }
    for k in bf.protocols.keys() {
        if !names.iter().any(|n| *n == k.as_str()) {
            names.push(k.as_str());
        }
    }
    for n in names {
        let Some((k, pr)) = bf.protocols.get_key_value(n) else {
            continue;
        };
        if !match_endpoint(pr.match_spec.as_ref(), ep) {
            continue;
        }
        return Some(Resolved {
            brand_key: "generic",
            brand_name,
            protocol_name: k.as_str(),
            protocol: pr,
            entry: None,
        });
    }
    None
}

/// PID 命中、VID 没命中的候选档位。
///
/// 场景：`index.toml` 登记的是 `3554:F503`，用户手里是换壳/换接收器的同款 —— PID 认得、VID 没收录。
/// 老逻辑按 VID:PID 精确匹配，一台对不上就整台消失。这里把「同 PID 但不同 VID」的条目的档位
/// 按顺序列出来，交给 `probe_once()` 真机试：谁先读回合法电量就用谁。
fn loose_candidates<'a>(ld: &'a Loaded, ep: &hid::Endpoint) -> Vec<Resolved<'a>> {
    let mut out: Vec<Resolved<'a>> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    // 只认「PID 是写死的具体值」的条目。`pid: "*"` 的含义是「这个 VID 下所有型号」，
    // 拿它去按 PID 猜品牌等于对全机设备乱试——本机实测会把主板灯效、USB 音频都写一遍。
    if !looks_like_peripheral(ep) {
        return out;
    }
    for d in &ld.index.devices {
        if !matches!(d.pid, model::VidPid::Exact(_)) || !d.pid.matches(ep.pid) {
            continue;
        }
        if d.vid.matches(ep.vid) {
            continue;
        }
        let Some(brand_ref) = ld.index.brands.get(&d.brand) else {
            continue;
        };
        let Some(bf) = ld.brands.get(&d.brand) else {
            continue;
        };
        let mut names: Vec<&str> = Vec::new();
        if let Some(p) = d.protocol.as_deref() {
            names.push(p);
        }
        if let Some(p) = bf.default.as_deref() {
            if !names.contains(&p) {
                names.push(p);
            }
        }
        for k in bf.protocols.keys() {
            if !names.iter().any(|n| *n == k.as_str()) {
                names.push(k.as_str());
            }
        }
        for n in names {
            let Some((k, pr)) = bf.protocols.get_key_value(n) else {
                continue;
            };
            if !match_endpoint(pr.match_spec.as_ref(), ep) {
                continue;
            }
            let key = (d.brand.clone(), k.to_string());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            out.push(Resolved {
                brand_key: d.brand.as_str(),
                brand_name: if brand_ref.name.is_empty() {
                    d.brand.as_str()
                } else {
                    brand_ref.name.as_str()
                },
                protocol_name: k.as_str(),
                protocol: pr,
                entry: Some(d),
            });
        }
    }
    out
}

/// 打开设备真试一遍：先试只读档位（Feature / Input），再试要写查询帧的 Output 档位。
/// 返回第一个读回合法电量的方案。
///
/// 只在「PID 命中、VID 没命中」时用，候选集来自同一 PID 的登记条目，不会拿无关设备的协议乱写。
fn probe_once<'a>(ld: &'a Loaded, ep: &hid::Endpoint) -> Option<(Resolved<'a>, Readout)> {
    let (read_only, writes): (Vec<Resolved<'a>>, Vec<Resolved<'a>>) = loose_candidates(ld, ep)
        .into_iter()
        .partition(|c| c.protocol.transport != Transport::Output);
    for c in read_only.into_iter().chain(writes) {
        let Ok(dev) = hid::HidDevice::open(ep) else {
            continue;
        };
        if let Ok(out) = run_protocol(c.protocol, &dev, ep) {
            if out.battery.is_some() {
                return Some((c, out));
            }
        }
    }
    None
}

fn resolve<'a>(ld: &'a Loaded, ep: &hid::Endpoint) -> Option<Resolved<'a>> {
    let mut cands: Vec<&model::DeviceEntry> = ld
        .index
        .devices
        .iter()
        .filter(|d| d.accepts(ep.vid, ep.pid))
        .collect();
    if cands.is_empty() {
        // 没登记 → 先看公版协议认不认这个端点（标准 HID 电量）。
        return generic_fallback(ld, ep);
    }
    cands.sort_by_key(|d| d.rank());

    for d in cands {
        let Some(brand_ref) = ld.index.brands.get(&d.brand) else {
            continue;
        };
        let Some(bf) = ld.brands.get(&d.brand) else {
            continue;
        };
        // 候选档位：index 指名 → 品牌 default → 该文件其余档位。
        let mut names: Vec<&str> = Vec::new();
        if let Some(p) = d.protocol.as_deref() {
            names.push(p);
        }
        if let Some(p) = bf.default.as_deref() {
            if !names.contains(&p) {
                names.push(p);
            }
        }
        for k in bf.protocols.keys() {
            if !names.iter().any(|n| *n == k.as_str()) {
                names.push(k.as_str());
            }
        }
        for n in names {
            let Some(pr) = bf.protocols.get_key_value(n) else {
                continue;
            };
            if !match_endpoint(pr.1.match_spec.as_ref(), ep) {
                continue;
            }
            return Some(Resolved {
                brand_key: d.brand.as_str(),
                brand_name: if brand_ref.name.is_empty() {
                    d.brand.as_str()
                } else {
                    brand_ref.name.as_str()
                },
                protocol_name: pr.0.as_str(),
                protocol: pr.1,
                entry: Some(d),
            });
        }
    }
    // 品牌认得、但私有协议全对不上：最后再看公版（比如这只鼠标同时暴露了标准电量集合）。
    generic_fallback(ld, ep)
}

/// 只认品牌、不认协议：`index.toml` 里登记过这个 VID:PID 就把它找出来。
///
/// 用在「品牌认得，但品牌文件里没有档位匹配上它的端点」这种情形——比如本机的
/// 雷柏 24AE:1205。以前这种设备会被 `resolve()` 直接丢掉，整台设备从列表里
/// 消失，用户只看到「什么都没有」，既不知道品牌也不到该改哪个 TOML。现在改成
/// 仍然列出来（品牌 + 型号 + 电量未知 + 一句原因），把问题指回配置文件。
fn entry_only<'a>(
    ld: &'a Loaded,
    vid: u16,
    pid: u16,
) -> Option<(&'a str, &'a str, &'a model::DeviceEntry)> {
    let mut cands: Vec<&model::DeviceEntry> = ld
        .index
        .devices
        .iter()
        .filter(|d| d.accepts(vid, pid))
        .collect();
    if cands.is_empty() {
        return None;
    }
    cands.sort_by_key(|d| d.rank());
    let d = cands[0];
    let brand_name = ld
        .index
        .brands
        .get(&d.brand)
        .map(|b| {
            if b.name.is_empty() {
                d.brand.as_str()
            } else {
                b.name.as_str()
            }
        })
        .unwrap_or(d.brand.as_str());
    Some((d.brand.as_str(), brand_name, d))
}

/// 一个设备暴露的端点摘要，写进「没匹配上」的原因里，方便直接照着补 TOML。
fn endpoint_brief(ep: &hid::Endpoint) -> String {
    let base = format!(
        "UsagePage {:04X}/Usage {:04X}（输入 {} 输出 {} Feature {}）",
        ep.usage_page, ep.usage, ep.input_len, ep.output_len, ep.feature_len
    );
    match &ep.open_error {
        None => base,
        // 端点被别的程序攥着时，就算 match 写对了也读不到 —— 必须写进原因里。
        Some(e) => format!("{base}，且打不开：{e}"),
    }
}

/// 这个端点像不像「外设」（鼠标 / 键盘 / 耳机 / 接收器）。
///
/// 只用来给「未收录设备」提示做过滤：不滤的话，主板灯效、USB 音频、显示器 HID
/// 全都会被当成「未收录的外设」，提示就没意义了。
fn looks_like_peripheral(ep: &hid::Endpoint) -> bool {
    // 标准鼠标 / 键盘集合
    if ep.usage_page == 0x0001 && matches!(ep.usage, 0x02 | 0x06) {
        return true;
    }
    // 厂商自定义页：外设的私有控制接口都在这一段；排掉音频常用的 FFA0 / FFC0
    (0xFF00..=0xFFFE).contains(&ep.usage_page) && !matches!(ep.usage_page, 0xFFA0 | 0xFFC0)
}

/// 本程序自己推屏的目标设备（佳点 V1P / V2，`0x0483:0x66AA` / `0x66AB`）。
///
/// 它们也挂着 HID 集合，但既不是外设，也不该被打开——推帧时正占着它。
/// 以前它们会出现在「未收录的 HID 设备」提示里，用户会以为要给自家屏幕写协议。
fn is_target_screen(vid: u16, pid: u16) -> bool {
    vid == 0x0483 && matches!(pid, 0x66AA | 0x66AB)
}

// ---------------------------------------------------------------- 结果结构

/// 一台识别到的外设。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    /// `"1532"`
    pub vid: String,
    /// `"0555"`
    pub pid: String,
    /// 品牌显示名
    pub brand: String,
    /// 品牌 key（与 index.toml 一致）
    pub brand_key: String,
    /// 型号
    pub model: String,
    /// 品牌 + 型号，方便直接显示
    pub name: String,
    /// 同型号内的实例短指纹（`3f2a`）。同型号出现两只以上时界面靠它区分。
    pub instance: String,
    /// 默认名（品牌+型号）。用户改过名之后，靠它还能看见原来是什么。
    pub default_name: String,
    /// 用户设的名字（`settings.ini`）；`None` = 没改过。
    pub custom_name: Option<String>,
    /// `live` 正常 / `retrying` 失败但还没到休眠阈值 / `sleeping` 判定休眠 /
    /// `unavailable` 从来没读到过 / `unsupported` 认得品牌但没匹配上协议。
    pub state: String,
    /// 最近一次真正读到电量的时刻（毫秒时间戳），`0` = 从未读到。
    pub last_seen_ms: u64,
    /// 判定进入休眠的时刻（毫秒时间戳）；`None` = 没在睡。
    pub asleep_since_ms: Option<u64>,
    /// `Mouse`/`Keyboard`/`Headset`/...
    pub category: String,
    /// 协议档位名
    pub protocol: String,
    /// `feature` | `output` | `input`
    pub transport: String,
    /// 电量百分比，`None` = 未知
    pub battery: Option<u8>,
    /// 是否充电，`None` = 未知（协议读不到就别猜）
    pub charging: Option<bool>,
    /// 这一次是否真读到了
    pub online: bool,
    /// 读数来自退避缓存（设备在睡觉）
    pub stale: bool,
    /// `index.toml` 里登记了这个 VID:PID，但没有任何协议档位匹配上它的端点。
    /// 这种情况下设备仍然出现在列表里（品牌型号照常显示），电量是未知的，
    /// `error` 会写清楚是哪几个端点、该去补哪份 TOML。
    pub supported: bool,
    pub note: Option<String>,
    pub error: Option<String>,
    /// 协议里其它数值字段（millivolts 等）
    pub extras: BTreeMap<String, f64>,
}

impl Reading {
    fn name_of(brand: &str, model: &str) -> String {
        // 列表行下面已经单独显示品牌（`metaText`），名字里再带一遍会变成
        // 「CompX / VGN / ATK VGN 蜻蜓3 MasterGT」这种又长又重复的前缀。
        // 有型号就只显示型号；型号为空时才退回品牌名。
        let model = model.trim();
        if model.is_empty() {
            brand.to_string()
        } else {
            model.to_string()
        }
    }
}

/// 一次轮询的整体快照。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub ok: bool,
    /// 目录的相对标签，形如 `<程序目录>\peripherals`。
    ///
    /// 快照里**不放绝对路径**：它经 HTTP API 与 Tauri 命令原样输出，
    /// 本机盘符与目录会随之进日志、截图和文档。程序内部要用绝对路径时
    /// 另行调用 [`dir()`]。
    pub dir_label: String,
    /// 当前可执行文件名，界面拼示例命令用。
    pub exe_name: String,
    pub poll_ms: u64,
    pub devices: Vec<Reading>,
    /// 已被屏蔽（隐藏）的外设键：`vid:pid`（小写）。界面据此显示/恢复。
    pub blocked: Vec<String>,
    pub errors: Vec<String>,
    pub updated_ms: u64,
}

impl Snapshot {
    const EMPTY: Snapshot = Snapshot {
        ok: false,
        dir_label: String::new(),
        exe_name: String::new(),
        poll_ms: 30_000,
        devices: Vec::new(),
        blocked: Vec::new(),
        errors: Vec::new(),
        updated_ms: 0,
    };
}

static STATE: Mutex<Snapshot> = Mutex::new(Snapshot::EMPTY);

/// 最近一次有人取外设快照的时间（毫秒）。没人看的时候轮询线程降频，
/// 避免每 3 秒去开一次鼠标/键盘，和厂商上位机抢设备。
static LAST_CONSUMER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn touch_consumer() {
    LAST_CONSUMER_MS.store(now_ms(), std::sync::atomic::Ordering::SeqCst);
}

/// `CreateFileW` 的 5/32：设备被别的进程以独占方式打开（厂商上位机、驱动或游戏软件）。
/// 这不是休眠，也不该按“读不到”累计休眠次数。
fn is_occupied(err: &str) -> bool {
    err.contains("被独占") || err.contains("失败：5（") || err.contains("失败：32（")
}

/// 当前快照（不触发读设备）。
pub fn snapshot() -> Snapshot {
    touch_consumer();
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 把一轮结果发布给界面：**在状态锁里用最新名字重算一次**。
///
/// 一轮要枚举 HID、开设备读电量，可能几百毫秒。用户正好在这期间改名时，
/// 本轮开头读到的旧名字如果直接写回，界面上就会看到「刚改好的名字又变回默认」，
/// 要等下一轮才恢复——只在改名后第一次刷新时出现。
fn publish(snap: Snapshot) {
    // 先取设置再加锁：顺序固定为「设置锁 → 状态锁」，和 rename() 一致，避免死锁。
    let names = crate::settings::current().peripheral_names;
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut snap = snap;
    for r in &mut snap.devices {
        apply_names(r, &names);
    }
    *g = snap;
}

/// 快照的 JSON 形式，给 HTTP API 与 Tauri 命令用。
pub fn json() -> serde_json::Value {
    serde_json::to_value(snapshot()).unwrap_or_else(|e| {
        serde_json::json!({ "ok": false, "devices": [], "errors": [format!("序列化失败：{e}")] })
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn hex_prefix(b: &[u8]) -> String {
    b.iter()
        .take(16)
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------- 组帧与求值

fn clamp_byte(v: f64) -> u8 {
    let n = v.round();
    if !n.is_finite() {
        return 0;
    }
    (n as i64 & 0xFF) as u8
}

/// 按协议档位里的一帧描述组出要发出去的字节。
fn build_frame(f: &TxFrame) -> Vec<u8> {
    let len = f.length.max(1);
    let pad = f.pad.map(|b| b.0).unwrap_or(0);
    let mut buf = vec![pad; len];
    buf[0] = f.report_id.map(|b| b.0).unwrap_or(0);
    for (k, v) in &f.bytes {
        if let Ok(off) = k.trim().parse::<usize>() {
            if off < len {
                buf[off] = v.0;
            }
        }
    }
    if let Some(cs) = &f.checksum {
        if let Ok(v) = expr::eval(&buf, &cs.expr) {
            if cs.put < len {
                buf[cs.put] = clamp_byte(v);
            }
        }
    }
    buf
}

/// 一个数值字段的解析：`valid` 条件 → 求值 → 区间判定 → 取整。
fn parse_number(
    buf: &[u8],
    src: &str,
    round: Option<bool>,
    min: Option<f64>,
    max: Option<f64>,
    valid: Option<&str>,
) -> Result<f64, String> {
    if let Some(v) = valid {
        let ok = expr::eval(buf, v).map_err(|e| format!("valid 求值失败：{e}"))?;
        if ok == 0.0 {
            return Err("valid 条件不满足".into());
        }
    }
    let raw = expr::eval(buf, src)?;
    let lo = min.unwrap_or(0.0);
    let hi = max.unwrap_or(100.0);
    if raw < lo || raw > hi {
        return Err(format!("读数 {raw} 不在 [{lo}, {hi}] 内"));
    }
    Ok(if round.unwrap_or(true) {
        raw.round()
    } else {
        raw
    })
}

/// 单次读数集合。
#[derive(Debug, Clone, Default)]
struct Readout {
    battery: Option<u8>,
    charging: Option<bool>,
    model: Option<String>,
    extras: BTreeMap<String, f64>,
    battery_err: Option<String>,
}

fn apply_field(f: &model::FieldSpec, buf: &[u8], out: &mut Readout) {
    if let Some(a) = &f.ascii {
        let end = (a.offset.saturating_add(a.length)).min(buf.len());
        if a.offset < end {
            let s = String::from_utf8_lossy(&buf[a.offset..end])
                .trim_end_matches('\u{0}')
                .trim()
                .to_string();
            if !s.is_empty() && f.name == "model" {
                out.model = Some(s);
            }
        }
        return;
    }
    let Some(src) = f.expr.as_deref() else {
        return;
    };
    if f.name == "charging" {
        if let Ok(v) = expr::eval(buf, src) {
            out.charging = Some(v != 0.0);
        }
        return;
    }
    if let Ok(v) = parse_number(buf, src, f.round, f.min, f.max, f.valid.as_deref()) {
        out.extras.insert(f.name.clone(), v);
    }
}

/// 从一块已经拿到的回包解析电量与「不需要自己发指令」的附加字段。
fn parse_from(proto: &Protocol, buf: &[u8]) -> Readout {
    let mut out = Readout::default();
    match parse_number(
        buf,
        &proto.battery.expr,
        proto.battery.round,
        proto.battery.min,
        proto.battery.max,
        proto.battery.valid.as_deref(),
    ) {
        Ok(v) => out.battery = Some(v.clamp(0.0, 255.0) as u8),
        Err(e) => out.battery_err = Some(e),
    }
    for f in &proto.fields {
        if f.tx.is_none() && f.rx.is_none() {
            apply_field(f, buf, &mut out);
        }
    }
    out
}

// ---------------------------------------------------------------- 逐个设备读写

fn drain_input(dev: &hid::HidDevice) {
    for _ in 0..8 {
        match dev.read_input(2) {
            Ok(Some(_)) => continue,
            _ => break,
        }
    }
}

fn send_frames(
    dev: &hid::HidDevice,
    transport: Transport,
    frames: &[TxFrame],
    ep: &hid::Endpoint,
) -> Result<(), String> {
    if transport == Transport::Input {
        return Err("transport=input 不发送指令".into());
    }
    if transport == Transport::Output {
        drain_input(dev);
    }
    for fr in frames {
        let mut buf = build_frame(fr);
        match transport {
            Transport::Feature => {
                let want = ep.feature_len as usize;
                if want == 0 {
                    return Err("该端点没有 Feature 报告，检查 match.featureLength".into());
                }
                buf.resize(want, 0);
                dev.set_feature(&buf)?;
            }
            Transport::Output => {
                let want = ep.output_len as usize;
                if want == 0 {
                    return Err("该端点没有 Output 报告".into());
                }
                buf.resize(want, 0);
                dev.write_output(&buf)?;
            }
            Transport::Input => {}
        }
        if let Some(d) = fr.delay_ms {
            if d > 0 {
                std::thread::sleep(Duration::from_millis(d.min(2000)));
            }
        }
    }
    Ok(())
}

fn read_reply(
    dev: &hid::HidDevice,
    transport: Transport,
    rx: &RxSpec,
    report_id: u8,
) -> Result<Vec<u8>, String> {
    let attempts = rx.attempts();
    let timeout = rx.timeout();
    let interval = rx.interval();
    let mut last = String::new();

    for i in 0..attempts {
        if transport == Transport::Feature || i > 0 {
            std::thread::sleep(Duration::from_millis(interval.min(2000)));
        }
        let buf = match transport {
            Transport::Feature => {
                let n = rx.length.unwrap_or(dev.feature_len).max(1);
                let mut b = vec![0u8; n];
                b[0] = report_id;
                dev.get_feature(&mut b)?;
                b
            }
            _ => {
                let wait = timeout.min(5000) as u32;
                match dev.read_input(wait) {
                    Ok(Some(v)) => v,
                    Ok(None) => {
                        last = "等待超时".into();
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        if buf.is_empty() {
            last = "空回包".into();
            continue;
        }
        if rx.should_skip(&buf) {
            last = format!("设备忙/等待帧 {}", hex_prefix(&buf));
            continue;
        }
        if rx.accept(&buf) {
            return Ok(buf);
        }
        last = format!("回包不匹配 {}", hex_prefix(&buf));
    }
    Err(format!(
        "{attempts} 次尝试未拿到有效回包（最后一次：{last}）"
    ))
}

fn run_protocol(
    proto: &Protocol,
    dev: &hid::HidDevice,
    ep: &hid::Endpoint,
) -> Result<Readout, String> {
    let mut frames = proto.tx.as_ref().map(|t| t.frames()).unwrap_or_default();
    let report_id = frames
        .last()
        .and_then(|f| f.report_id)
        .map(|b| b.0)
        .unwrap_or(0);

    // ① 前置步骤：查 Feature 索引之类，把回包里的字节填进后面帧。
    for step in &proto.pre {
        if let Some(tx) = &step.tx {
            send_frames(dev, proto.transport, &tx.frames(), ep)?;
        }
        let rx = step.rx.clone().or_else(|| proto.rx.clone());
        let (Some(rx), Some(take)) = (rx, step.take) else {
            continue;
        };
        let buf = read_reply(dev, proto.transport, &rx, report_id)?;
        let v = *buf.get(take.offset).ok_or_else(|| {
            format!(
                "pre 取值偏移 {} 越界（回包 {} 字节）",
                take.offset,
                buf.len()
            )
        })?;
        if let Some(put) = step.put {
            if let Some(fr) = frames.get_mut(put.frame) {
                fr.bytes.insert(put.offset.to_string(), HexByte(v));
            }
        }
    }

    // ② 主指令。
    if !frames.is_empty() {
        send_frames(dev, proto.transport, &frames, ep)?;
    }
    let Some(rx) = proto.rx.clone() else {
        if frames.is_empty() {
            return Err("协议既没有 tx 也没有 rx".into());
        }
        return Err("协议没有 rx，拿不到回包".into());
    };
    let buf = read_reply(dev, proto.transport, &rx, report_id)?;
    let mut out = parse_from(proto, &buf);
    if let Some(e) = out.battery_err.clone() {
        return Err(format!("电量解析失败：{e}"));
    }

    // ③ 需要自己发指令的附加字段（雷蛇查充电就是这样）。
    for f in &proto.fields {
        if f.tx.is_none() && f.rx.is_none() {
            continue;
        }
        let fbuf = (|| -> Result<Vec<u8>, String> {
            if let Some(tx) = &f.tx {
                send_frames(dev, proto.transport, &tx.frames(), ep)?;
            }
            let take_rx = f.rx.clone().or_else(|| proto.rx.clone());
            let Some(frx) = take_rx else {
                return Ok(buf.clone());
            };
            let rid = f
                .tx
                .as_ref()
                .and_then(|t| t.frames().last().and_then(|x| x.report_id))
                .map(|b| b.0)
                .unwrap_or(report_id);
            read_reply(dev, proto.transport, &frx, rid)
        })();
        if let Ok(fbuf) = fbuf {
            apply_field(f, &fbuf, &mut out);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- 一轮轮询

struct DevState {
    streak: u32,
    /// 是否成功读到过电量。**休眠必须先有成功读数**：从来没读到过的设备是
    /// 「不支持/被独占」，不该被当成「睡着了」。
    ever_ok: bool,
    next_due: Instant,
    last: Option<Reading>,
    /// 判定进入休眠的时刻（毫秒时间戳）；`None` = 没在睡。
    asleep_since_ms: Option<u64>,
}

/// 设备身份：`VID:PID` + 同型号内的**实例短指纹**。
///
/// 为什么需要指纹：两只同型号鼠标的 VID:PID 完全一样，只按 VID:PID 聚合会把它们
/// 合并成一条、读数互相覆盖。指纹来自 Windows `ContainerId`（见 `hid.rs`），
/// 同一只鼠标的鼠标/键盘/厂商集合共享它，两只同型号则不同。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DevKey {
    vid: u16,
    pid: u16,
    inst: String,
}

impl DevKey {
    fn model(&self) -> (u16, u16) {
        (self.vid, self.pid)
    }
    /// 给人看的：`1532:0555@3f2a`
    fn label(&self) -> String {
        format!("{:04X}:{:04X}@{}", self.vid, self.pid, self.inst)
    }
    /// 存 `settings.ini` 用的；键一律小写。
    fn settings_key(&self) -> String {
        format!("{:04x}:{:04x}@{}", self.vid, self.pid, self.inst)
    }
}

/// 每台设备的轮询抖动（0–3s）：避免多只设备在同一秒被一起打开。
fn jitter_for(dk: &DevKey) -> Duration {
    let h = (dk.vid as u64) * 131 + (dk.pid as u64) * 31 + (now_ms() / 1000);
    Duration::from_millis(h % 3000)
}

/// 连续失败几次判定为休眠。
const SLEEP_STREAK: u32 = 3;
/// 刚睡着的头一分钟按正常间隔探测：用户随手动一下鼠标就能立刻恢复。
const SLEEP_FAST_MS: u64 = 60_000;
/// 之后放慢到 10 秒一次：既省 CPU，又不会让「醒来」等太久。
const SLEEP_SLOW_MS: u64 = 10_000;

fn fingerprint(seed: &str) -> String {
    // FNV-1a：短、稳定、不用引依赖。指纹只用于区分实例，不做安全用途。
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:04x}", ((h >> 32) as u16) ^ (h as u16))
}

/// 路径里的实例段：`\\?\hid#vid_1532&pid_0555&mi_02&col04#8&2f3a5b6c&0&0003#{guid}`
/// 取第 3 段。仅在没有 ContainerId 时兜底。
fn path_instance(path: &str) -> String {
    path.split('#').nth(2).unwrap_or(path).to_string()
}

/// 一只物理设备的实例短指纹（4 位十六进制）。
fn instance_of(ep: &hid::Endpoint) -> String {
    if !ep.container.is_empty() {
        fingerprint(&format!("c:{}", ep.container))
    } else if !ep.serial.trim().is_empty() {
        fingerprint(&format!("s:{}", ep.serial.trim()))
    } else {
        fingerprint(&format!("p:{}", path_instance(&ep.path)))
    }
}

fn key_of(ep: &hid::Endpoint) -> DevKey {
    DevKey {
        vid: ep.vid,
        pid: ep.pid,
        inst: instance_of(ep),
    }
}

/// 失败后的状态判定：只有**曾经读到过**的设备才谈得上休眠。
fn state_of(ever_ok: bool, streak: u32) -> &'static str {
    if !ever_ok {
        "unavailable"
    } else if streak >= SLEEP_STREAK {
        "sleeping"
    } else {
        "retrying"
    }
}

/// 从设置里取一只设备的生效名：实例名 → 型号名 → 默认名。
///
/// `settings.ini` 里两种键都支持：
/// `1532:0555=鼠标`（同型号共用）、`1532:0555@3f2a=左手机`（只给这一只）。
/// 把最新名字套到一条读数上：轮询缓存里的旧读数（休眠/退避期间复用的那份）也要跟着改名，
/// 否则用户改完名字要等到下一次真正读到才看见。
fn apply_names(r: &mut Reading, names: &std::collections::BTreeMap<String, String>) {
    let (Ok(vid), Ok(pid)) = (
        u16::from_str_radix(&r.vid, 16),
        u16::from_str_radix(&r.pid, 16),
    ) else {
        return;
    };
    let key = DevKey { vid, pid, inst: r.instance.clone() };
    let (name, custom) = effective_name(names, &key, &r.default_name);
    r.name = name;
    r.custom_name = custom;
}

fn effective_name(
    names: &std::collections::BTreeMap<String, String>,
    key: &DevKey,
    default_name: &str,
) -> (String, Option<String>) {
    let exact = names.get(&key.settings_key());
    let model = names.get(&format!("{:04x}:{:04x}", key.vid, key.pid));
    match exact.or(model) {
        Some(n) => (n.clone(), Some(n.clone())),
        None => (default_name.to_string(), None),
    }
}

struct Poller {
    /// 按**物理设备**记状态（VID:PID + 实例指纹），不是按 VID:PID。
    devs: BTreeMap<DevKey, DevState>,
    /// 「PID 命中、VID 没命中」时试出来的结论：`(vid,pid) -> (品牌 key, 档位名)`。
    /// 缓存住就不必每 3 秒重试一遍，设备拔掉后跟着 `devs` 一起清。
    decided: BTreeMap<(u16, u16), (String, String)>,
    /// 上一次「整轮全失败」告警的时间。连续多轮全失败时只按间隔记日志，
    /// 否则设备都睡着的时候每轮都刷一条 WARN，日志会被噪音淹没。
    last_allfail_warn: Option<Instant>,
}

/// 「整轮全失败」告警的最小间隔。
const ALLFAIL_WARN_EVERY: Duration = Duration::from_secs(600);

impl Poller {
    fn new() -> Poller {
        Poller {
            devs: BTreeMap::new(),
            decided: BTreeMap::new(),
            last_allfail_warn: None,
        }
    }

    /// 用户点「刷新」：把所有设备标成立即到期，下一轮真的去读一次。
    fn force_due(&mut self) {
        let now = Instant::now();
        for st in self.devs.values_mut() {
            st.next_due = now;
            st.asleep_since_ms = None;
        }
    }

    fn run_round(&mut self) -> Snapshot {
        let mut snap = Snapshot {
            updated_ms: now_ms(),
            // 屏蔽列表每轮现取：界面手动加/删后，下一次快照就能看到。
            blocked: crate::settings::current().blocked_peripherals,
            ..Snapshot::EMPTY
        };

        let ld = match load_cached() {
            Ok(l) => l,
            Err(e) => {
                // 目录或 index.toml 有问题：清空缓存，界面显示原因
                self.devs.clear();
                snap.ok = false;
                snap.errors.push(e);
                return snap;
            }
        };
        snap.dir_label = dir_label(&ld.dir);
        snap.exe_name = exe_name();
        // 电量变化很慢：默认/最小 30 秒一轮；每轮打开设备读一次就关闭（Drop），
        // 不在两次轮询之间持有 HID 句柄，避免和官方上位机长期抢设备。
        snap.poll_ms = ld.index.poll.interval_ms.max(30_000);
        snap.ok = true;
        snap.errors = ld.errors.clone();

        let endpoints = match hid::list_endpoints() {
            Ok(v) => v,
            Err(e) => {
                snap.ok = false;
                snap.errors.push(format!("枚举 HID 失败：{e}"));
                // 枚举是**系统级**查询：失败通常是一次瞬断（USB 选择性挂起、切换桌面/锁屏、
                // 驱动正好在忙），不代表每台设备都被拔了。这里沿用上一轮读数、只标 stale，
                // 不能让整页设备在同一秒全部消失 / 变成“已断开”。
                snap.devices = self
                    .devs
                    .values()
                    .filter_map(|st| st.last.clone())
                    .map(|mut r| {
                        r.stale = true;
                        r.online = false;
                        if r.state == "live" {
                            r.state = "retrying".into();
                        }
                        r
                    })
                    .collect();
                crate::logging::warn(&format!(
                    "[peripherals] 枚举 HID 失败，沿用上一轮读数（{} 台）：{e}",
                    snap.devices.len()
                ));
                return snap;
            }
        };

        // 用户改过的外设名（`settings.ini` 的 [peripherals.names]）。每轮现取，
        // 这样界面上改完、甚至手改 ini 存盘后，下一轮就生效。
        let names = crate::settings::current().peripheral_names;
        // 同一只**物理设备**只保留一个方案，品牌专用优先于通用兜底。
        let mut chosen: BTreeMap<DevKey, Resolved<'_>> = BTreeMap::new();
        // 品牌认得、但没有档位匹配上端点的设备：照常列出来，只是读数未知。
        let mut unmatched: BTreeMap<DevKey, Vec<&hid::Endpoint>> = BTreeMap::new();
        for ep in &endpoints {
            if ep.input_len == 0 && ep.output_len == 0 && ep.feature_len == 0 {
                continue;
            }
            // 自家屏幕设备：别当外设、别开会它（推帧正占着）。
            if is_target_screen(ep.vid, ep.pid) {
                continue;
            }
            let r = match resolve(&ld, ep) {
                Some(r) => Some(r),
                None => {
                    // 精确匹配失败：如果「PID 命中、VID 没命中」，就真机试一遍候选档位，
                    // 试出来的结论按 (VID,PID) 缓存，后面几轮直接复用，不反复开设备。
                    let key = (ep.vid, ep.pid);
                    let cached = self.decided.get(&key).cloned();
                    let hit = cached.and_then(|(bk, pn)| {
                        loose_candidates(&ld, ep)
                            .into_iter()
                            .find(|c| c.brand_key == bk && c.protocol_name == pn)
                    });
                    match hit {
                        Some(r) => Some(r),
                        None => match probe_once(&ld, ep) {
                            Some((r, _out)) => {
                                self.decided
                                    .insert(key, (r.brand_key.to_string(), r.protocol_name.to_string()));
                                Some(r)
                            }
                            None => None,
                        },
                    }
                }
            };
            let Some(r) = r else {
                if entry_only(&ld, ep.vid, ep.pid).is_some() {
                    unmatched.entry(key_of(ep)).or_default().push(ep);
                }
                continue;
            };
            let dk = key_of(ep);
            match chosen.get_mut(&dk) {
                Some(cur) => {
                    if cur.brand_key == "generic" && r.brand_key != "generic" {
                        *cur = r;
                    }
                }
                None => {
                    chosen.insert(dk, r);
                }
            }
        }
        // 已经能读的设备不该再出现在「没匹配上」里。
        for k in chosen.keys() {
            unmatched.remove(k);
        }
        // 试出来的结论只对当前还在的设备有效；按型号判断，同型号多只共用一次探测结果。
        self.decided.retain(|k, _| {
            chosen.keys().any(|d| d.model() == *k) || unmatched.keys().any(|d| d.model() == *k)
        });

        // 本轮没出现的设备直接忘掉：拔掉、接收器断开、蓝牙断连都算消失，
        // 列表里就该立刻没有——名字留在 settings.ini 里，插回来还在。
        let seen: Vec<DevKey> = chosen.keys().chain(unmatched.keys()).cloned().collect();
        self.devs.retain(|k, _| seen.contains(k));

        let base = Duration::from_millis(snap.poll_ms);
        // 整轮结果计数 + 失败前的休眠快照：全失败时用来回滚“每台都睡着”的误判。
        let mut attempted = 0u32;
        let mut failed = 0u32;
        let pre_sleep: BTreeMap<DevKey, (u32, Option<u64>)> = self
            .devs
            .iter()
            .map(|(k, st)| (k.clone(), (st.streak, st.asleep_since_ms)))
            .collect();
        for (dk, res) in &chosen {
            let (vid, pid) = dk.model();
            let ep = match endpoints.iter().find(|e| {
                e.vid == vid
                    && e.pid == pid
                    && instance_of(e) == dk.inst
                    && match_endpoint(res.protocol.match_spec.as_ref(), e)
            }) {
                Some(e) => e,
                None => continue,
            };

            let now = Instant::now();
            let st = self.devs.entry(dk.clone()).or_insert(DevState {
                streak: 0,
                ever_ok: false,
                next_due: now,
                last: None,
                asleep_since_ms: None,
            });

            if now < st.next_due {
                if let Some(mut r) = st.last.clone() {
                    // 只是「还没到下一次轮询时间」，不是读取失败：
                    // 保留上一次真实状态（live/sleeping/busy/unavailable），只把读数标成缓存。
                    // 以前这里会强制改成 retrying，轮询间隔一拉长，所有正常设备都会显示
                    // “可能休眠·重试中”，容易被当成设备坏了。
                    r.stale = r.state == "live";
                    r.asleep_since_ms = st.asleep_since_ms;
                    apply_names(&mut r, &names);
                    snap.devices.push(r);
                }
                continue;
            }

            let model = res
                .entry
                .and_then(|e| e.model.clone())
                .unwrap_or_else(|| ep.product.clone());
            let default_name = Reading::name_of(res.brand_name, &model);
            let (name, custom) = effective_name(&names, dk, &default_name);
            let mut reading = Reading {
                vid: format!("{vid:04X}"),
                pid: format!("{pid:04X}"),
                brand: res.brand_name.to_string(),
                brand_key: res.brand_key.to_string(),
                model: model.clone(),
                name,
                instance: dk.inst.clone(),
                default_name,
                custom_name: custom,
                state: "retrying".into(),
                last_seen_ms: st
                    .last
                    .as_ref()
                    .map(|r| r.last_seen_ms)
                    .unwrap_or(0),
                asleep_since_ms: st.asleep_since_ms,
                category: res
                    .entry
                    .and_then(|e| e.category.clone())
                    .unwrap_or_else(|| "Other".into()),
                protocol: res.protocol_name.to_string(),
                transport: res.protocol.transport.label().to_string(),
                note: {
                    // 条目认得 PID、但不认得这个 VID：说明档位是「试」出来的，得写在界面上，
                    // 不然用户以为这个 VID 已经被正式收录了。
                    let loose = res
                        .entry
                        .map(|e| !e.accepts(ep.vid, ep.pid))
                        .unwrap_or(false);
                    let base = res
                        .entry
                        .and_then(|e| e.note.clone())
                        .or_else(|| res.protocol.note.clone());
                    if loose {
                        Some(match base {
                            Some(t) => format!("PID 命中、VID 未收录，档位是自动试出来的；{t}"),
                            None => "PID 命中、VID 未收录，档位是自动试出来的".to_string(),
                        })
                    } else {
                        base
                    }
                },
                supported: true,
                ..Reading::default()
            };

            attempted += 1;
            let result = hid::HidDevice::open(ep).and_then(|dev| run_protocol(res.protocol, &dev, ep));
            match result {
                Ok(out) => {
                    if let Some(since) = st.asleep_since_ms.take() {
                        crate::logging::info(&format!(
                            "[peripherals] {} 已恢复（休眠 {} 秒）",
                            dk.label(),
                            now_ms().saturating_sub(since) / 1000
                        ));
                    }
                    reading.online = true;
                    reading.state = "live".into();
                    reading.battery = out.battery;
                    reading.charging = out.charging;
                    reading.extras = out.extras;
                    if let Some(m) = out.model {
                        reading.model = m.clone();
                        reading.default_name = Reading::name_of(res.brand_name, &m);
                        let (name, custom) = effective_name(&names, dk, &reading.default_name);
                        reading.name = name;
                        reading.custom_name = custom;
                    }
                    reading.last_seen_ms = now_ms();
                    reading.asleep_since_ms = None;
                    st.streak = 0;
                    st.ever_ok = true;
                    // 每台设备错开 0–3s，避免同一秒集中打开多只设备、和官方上位机撞车。
                    st.next_due = now + base + jitter_for(dk);
                }
                Err(e) => {
                    // 被厂商上位机/驱动独占：既不是休眠也不是断开，单独标记并放慢探测，
                    // 避免我们每 3 秒抢一次、把官方软件挤掉。
                    if is_occupied(&e) {
                        reading.online = false;
                        reading.charging = None;
                        if let Some(prev) = &st.last {
                            reading.battery = prev.battery;
                            reading.last_seen_ms = prev.last_seen_ms;
                        }
                        reading.stale = reading.battery.is_some();
                        reading.state = "busy".into();
                        reading.error = Some(e);
                        st.next_due = now + base.max(Duration::from_millis(60_000));
                        st.last = Some(reading.clone());
                        snap.devices.push(reading);
                        continue;
                    }
                    st.streak = st.streak.saturating_add(1);
                    failed += 1;
                    // 只有「曾经读到过」的设备才谈得上休眠；从没读到过是「读不到」。
                    let state = state_of(st.ever_ok, st.streak);
                    let sleeping = state == "sleeping";
                    if sleeping && st.asleep_since_ms.is_none() {
                        st.asleep_since_ms = Some(now_ms());
                        crate::logging::info(&format!(
                            "[peripherals] {} 进入休眠（连续 {SLEEP_STREAK} 次读不到：{e}）",
                            dk.label()
                        ));
                    }
                    reading.online = false;
                    reading.charging = None;
                    reading.error = Some(e);
                    // 休眠时保留上一次电量：用户要看到「睡着前是多少」，而不是一个破折号。
                    if let Some(prev) = &st.last {
                        reading.battery = prev.battery;
                        reading.last_seen_ms = prev.last_seen_ms;
                    }
                    reading.stale = reading.battery.is_some();
                    reading.asleep_since_ms = st.asleep_since_ms;
                    reading.state = state.to_string();
                    // 刚睡着的头一分钟按正常间隔探测（随手动一下鼠标就能恢复），
                    // 之后放慢到 10 秒，避免整轮都在开设备。
                    let slept_for = st
                        .asleep_since_ms
                        .map(|t| now_ms().saturating_sub(t))
                        .unwrap_or(0);
                    let slow = slept_for >= SLEEP_FAST_MS;
                    st.next_due = now
                        + if slow {
                            base.max(Duration::from_millis(SLEEP_SLOW_MS))
                        } else {
                            base
                        };
                }
            }
            st.last = Some(reading.clone());
            snap.devices.push(reading);
        }

        // 整轮**全部**读取失败：更像系统级瞬断（USB 挂起 / 切换桌面 / 被别的程序统占），
        // 不是每台设备各自进入休眠。回滚本轮的休眠累计，只保留“重试中”，
        // 避免界面上一秒之内所有设备一起变成“已断开 / 休眠”。
        if attempted >= 2 && failed == attempted {
            for (k, (streak, since)) in &pre_sleep {
                if let Some(st) = self.devs.get_mut(k) {
                    st.streak = *streak;
                    st.asleep_since_ms = *since;
                }
            }
            for r in snap.devices.iter_mut() {
                if r.state == "sleeping" || r.state == "retrying" {
                    // 系统级瞬断不是设备问题：有缓存读数的仍按“已读取”展示，
                    // 只在没有历史值时保留“重试中”，避免整页一起变黄。
                    r.state = if r.battery.is_some() {
                        "live".into()
                    } else {
                        "retrying".into()
                    };
                    r.asleep_since_ms = None;
                }
            }
            // 设备都睡着的时候每轮都会走到这里：只按间隔记 WARN，避免刷屏。
            let due = self
                .last_allfail_warn
                .map(|t| t.elapsed() >= ALLFAIL_WARN_EVERY)
                .unwrap_or(true);
            if due {
                self.last_allfail_warn = Some(Instant::now());
                crate::logging::warn(&format!(
                    "[peripherals] 本轮 {attempted} 台设备全部读取失败，按系统级瞬断处理（不累计休眠、不标断开；同类提示 10 分钟内不再重复）"
                ));
            }
        } else {
            // 有一台读成功就重置，下一次真的全失败时立刻能看见告警。
            self.last_allfail_warn = None;
        }

        // 品牌认得但协议不匹配的设备：照样列出来，电量留空、原因写清楚。
        for (dk, eps) in &unmatched {
            let (vid, pid) = dk.model();
            let Some((brand_key, brand_name, entry)) = entry_only(&ld, vid, pid) else {
                continue;
            };
            // 型号优先用 index 里登记的；没登记就退回端点自报的产品名。
            let model = entry
                .model
                .clone()
                .or_else(|| {
                    eps.iter()
                        .map(|e| e.product.trim().to_string())
                        .find(|s| !s.is_empty())
                })
                .unwrap_or_else(|| "未知型号".to_string());
            let briefs: Vec<String> = eps.iter().map(|e| endpoint_brief(e)).collect();
            let proto_hint = entry.protocol.as_deref().unwrap_or("default");
            let default_name = Reading::name_of(brand_name, &model);
            let (name, custom) = effective_name(&names, dk, &default_name);
            snap.devices.push(Reading {
                vid: format!("{vid:04X}"),
                pid: format!("{pid:04X}"),
                brand: brand_name.to_string(),
                brand_key: brand_key.to_string(),
                model: model.clone(),
                name,
                instance: dk.inst.clone(),
                default_name,
                custom_name: custom,
                state: "unsupported".into(),
                last_seen_ms: 0,
                asleep_since_ms: None,
                category: entry.category.clone().unwrap_or_else(|| "Other".into()),
                protocol: String::new(),
                transport: String::new(),
                battery: None,
                charging: None,
                online: false,
                stale: false,
                supported: false,
                note: entry.note.clone(),
                error: Some(format!(
                    "认得品牌，但 brands/{brand_key}.toml 里没有匹配这些端点的协议档位，电量未知；\
                     已知端点：{}。要支持它就照 README.md 加一个 match 对得上的档位（当前 index 指向 {proto_hint}）",
                    briefs.join("；")
                )),
                extras: BTreeMap::new(),
            });
        }

        // `index.toml` 里查不到 VID:PID 的设备：以前直接静默丢弃，界面只剩一句「没有识别到已收录的外设」，
        // 用户根本分不清「没插上 / 没收录 / 被厂商软件占着」。这里汇总成一行提示，只做展示，不参与读数。
        let mut unknown: BTreeMap<(u16, u16), String> = BTreeMap::new();
        for ep in &endpoints {
            // 自家屏幕同样不算「未收录的外设」，别让它出现在提示里。
            if is_target_screen(ep.vid, ep.pid) {
                continue;
            }
            let dk = key_of(ep);
            if chosen.contains_key(&dk) || unmatched.contains_key(&dk) {
                continue;
            }
            if !looks_like_peripheral(ep) {
                continue;
            }
            unknown
                .entry((ep.vid, ep.pid))
                .or_insert_with(|| ep.product.trim().to_string());
        }
        if !unknown.is_empty() {
            let mut items: Vec<String> = unknown
                .iter()
                .map(|((v, p), name)| {
                    if name.is_empty() {
                        format!("{v:04X}:{p:04X}")
                    } else {
                        format!("{v:04X}:{p:04X}（{name}）")
                    }
                })
                .collect();
            let extra = items.len().saturating_sub(6);
            items.truncate(6);
            snap.errors.push(format!(
                "未收录的 HID 设备：{}{}。在 peripherals/index.toml 的 devices 里补一条 vid/pid 就能开始识别",
                items.join("、"),
                if extra > 0 {
                    format!(" 等 {} 个", items.len() + extra)
                } else {
                    String::new()
                }
            ));
        }

        // 屏蔽（隐藏）的外设：支持两种粒度——
        //   `设备名`           同型号全部隐藏（只看 Windows/协议库读到的名字）
        //   `设备名@短指纹`     只隐藏这一只（同型号多台时用）
        // 读数照旧在后台轮询，取消屏蔽后马上就有数据，不用等下一次成功读取。
        let blocked = snap.blocked.clone();
        if !blocked.is_empty() {
            snap.devices.retain(|r| {
                let name = r.default_name.trim();
                let inst = if r.instance.is_empty() {
                    None
                } else {
                    Some(format!("{name}@{}", r.instance.to_ascii_lowercase()))
                };
                !blocked.iter().any(|b| {
                    b.as_str() == name || inst.as_deref() == Some(b.as_str())
                })
            });
        }

        // 列表顺序：键盘 → 鼠标 → 耳机 → 其他，同类别按显示名；同型号多只再按指纹，
        // 保证每次刷新顺序稳定，不会因为 HashMap 顺序乱跳。
        fn rank(c: &str) -> u8 {
            match c {
                "Keyboard" => 0,
                "Mouse" => 1,
                "Headset" => 2,
                _ => 3,
            }
        }
        snap.devices.sort_by(|a, b| {
            rank(&a.category)
                .cmp(&rank(&b.category))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.instance.cmp(&b.instance))
        });
        snap
    }
}

/// 立刻重读协议库并重新轮询（界面点「刷新」用）。
static FORCE: AtomicBool = AtomicBool::new(false);

pub fn refresh() {
    touch_consumer();
    FORCE.store(true, Ordering::SeqCst);
}

/// 后台轮询线程。进程内只该调用一次。
pub fn spawn() {
    let _ = std::thread::Builder::new()
        .name("peripherals".into())
        .spawn(move || {
            let mut poller = Poller::new();
            loop {
                let forced = FORCE.swap(false, Ordering::SeqCst);
                // 15s 内没人取过快照（界面没开外设页、面板也没请求）→ 不读设备，
                // 只低频检查；有人打开后 500ms 内恢复（用户点刷新则立刻穿透）。
                let idle_ms = now_ms().saturating_sub(
                    LAST_CONSUMER_MS.load(std::sync::atomic::Ordering::SeqCst),
                );
                if !forced && idle_ms > 15_000 {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
                if forced {
                    // 强制重读盘：清掉缓存戳，并让所有设备立刻到期
                    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    c.stamp.clear();
                    c.loaded = None;
                    poller.force_due();
                }
                let started = Instant::now();
                let snap = poller.run_round();
                let interval = Duration::from_millis(snap.poll_ms.max(500));
                publish(snap);
                // 分小段睡，这样外部点刷新能在 200ms 内生效。
                while started.elapsed() < interval {
                    if FORCE.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        });
}

// ---------------------------------------------------------------- 诊断入口

/// `--peripherals-hid`：列出本机所有 HID 端点。
/// 改一只外设的显示名。`instance` 为空 = 同型号共用；`name` 为空 = 恢复默认名。
///
/// 名字写进 `settings.ini` 的 `[peripherals.names]`，并**立刻**套到当前快照上：
/// 界面和 `/peripherals` 都不用等下一轮轮询。
pub fn rename(vid: u16, pid: u16, instance: Option<&str>, name: Option<&str>) -> Result<(), String> {
    let inst = instance.map(str::trim).filter(|s| !s.is_empty());
    let key = match inst {
        Some(i) => format!("{vid:04x}:{pid:04x}@{i}"),
        None => format!("{vid:04x}:{pid:04x}"),
    };
    crate::settings::set_peripheral_name(&key, name)?;
    let names = crate::settings::current().peripheral_names;
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    for r in &mut g.devices {
        apply_names(r, &names);
    }
    Ok(())
}

/// `--peripherals-hid`：按**物理设备**聚合，一行一台（默认）。
pub fn hid_dump() -> String {
    hid_dump_impl(false)
}

/// `--peripherals-hid-all`：逐 HID 集合展开，排查协议时才用。
pub fn hid_dump_all() -> String {
    hid_dump_impl(true)
}

fn hid_dump_impl(per_endpoint: bool) -> String {
    let eps = match hid::list_endpoints() {
        Ok(v) => v,
        Err(e) => return format!("枚举 HID 失败：{e}"),
    };
    let total = eps.len();
    // 过滤：三个报告长度全是 0 的集合既不能读也不能写，列出来只会淹没真正有用的行。
    let eps: Vec<&hid::Endpoint> = eps
        .iter()
        .filter(|e| e.input_len > 0 || e.output_len > 0 || e.feature_len > 0)
        .collect();
    if eps.is_empty() {
        return format!(
            "HID 端点数：{total}，过滤掉 {total} 个「无任何报告」的集合后可用的为 0 个。\n\
             如果确实插了鼠标/键盘却看不到，先确认它是否只走了蓝牙 LE（未连接时不会枚举）。\n"
        );
    }

    // 按物理设备分组：VID:PID + 实例指纹（ContainerId）。同一只鼠标的鼠标/键盘/厂商集合会合成一行。
    let mut groups: BTreeMap<DevKey, Vec<&hid::Endpoint>> = BTreeMap::new();
    for e in &eps {
        groups.entry(key_of(e)).or_default().push(e);
    }

    let mut s = String::new();
    if per_endpoint {
        s.push_str(&format!(
            "HID 集合：{} 个（原始 {total} 个，已过滤 {} 个无报告集合）\n",
            eps.len(),
            total - eps.len()
        ));
        s.push_str(&format!(
            "{:<9} {:<5} {:<6} {:<6} {:>4} {:>4} {:>4} {:<24} {:<16} {}\n",
            "VID:PID", "指纹", "UsageP", "Usage", "In", "Out", "Feat", "产品名", "厂商", "状态"
        ));
        for (dk, list) in &groups {
            for e in list {
                s.push_str(&format!(
                    "{:04X}:{:04X} {:<5} {:04X}   {:04X}   {:>4} {:>4} {:>4} {:<24} {:<16} {}\n",
                    dk.vid,
                    dk.pid,
                    dk.inst,
                    e.usage_page,
                    e.usage,
                    e.input_len,
                    e.output_len,
                    e.feature_len,
                    if e.product.is_empty() { "-" } else { &e.product },
                    if e.manufacturer.is_empty() { "-" } else { &e.manufacturer },
                    match &e.open_error {
                        None => "可读写".to_string(),
                        Some(err) => format!("只读查询（{err}）"),
                    }
                ));
            }
        }
    } else {
        s.push_str(&format!(
            "HID 物理设备：{} 台（原始集合 {total} 个，已过滤 {} 个无报告集合；按 VID:PID + 指纹去重）\n",
            groups.len(),
            total - eps.len()
        ));
        s.push_str(&format!(
            "{:<9} {:<5} {:>4} {:>7} {:<28} {:<24} {:<14} {}\n",
            "VID:PID", "指纹", "端点", "In/Out/Feat", "Usage 集合", "产品名", "厂商", "状态"
        ));
        for (dk, list) in &groups {
            let product = list
                .iter()
                .map(|e| e.product.trim())
                .find(|s| !s.is_empty())
                .unwrap_or("-");
            let maker = list
                .iter()
                .map(|e| e.manufacturer.trim())
                .find(|s| !s.is_empty())
                .unwrap_or("-");
            let max = |f: fn(&hid::Endpoint) -> u16| list.iter().map(|e| f(*e)).max().unwrap_or(0);
            let mut usages: Vec<String> = list
                .iter()
                .map(|e| format!("{:02X}:{:02X}", e.usage_page, e.usage))
                .collect();
            usages.sort();
            usages.dedup();
            let rw = list.iter().filter(|e| e.open_error.is_none()).count();
            let ro = list.len() - rw;
            let status = match (rw, ro) {
                (_, 0) => format!("可读写 {rw}"),
                (0, _) => format!("只读查询 {ro}"),
                _ => format!("可读写 {rw} / 只读 {ro}"),
            };
            s.push_str(&format!(
                "{:04X}:{:04X} {:<5} {:>4} {:>3}/{:<3}/{:<3} {:<28} {:<24} {:<14} {}\n",
                dk.vid,
                dk.pid,
                dk.inst,
                list.len(),
                max(|e| e.input_len),
                max(|e| e.output_len),
                max(|e| e.feature_len),
                usages.join(" "),
                product,
                maker,
                status
            ));
        }
    }

    s.push_str(
        "\n同一台设备的多个集合已合并；要逐集合排查协议，用 --peripherals-hid-all。\n\
         只读查询的端点发不了 Feature/Output 报告，电量读不到；系统独占的鼠标/键盘集合属于这一类。\n",
    );
    s
}

/// `--peripherals-probe`：把所有「精确匹配不上、但 PID 有登记」的设备真机试一遍，
/// 逐个候选档位打印结果。
///
/// 用来解决「知道 PID 但不知道是哪家（VID 没收录）」的情况：跑完就知道哪个档位能读回电量，
/// 照着把 VID 补进 `index.toml` 即可（补完就不用再试了）。
pub fn probe_dump() -> String {
    let ld = match load_cached() {
        Ok(l) => l,
        Err(e) => return format!("协议库读取失败：{e}"),
    };
    let eps = match hid::list_endpoints() {
        Ok(v) => v,
        Err(e) => return format!("枚举 HID 失败：{e}"),
    };
    // 先按物理设备分组（VID:PID + 指纹），再在同一条设备里对「档位」去重：
    // 一只鼠标常有 2–4 个集合，同一个品牌档位不该被反复试 3 遍。
    let mut groups: BTreeMap<DevKey, Vec<&hid::Endpoint>> = BTreeMap::new();
    for ep in &eps {
        if ep.input_len == 0 && ep.output_len == 0 && ep.feature_len == 0 {
            continue;
        }
        groups.entry(key_of(ep)).or_default().push(ep);
    }

    let mut s = String::new();
    for (dk, list) in &groups {
        let (vid, pid) = dk.model();
        // 已经能精确匹配的设备跳过：它们不需要试。
        if list.iter().any(|e| resolve(&ld, e).is_some()) {
            continue;
        }
        let name = list
            .iter()
            .map(|e| e.product.trim())
            .find(|n| !n.is_empty())
            .unwrap_or("-");
        s.push_str(&format!(
            "\n{vid:04X}:{pid:04X}@{}  {name}（{} 个端点）\n",
            dk.inst,
            list.len()
        ));
        let mut tried = false;
        let mut seen_protocol: std::collections::BTreeSet<(String, String)> =
            std::collections::BTreeSet::new();
        for ep in list {
            let cands: Vec<_> = loose_candidates(&ld, ep)
                .into_iter()
                .filter(|c| {
                    seen_protocol.insert((c.brand_key.to_string(), c.protocol_name.to_string()))
                })
                .collect();
            if cands.is_empty() {
                continue;
            }
            tried = true;
            s.push_str(&format!("  端点 {}\n", endpoint_brief(ep)));
            for c in cands {
                let r = hid::HidDevice::open(ep).and_then(|dev| run_protocol(c.protocol, &dev, ep));
                match r {
                    Ok(o) => s.push_str(&format!(
                        "    {}/{} → 电量 {:?}，充电 {:?}{}\n",
                        c.brand_key,
                        c.protocol_name,
                        o.battery,
                        o.charging,
                        if o.battery.is_some() { "  ← 可用" } else { "" }
                    )),
                    Err(e) => s.push_str(&format!(
                        "    {}/{} → 失败：{e}\n",
                        c.brand_key, c.protocol_name
                    )),
                }
            }
        }
        if !tried {
            s.push_str("  没有 PID 命中的候选档位：index.toml 里没有这个 PID，需要新写一条\n");
        }
    }
    if s.is_empty() {
        s.push_str("没有需要试的设备：所有端点都已精确命中，或协议库里没有任何同 PID 的候选。\n");
    }
    s
}

/// `--peripherals-dump`：跑一轮然后打印结果 JSON。
pub fn dump_text() -> String {
    let mut poller = Poller::new();
    publish(poller.run_round());
    serde_json::to_string_pretty(&snapshot()).unwrap_or_else(|e| format!("序列化失败：{e}"))
}

/// `--peripherals-selftest`：用每份协议自带的 `sample` 回放，返回 (检查数, 失败明细)。
pub fn selftest() -> (usize, Vec<String>) {
    let ld = match load_cached() {
        Ok(l) => l,
        Err(e) => return (0, vec![e]),
    };
    selftest_loaded(&ld)
}

/// 对一份已加载的协议库回放全部 `sample`。与目录怎么找到无关，单元测试直接传数据目录。
fn selftest_loaded(ld: &Loaded) -> (usize, Vec<String>) {
    let mut checked = 0usize;
    let mut fails: Vec<String> = Vec::new();
    for r in ld.errors.clone() {
        fails.push(r);
    }
    for (key, bf) in &ld.brands {
        for (pname, proto) in &bf.protocols {
            // 组帧能跑通（不 panic、checksum 能求值）
            if let Some(tx) = &proto.tx {
                for fr in tx.frames() {
                    let buf = build_frame(&fr);
                    if buf.len() != fr.length.max(1) {
                        fails.push(format!("{key}/{pname}：组帧长度不符"));
                    }
                }
            }
            let Some(sample) = &proto.sample else {
                continue;
            };
            checked += 1;
            let buf = match model::parse_hex_bytes(&sample.rx) {
                Ok(b) => b,
                Err(e) => {
                    fails.push(format!("{key}/{pname}：sample.rx 无法解析（{e}）"));
                    continue;
                }
            };
            let out = parse_from(proto, &buf);
            if let Some(e) = &out.battery_err {
                fails.push(format!("{key}/{pname}：电量解析失败（{e}）"));
            }
            if let Some(exp) = sample.expect.battery {
                match out.battery {
                    Some(v) if (v as f64 - exp).abs() < 0.01 => {}
                    other => fails.push(format!(
                        "{key}/{pname}：电量期望 {exp}，实际 {:?}",
                        other
                    )),
                }
            }
            if let Some(exp) = sample.expect.charging {
                if out.charging != Some(exp) {
                    fails.push(format!(
                        "{key}/{pname}：充电期望 {exp}，实际 {:?}",
                        out.charging
                    ));
                }
            }
            if let Some(exp) = &sample.expect.model {
                if out.model.as_deref() != Some(exp.as_str()) {
                    fails.push(format!(
                        "{key}/{pname}：型号期望 {exp:?}，实际 {:?}",
                        out.model
                    ));
                }
            }
        }
    }
    (checked, fails)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_protocol_library_loads() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("peripherals");
        let ld = load_dir(&dir).expect("TOML 协议库应能加载");
        assert!(ld.index.devices.len() >= 100, "devices 数量异常");
        assert!(ld.brands.len() >= 17, "品牌文件数量异常");
        assert!(ld.errors.is_empty(), "协议库有错误：{:?}", ld.errors);
    }

    #[test]
    fn occupied_error_is_not_treated_as_sleep() {
        // CreateFileW 的 5/32：被厂商上位机或驱动独占，不是休眠。
        assert!(is_occupied("打开 HID 设备失败：5（5 = 被独占，例如厂商驱动或游戏软件占着）"));
        assert!(is_occupied("打开 HID 设备失败：32（共享冲突）"));
        assert!(!is_occupied("ReadFile(HID) 完成失败：31"));
        assert!(!is_occupied("等待超时"));
    }

    #[test]
    fn frames_build() {
        let fr: TxFrame =
            serde_json::from_str(r#"{"length":8,"reportId":"00","bytes":{"2":"1f"},"checksum":{"put":7,"expr":"sum(0, 6) & 0xff"}}"#)
                .unwrap();
        let b = build_frame(&fr);
        assert_eq!(b.len(), 8);
        assert_eq!(b[0], 0x00);
        assert_eq!(b[2], 0x1F);
        assert_eq!(b[7], 0x1F);
    }

    #[test]
    fn all_samples_pass() {
        // 不走 dir()：release 构建里它不含源码目录这一候选，会找不到协议库。
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("peripherals");
        let ld = load_dir(&dir).expect("TOML 协议库应能加载");
        let (checked, fails) = selftest_loaded(&ld);
        assert!(checked >= 30, "回放条数异常：{checked}");
        assert!(fails.is_empty(), "回放失败：{fails:#?}");
    }

    fn ep(container: &str, serial: &str, path: &str) -> hid::Endpoint {
        hid::Endpoint {
            path: path.to_string(),
            vid: 0x1532,
            pid: 0x0555,
            version: 0x0100,
            usage_page: 0xFF00,
            usage: 0x0001,
            input_len: 64,
            output_len: 0,
            feature_len: 64,
            product: "Test Mouse".into(),
            manufacturer: "Test".into(),
            serial: serial.into(),
            container: container.into(),
            open_error: None,
        }
    }

    #[test]
    fn instance_prefers_container_then_serial_then_path() {
        // 容器 ID 相同 = 同一只物理设备（换 USB 口也不变）
        let a = instance_of(&ep("c-1", "", r"\\?\hid#a#portA#{}"));
        let b = instance_of(&ep("c-1", "", r"\\?\hid#a#portB#{}"));
        assert_eq!(a, b);
        // 容器 ID 不同 = 同型号两只，必须区分
        let c = instance_of(&ep("c-2", "", r"\\?\hid#a#portA#{}"));
        assert_ne!(a, c);
        // 没有容器 ID 时按序列号
        assert_eq!(instance_of(&ep("", "SN123", "")), instance_of(&ep("", "SN123", "")));
        // 都没用时按路径实例段兜底
        assert_ne!(
            instance_of(&ep("", "", r"\\?\hid#a#P1#{}")),
            instance_of(&ep("", "", r"\\?\hid#a#P2#{}"))
        );
        assert_eq!(a.len(), 4, "短指纹固定 4 位");
    }

    #[test]
    fn name_resolution_prefers_instance_then_model() {
        let key = DevKey { vid: 0x1532, pid: 0x0555, inst: "3f2a".into() };
        let mut names = BTreeMap::new();
        assert_eq!(effective_name(&names, &key, "Razer X"), ("Razer X".to_string(), None));
        names.insert("1532:0555".into(), "鼠标".into());
        assert_eq!(
            effective_name(&names, &key, "Razer X"),
            ("鼠标".to_string(), Some("鼠标".to_string()))
        );
        names.insert("1532:0555@3f2a".into(), "左手机".into());
        assert_eq!(effective_name(&names, &key, "Razer X").0, "左手机");
        // 另一只同型号没单独改名，继续用型号名
        let other = DevKey { vid: 0x1532, pid: 0x0555, inst: "aaaa".into() };
        assert_eq!(effective_name(&names, &other, "Razer X").0, "鼠标");
        assert_eq!(key.label(), "1532:0555@3f2a");
        assert_eq!(key.settings_key(), "1532:0555@3f2a");
    }

    #[test]
    fn sleep_state_needs_a_previous_reading() {
        // 从没读到过：是「不可用」，不是「睡着了」
        assert_eq!(state_of(false, 9), "unavailable");
        assert_eq!(state_of(true, 1), "retrying");
        assert_eq!(state_of(true, SLEEP_STREAK), "sleeping");
    }
}
