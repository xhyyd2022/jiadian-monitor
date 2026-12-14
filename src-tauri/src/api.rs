//! 本机数据 API —— **只监听回环地址，不做鉴权**。
//!
//! 目的：把后端已有的数据统一用一套只读 HTTP 接口暴露出来，本机任何程序
//! （面板素材、调试脚本、第三方工具）都能直接取，不必各自去开 USB / 读共享内存 / 解析日志。
//!
//! **为什么可以免鉴权**：只 bind 回环地址（IPv4 `127.0.0.1` + IPv6 `::1`），外网根本
//! 连不上；且接口基本只读，唯二的两个 POST 只作用于本程序自身（唤起窗口 / 退出）。
//!
//! **不写死 `127.0.0.1`**：`localhost` 在双栈机器上可能优先解析成 `::1`，只绑 IPv4 会让
//! `localhost` / `[::1]` 打不开；所以 IPv4 与 IPv6 回环**各绑一个监听**，两种写法都能连。
//!
//! 端点（`GET /` 返回同一份自描述索引）：
//! - `GET  /`          → 接口索引
//! - `GET  /version`   → `{ "version": "x.y.z" }`
//! - `GET  /health`    → `ok`
//! - `GET  /metrics`   → `BasicMetric[]`（23 项基础指标，规范单位）
//! - `GET  /advanced`  → 全量原始传感器；`POST /advanced` 按请求过滤；`GET /advanced/schema`
//! - `GET  /units`     → `{ mode, units }`
//! - `GET  /settings`  → 全部设置项
//! - `GET  /devices`   → 设备列表（本地 WinUSB 枚举 + 上位机富化）
//! - `GET  /link`      → `{ open, ready, serial }`
//! - `GET  /themes`    → 素材主题列表
//! - `POST /app/show`  → 唤起主窗口（仅本机来源：无 Origin 或 `Origin: null`）
//! - `POST /app/quit`  → 归还设备后优雅退出（同上）
//!
//! 面板是 `file://` 页面（origin 为 null），所以响应统一带 `Access-Control-Allow-Origin: *`。
//! 在线素材是 https 远程页面，能读数据接口，但控制类接口会被 Origin 校验挡掉（403）。

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// 本机数据 API 端口。
pub const PORT: u16 = 8766;

/// IPv4 回环是否绑定成功。
static BOUND_V4: AtomicBool = AtomicBool::new(false);
/// IPv6 回环是否绑定成功。
static BOUND_V6: AtomicBool = AtomicBool::new(false);

/// 最近一次绑定失败的错误码 + 描述。界面据此区分「被系统保留段占用」和「被别的程序占了」——
/// 前者由 WinNAT 动态端口段造成、可一键修复；后者只能让用户自己关掉那个程序。
static LAST_BIND_ERR: Mutex<Option<(i32, String)>> = Mutex::new(None);

/// 让轮询线程立刻重试一次绑定（修复完端口后不必干等 5 秒）。
static REBIND_NOW: AtomicBool = AtomicBool::new(false);

/// 修复进行中：这期间让绑定线程以 200ms 的节奏持续重试。
///
/// 关键用途：重启 WinNAT 时有个「窗口期」——服务停下的那几秒端口是空的，
/// 我们必须在这几秒内把 8766 抢到手；否则 WinNAT 一启动又会把同一段重新占回去。
static REPAIR_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 本机数据接口的状态，给界面自检用。
///
/// - `ready`：至少一个回环地址已绑定，接口可用；
/// - `reserved`：端口落在 Windows 保留段（WSAEACCES 10013），可尝试重启 WinNAT 修复；
/// - `unavailable`：其它原因（被别的程序占用 / 被安全策略拦），需要用户自行处理。
#[derive(serde::Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LocalApiState {
    pub status: &'static str,
    pub message: String,
}

/// WSAEACCES：端口在保留段里（Hyper-V / WSL 的 WinNAT 会整段占走）。
const WSAEACCES: i32 = 10013;
/// WSAEADDRINUSE：端口被别的进程监听着。
const WSAEADDRINUSE: i32 = 10048;

/// 回环候选地址：IPv4 `127.0.0.1`、IPv6 `::1`，外加 `localhost` 的解析结果（去重）。
///
/// 绑定、探测（单实例唤醒）都走这一份，避免任何一处写死 `127.0.0.1`：
/// 只写 IPv4 的话，`localhost` 优先解析成 `::1` 的机器会连不上；反之亦然。
pub fn loopback_addrs(port: u16) -> Vec<SocketAddr> {
    let mut v: Vec<SocketAddr> = Vec::with_capacity(4);
    push_unique(&mut v, SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
    push_unique(&mut v, SocketAddr::from((Ipv6Addr::LOCALHOST, port)));
    // `localhost` 理论上就是上面两个之一，但 hosts 文件可能被改过，解析结果一并纳入。
    if let Ok(it) = ("localhost", port).to_socket_addrs() {
        for a in it {
            push_unique(&mut v, a);
        }
    }
    v
}

fn push_unique(v: &mut Vec<SocketAddr>, a: SocketAddr) {
    if !v.contains(&a) {
        v.push(a);
    }
}

/// 服务基址（`http://127.0.0.1:8766` / `http://[::1]:8766`），取**实际在听的那个**。
///
/// 给注入脚本等自用方用：它们要拼 URL，又不该假设回环一定在 IPv4 上。
pub fn base_url() -> String {
    if BOUND_V4.load(Ordering::SeqCst) {
        format!("http://127.0.0.1:{PORT}")
    } else if BOUND_V6.load(Ordering::SeqCst) {
        format!("http://[::1]:{PORT}")
    } else {
        // 还没绑上（或都失败）：给 IPv4 这个最常见的写法，调用方照旧会失败得可预期。
        format!("http://127.0.0.1:{PORT}")
    }
}

/// 把一次绑定失败分类成界面能直接用的三种状态。
fn classify(err: &std::io::Error) -> LocalApiState {
    match err.raw_os_error().unwrap_or(0) {
        // 保留段：WinNAT 动态端口段吃掉了 8766，重启 WinNAT 就能放出来。
        WSAEACCES => LocalApiState {
            status: "reserved",
            message: format!(
                "端口 {PORT} 落在 Windows 保留端口段（WSAEACCES {WSAEACCES}）。\
                 通常是启用 Hyper-V / WSL 后 WinNAT 的动态端口段占用了它。"
            ),
        },
        WSAEADDRINUSE => LocalApiState {
            status: "unavailable",
            message: format!(
                "端口 {PORT} 已被其他程序占用（WSAEADDRINUSE {WSAEADDRINUSE}）。\
                 请关闭占用该端口的程序，或确认上一次的本程序已完全退出后重试。"
            ),
        },
        code => LocalApiState {
            status: "unavailable",
            message: format!("端口 {PORT} 绑定失败：{err}（错误码 {code}）"),
        },
    }
}

/// 当前本机数据接口状态（界面自检用；只读内存，不触发绑定、不碰网络）。
pub fn local_api_state() -> LocalApiState {
    if BOUND_V4.load(Ordering::SeqCst) || BOUND_V6.load(Ordering::SeqCst) {
        return LocalApiState {
            status: "ready",
            message: format!("本机数据接口运行正常（端口 {PORT}）"),
        };
    }
    let last = LAST_BIND_ERR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match last {
        Some((code, desc)) => {
            let mut st = classify(&std::io::Error::from_raw_os_error(code));
            // 分类文案是给用户看的，系统原话留着便于排查，两者都带上。
            if st.status == "unavailable" && !desc.is_empty() {
                st.message = format!("{}（系统原话：{desc}）", st.message);
            }
            st
        }
        None => LocalApiState {
            status: "unavailable",
            message: format!("本机数据接口尚未启动（端口 {PORT}）"),
        },
    }
}

/// 诊断用（`--api-status`）：当场试绑一次拿到真实原因，不启动服务。
///
/// 后台线程还没跑过一轮时 `local_api_state()` 只能报「尚未启动」，
/// 这里做一次真实绑定尝试，把「保留段 / 被占用 / 其它」区分开。
pub fn api_status_probe() -> LocalApiState {
    if BOUND_V4.load(Ordering::SeqCst) || BOUND_V6.load(Ordering::SeqCst) {
        return local_api_state();
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
    match TcpListener::bind(addr) {
        Ok(l) => {
            drop(l);
            LocalApiState {
                status: "ready",
                message: format!("端口 {PORT} 当前可绑定，本机数据接口可以正常工作"),
            }
        }
        Err(e) => classify(&e),
    }
}

/// `--api-status` 的 JSON 输出。
pub fn api_status_json() -> String {
    serde_json::to_string_pretty(&api_status_probe()).unwrap_or_else(|e| {
        format!("{{\"status\":\"unavailable\",\"message\":\"序列化失败：{e}\"}}")
    })
}

/// 修复「端口被 Windows 保留段占用」：提权重启一次 WinNAT，然后等端口释放。
///
/// 只对 `reserved` 生效——被别的程序占用时重启 WinNAT 没有任何帮助，不能瞎动系统服务。
/// 副作用：重启 WinNAT 会短暂中断 WSL / Docker 等虚拟网络（界面已提示用户）。
/// 刻意**不**用 `netsh ... add excludedportrange`：那会把某段端口永久占死，反而更糟。
pub fn local_api_repair() -> Result<LocalApiState, String> {
    let before = local_api_state();
    if before.status != "reserved" {
        return Ok(before);
    }

    // 停 WinNAT → **等主进程真的抢到 8766** → 立刻起 WinNAT。
    //
    // 为什么不能固定 sleep：WinNAT 一停这段端口就释放，主进程每 200ms 重试一次绑定，
    // 正常 200ms 内就绑上了。固定等 3 秒纯属浪费；而等太短又可能还没绑上 WinNAT 就起来、
    // 把同一段重新占回去，白修一次。所以改成**检测**：轮询端口是否已进入监听，抢到就走，
    // 上限 3 秒兜底。
    //
    // 等待必须发生在提权进程里（UAC 只能弹一次），见 `repair_elevated_helper`。
    let exe = std::env::current_exe().map_err(|e| format!("取不到自身程序路径：{e}"))?;
    REPAIR_ACTIVE.store(true, Ordering::SeqCst);
    REBIND_NOW.store(true, Ordering::SeqCst);
    let result =
        crate::lhws_install::run_elevated(&exe.to_string_lossy(), "--api-repair-helper", 120_000);
    REPAIR_ACTIVE.store(false, Ordering::SeqCst);
    let code = result?;
    crate::logging::info(&format!(
        "WinNAT 重启完成（退出码 {code}），确认端口 {PORT} 状态…"
    ));

    // 让轮询线程继续重试，最多再陪跑 3 秒（WinNAT 启动后也可能还要一小会儿才真正放手）。
    for _ in 0..15 {
        REBIND_NOW.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        let now = local_api_state();
        if now.status == "ready" {
            crate::logging::info(&format!("端口 {PORT} 已恢复，本机数据接口重新可用"));
            return Ok(now);
        }
    }

    // 没恢复：把命令退出码一并带出去，用户/日志能看到是不是服务本身不存在。
    let mut now = local_api_state();
    now.message = if code == 0 {
        format!(
            "{} 重启 WinNAT 后端口仍未释放，可能需要重启电脑。",
            now.message
        )
    } else {
        format!("{} 重启 WinNAT 返回退出码 {code}。", now.message)
    };
    Ok(now)
}

/// 提权侧真正干活的一步：停 WinNAT → 等主进程抢到 8766 → 立刻起 WinNAT。
///
/// 由 `--api-repair-helper` 在提权进程里调用。
/// 为什么等待放在这个进程：UAC 只能弹一次，停和起必须在同一次提权里完成；
/// 而"主进程到底绑上没绑上"只有用普通权限跑着的那个进程知道，
/// 所以这里靠连一下回环端口来判断（连上 = 已经 LISTENING）。
///
/// 上限 3 秒：正常 200ms 内就能抢到，等太久没有意义。
pub fn repair_elevated_helper() -> String {
    let stop = run_net(&["stop", "winnat", "/y"]);
    let t0 = std::time::Instant::now();
    let mut bound = false;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
    let addr6 = SocketAddr::from((Ipv6Addr::LOCALHOST, PORT));
    while t0.elapsed() < Duration::from_millis(3000) {
        // 连得上就说明端口已在监听（我们自己的主进程刚绑上）。
        let ok = TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
            || TcpStream::connect_timeout(&addr6, Duration::from_millis(120)).is_ok();
        if ok {
            bound = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let started = run_net(&["start", "winnat"]);
    format!(
        "停止 WinNAT：{stop}；端口已就绪：{}（等待 {}ms）；启动 WinNAT：{started}",
        if bound { "是" } else { "否" },
        t0.elapsed().as_millis()
    )
}

/// 跑一条 `net` 命令（提权进程里用，隐藏窗口、不弹控制台）。
fn run_net(args: &[&str]) -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    match std::process::Command::new("net")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(o) => format!("退出码 {}", o.status.code().unwrap_or(-1)),
        Err(e) => format!("执行失败：{e}"),
    }
}

/// 多条监听之间的串行闸门：保持「同一时刻只处理一个请求」的原有语义。
/// `/devices` 这类会碰 USB 的接口最坏要等控制管道超时，不希望两个地址同时打进来。
static DISPATCH: Mutex<()> = Mutex::new(());

const JSON: &str = "application/json; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";

pub fn spawn() {
    crate::fps::configure();
    thread::spawn(|| {
        // IPv4 与 IPv6 回环是两个不同的 socket（都不是通配地址），互不冲突。
        // - IPv4 失败 → 端口被别的程序占了，或落在系统保留段里；
        // - IPv6 失败 → 系统禁用了 IPv6 栈，降级成「只有 IPv4」，不算错误。
        let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, PORT));

        // 绑定失败不立刻放弃：8766 有可能被 Hyper-V / WSL 的动态端口段临时保留
        // （`netsh int ipv4 show excludedportrange protocol=tcp` 能查到，报 WSAEACCES=10013），
        // 重启 winnat 或重启机器后这一段会变。每 5 秒重试一次，端口一空出来就自动恢复，
        // 用户不用为了「面板没数据」去重启程序。
        let mut warned = false;
        loop {
            let l4 = match TcpListener::bind(v4) {
                Ok(l) => {
                    BOUND_V4.store(true, Ordering::SeqCst);
                    Some(l)
                }
                Err(e) => {
                    if !warned {
                        crate::logging::warn(&format!("本机 API 绑定 {v4} 失败：{e}"));
                    }
                    // 记下来给界面自检用：10013 = 保留段（可修复），10048 = 被别的程序占了。
                    *LAST_BIND_ERR.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((e.raw_os_error().unwrap_or(0), e.to_string()));
                    None
                }
            };
            let l6 = match TcpListener::bind(v6) {
                Ok(l) => {
                    BOUND_V6.store(true, Ordering::SeqCst);
                    Some(l)
                }
                Err(e) => {
                    // 系统禁用 IPv6 时这是常态，且已经有 IPv4 在服务 → 属设计内的降级，记 info。
                    if l4.is_some() {
                        crate::logging::info(&format!(
                            "本机 API 绑定 {v6} 失败（IPv6 可能被禁用，降级为仅 IPv4）：{e}"
                        ));
                    }
                    None
                }
            };

            if l4.is_none() && l6.is_none() {
                if !warned {
                    crate::logging::error(
                        "本机数据 API 未启动：回环地址全部绑定失败。\
                         若错误码是 10013（WSAEACCES），说明端口被系统保留段占用——\
                         常见于装了 Hyper-V / WSL：管理员执行 `net stop winnat && net start winnat` \
                         或重启电脑即可释放；程序每 5 秒会自动重试。",
                    );
                    warned = true;
                }
                // 分小段睡：修复完端口后把 REBIND_NOW 置真，能立刻重试而不用干等 5 秒。
                // 修复进行中则每 200ms 就重试一次——要赶在 WinNAT 重新占段之前把端口抢过来。
                for _ in 0..25 {
                    if REBIND_NOW.swap(false, Ordering::SeqCst)
                        || REPAIR_ACTIVE.load(Ordering::SeqCst)
                    {
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
                continue;
            }
            warned = false;
            *LAST_BIND_ERR.lock().unwrap_or_else(|e| e.into_inner()) = None;

            crate::logging::info(&format!(
                "本机数据 API: {}/  （127.0.0.1 / localhost / [::1] 均可访问）",
                base_url()
            ));
            let mut handles = Vec::with_capacity(2);
            if let Some(l) = l4 {
                handles.push(thread::spawn(move || serve(l)));
            }
            if let Some(l) = l6 {
                handles.push(thread::spawn(move || serve(l)));
            }

            // 只绑上一族时，**持续补绑另一族**。
            //
            // 实际踩到的坑：IPv4 落在保留段（10013）而 IPv6 的 `::1` 还空着，
            // 于是只绑上了 IPv6。但面板注入脚本、第三方工具、README 里的示例
            // 默认都打 `127.0.0.1` —— 缺了 IPv4 就等于「看起来没数据」，
            // 而且过去的实现一旦绑上就不再管另一族，用户只能「停止 → 重新开始」。
            // 这里每 5 秒试一次（修复期间 200ms），端口一空出来就补上。
            while !(BOUND_V4.load(Ordering::SeqCst) && BOUND_V6.load(Ordering::SeqCst)) {
                for _ in 0..25 {
                    if REBIND_NOW.swap(false, Ordering::SeqCst)
                        || REPAIR_ACTIVE.load(Ordering::SeqCst)
                    {
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
                if !BOUND_V4.load(Ordering::SeqCst) {
                    if let Ok(l) = TcpListener::bind(v4) {
                        BOUND_V4.store(true, Ordering::SeqCst);
                        *LAST_BIND_ERR.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        crate::logging::info(&format!("补绑 {v4} 成功：127.0.0.1 现在可用"));
                        handles.push(thread::spawn(move || serve(l)));
                    }
                }
                if !BOUND_V6.load(Ordering::SeqCst) {
                    if let Ok(l) = TcpListener::bind(v6) {
                        BOUND_V6.store(true, Ordering::SeqCst);
                        crate::logging::info(&format!("补绑 {v6} 成功：[::1] 现在可用"));
                        handles.push(thread::spawn(move || serve(l)));
                    }
                }
            }

            for h in handles {
                let _ = h.join();
            }
            // 服务线程都退出了（正常情况下不会）：等一会儿再重来，别空转。
            thread::sleep(Duration::from_secs(5));
        }
    });
}

/// 单条监听串行 accept。
fn serve(listener: TcpListener) {
    for stream in listener.incoming().flatten() {
        let _ = handle(stream);
    }
}

/// 请求头上限。正常请求头只有几百字节，超过即判为异常请求。
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// 请求体上限。`POST /advanced` 的 `advanced-request` 会带一批 `identifier`，
/// 几百条也只有几十 KB，1 MiB 足够；超过按 `413` 回应。
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// 从连接读出一个完整请求，返回 `(请求头, 请求体)`；超限时返回状态行文本。
///
/// **不能只读一次就当请求读完了**：TCP 不保证请求头和请求体落在同一段数据里，
/// 也不保证一次 `read` 就是全部内容。以前这里只读一次（最多 4096 字节），
/// 请求体晚到一点就被当成空请求体，超过 4 KB 的请求体则被截断，
/// 两种情况都会让 `POST /advanced` 解析失败并直接断开连接。
/// 所以先读到空行（请求头结束），再按 `Content-Length` 把请求体读完。
fn read_request(s: &mut TcpStream) -> Result<(String, String), &'static str> {
    const SEP: &[u8] = b"\r\n\r\n";
    let mut req: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        if let Some(p) = req.windows(SEP.len()).position(|w| w == SEP) {
            break p + SEP.len();
        }
        if req.len() > MAX_HEAD_BYTES {
            return Err("431 Request Header Fields Too Large");
        }
        // 对方在请求头发完之前就关闭：按已收到的内容处理。
        // 读超时或连接出错：按 408 回应。
        let n = s.read(&mut buf).map_err(|_| "408 Request Timeout")?;
        if n == 0 {
            break req.len();
        }
        req.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
    let content_length = head
        .lines()
        .skip(1)
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        return Err("413 Payload Too Large");
    }
    while req.len() < head_end + content_length {
        let n = s.read(&mut buf).map_err(|_| "408 Request Timeout")?;
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
    }
    let body = String::from_utf8_lossy(&req[head_end..]).into_owned();
    Ok((head, body))
}

fn handle(mut s: TcpStream) -> std::io::Result<()> {
    // 本地空连接不能永久占用串行 API 线程；不改变指标采样或并发模型。
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    let (head, body) = match read_request(&mut s) {
        Ok(r) => r,
        Err(status) => {
            // 超限请求：按状态行回应后关闭，不进入派发。
            let msg = format!("{{\"error\":\"{status}\"}}");
            let _ = respond(&mut s, status, TEXT, &msg);
            return Ok(());
        }
    };
    let mut first = head.lines().next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("GET").to_string();
    let path = first.next().unwrap_or("/").to_string();
    let route = path.split('?').next().unwrap_or("/");
    // 只解析需要的头：Origin 用来把「唤起/退出」限制在本机页面（file:// → Origin: null）。
    let mut origin: Option<String> = None;
    for line in head.lines().skip(1) {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("origin") {
            origin = Some(v.trim().to_string());
            break;
        }
    }

    // 快照可能等待首帧，既不能占用硬件串行锁，也不能阻塞单地址 accept。
    if method == "GET" && route == "/fps/snapshot" && fps_allowed(origin.as_deref()) {
        static BUSY: AtomicBool = AtomicBool::new(false);
        if BUSY.swap(true, Ordering::AcqRel) {
            return respond(
                &mut s,
                "429 Too Many Requests",
                JSON,
                r#"{"error":"snapshot busy"}"#,
            );
        }
        struct Slot;
        impl Drop for Slot {
            fn drop(&mut self) {
                BUSY.store(false, Ordering::Release);
            }
        }
        let slot = Slot;
        thread::Builder::new()
            .name("fps-export".into())
            .spawn(move || {
                let _slot = slot;
                let _ = respond(&mut s, "200 OK", JSON, &crate::fps::snapshot().to_string());
            })?;
        return Ok(());
    }
    let (status, ctype, body) = if route == "/activity" {
        activity_dispatch(&method, origin.as_deref(), &body)
    } else if route == "/fps" || route.starts_with("/fps/") {
        fps_dispatch(&method, route, origin.as_deref(), &body)
    } else {
        let _serial = DISPATCH.lock().unwrap_or_else(|e| e.into_inner());
        dispatch(&method, route, origin.as_deref(), &body)
    };
    respond(&mut s, status, ctype, &body)
}

fn respond(s: &mut TcpStream, status: &str, ctype: &str, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {ctype}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: *\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.as_bytes().len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body.as_bytes())?;
    s.flush()
}

/// 控制类接口只允许本机来源：`file://` 页面（`Origin: null`）或本机命令行（无 Origin）。
fn control_allowed(origin: Option<&str>) -> bool {
    origin.is_none_or(|o| o.eq_ignore_ascii_case("null"))
}

fn fps_allowed(origin: Option<&str>) -> bool {
    control_allowed(origin) || origin.is_some_and(crate::pipeline::fps_origin_active)
}

/// 程序检测只读接口：素材按名单标识读取状态，不提交程序名。
/// 与 FPS、硬件数据互不依赖，也不持有 DISPATCH。
fn activity_dispatch(
    method: &str,
    _origin: Option<&str>,
    _body: &str,
) -> (&'static str, &'static str, String) {
    match method {
        "OPTIONS" => ("204 No Content", TEXT, String::new()),
        "GET" | "HEAD" => ("200 OK", JSON, crate::activity::snapshot().to_string()),
        _ => (
            "405 Method Not Allowed",
            JSON,
            r#"{"error":"activity is read-only"}"#.into(),
        ),
    }
}

/// FPS 路由独立于硬件数据，不持有 DISPATCH。快照在 handle 中异步派发。
fn fps_dispatch(
    method: &str,
    route: &str,
    origin: Option<&str>,
    body: &str,
) -> (&'static str, &'static str, String) {
    match (method, route) {
        ("OPTIONS", _) => ("204 No Content", TEXT, String::new()),
        ("GET", "/fps/schema") => ("200 OK", JSON, crate::fps::schema().to_string()),
        _ if !fps_allowed(origin) => (
            "403 Forbidden",
            JSON,
            r#"{"error":"inactive origin"}"#.into(),
        ),
        ("GET", "/fps/window") => ("200 OK", JSON, crate::fps::changes(None).to_string()),
        ("POST", "/fps/window") => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Cursor {
                since: Option<u64>,
                panel: Option<u64>,
            }
            match serde_json::from_str::<Cursor>(body) {
                Ok(c)
                    if c.panel
                        .is_some_and(|id| !crate::pipeline::fps_panel_active(id)) =>
                {
                    ("200 OK", JSON, r#"{"paused":true}"#.into())
                }
                Ok(c) => ("200 OK", JSON, crate::fps::changes(c.since).to_string()),
                Err(_) => (
                    "400 Bad Request",
                    JSON,
                    r#"{"error":"invalid window cursor"}"#.into(),
                ),
            }
        }
        ("POST", "/fps") => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct FpsRequest {
                fields: Vec<String>,
                panel: Option<u64>,
            }
            match serde_json::from_str::<FpsRequest>(body) {
                Ok(req)
                    if req
                        .panel
                        .is_some_and(|id| !crate::pipeline::fps_panel_active(id)) =>
                {
                    ("200 OK", JSON, r#"{"paused":true}"#.into())
                }
                Ok(req)
                    if (1..=128).contains(&req.fields.len())
                        && req
                            .fields
                            .iter()
                            .all(|k| crate::fps::schema().get(k).is_some()) =>
                {
                    (
                        "200 OK",
                        JSON,
                        crate::fps::filtered(&req.fields).to_string(),
                    )
                }
                _ => (
                    "400 Bad Request",
                    JSON,
                    r#"{"error":"expected fields from /fps/schema"}"#.into(),
                ),
            }
        }
        _ => (
            "404 Not Found",
            JSON,
            r#"{"error":"unknown fps endpoint"}"#.into(),
        ),
    }
}

fn dispatch(
    method: &str,
    route: &str,
    origin: Option<&str>,
    body: &str,
) -> (&'static str, &'static str, String) {
    // 跨域预检（面板 file:// 直接 fetch 用不到，但第三方网页工具会发）
    if method == "OPTIONS" {
        return ("204 No Content", TEXT, String::new());
    }
    match (method, route) {
        ("GET", "/") => ("200 OK", JSON, index()),
        ("GET", "/version") => (
            "200 OK",
            JSON,
            serde_json::json!({ "version": env!("CARGO_PKG_VERSION") }).to_string(),
        ),
        ("GET", "/health") => ("200 OK", TEXT, "ok".to_string()),
        ("GET", "/metrics") => (
            "200 OK",
            JSON,
            serde_json::to_string(&crate::metrics::basic()).unwrap_or_else(|_| "[]".into()),
        ),
        ("GET", "/units") => ("200 OK", JSON, crate::units::json()),
        ("GET", "/advanced") => match crate::advanced::snapshot_json() {
            Ok(body) => ("200 OK", JSON, body),
            Err(e) => (
                "500 Internal Server Error",
                JSON,
                serde_json::json!({ "error": e }).to_string(),
            ),
        },
        ("GET", "/advanced/schema") => ("200 OK", JSON, crate::advanced::schema_json()),
        ("POST", "/advanced") => {
            match serde_json::from_str::<crate::advanced::AdvancedRequest>(body) {
                Ok(req) => match crate::advanced::filtered_json(&req) {
                    Ok(body) => ("200 OK", JSON, body),
                    Err(e) => (
                        "500 Internal Server Error",
                        JSON,
                        serde_json::json!({ "error": e }).to_string(),
                    ),
                },
                Err(e) => (
                    "400 Bad Request",
                    JSON,
                    serde_json::json!({ "error": format!("advanced-request 解析失败：{e}") })
                        .to_string(),
                ),
            }
        }
        ("GET", "/settings") => (
            "200 OK",
            JSON,
            crate::settings::to_json(&crate::settings::current()).to_string(),
        ),
        ("GET", "/devices") => match crate::device_list_blocking(false) {
            Ok(v) => ("200 OK", JSON, serde_json::Value::Array(v).to_string()),
            Err(e) => (
                "500 Internal Server Error",
                JSON,
                serde_json::json!({ "error": e }).to_string(),
            ),
        },
        ("GET", "/link") => (
            "200 OK",
            JSON,
            serde_json::json!({
                "open": crate::pipeline::link_open(),
                "ready": crate::pipeline::link_ready(),
                "serial": crate::pipeline::link_serial(),
            })
            .to_string(),
        ),
        ("GET", "/themes") => (
            "200 OK",
            JSON,
            serde_json::to_string(&crate::assets::list_themes()).unwrap_or_else(|_| "[]".into()),
        ),
        // 外设电量：品牌 / 型号 / 电量 / 充电状态。数据来自后台轮询线程的快照。
        ("GET", "/peripherals") => ("200 OK", JSON, crate::peripherals::api_json().to_string()),
        // 触发一次立刻重新读盘并轮询（协议 TOML 改完不用重启程序）。
        ("POST", "/peripherals/refresh") => {
            crate::peripherals::refresh();
            ("200 OK", TEXT, "refreshing".to_string())
        }
        // 兼容旧调用：以前不区分方法，GET 也能唤起 / 退出。
        // **收紧**：只允许本机页面（file:// → Origin: null）或本机命令行（无 Origin）；
        // 在线素材是 https 远程页面，Origin 非 null → 403，不能退出/唤起 app。
        (_, "/app/show") => {
            if !control_allowed(origin) {
                (
                    "403 Forbidden",
                    TEXT,
                    "forbidden: local origin only".to_string(),
                )
            } else {
                crate::show_main_window();
                ("200 OK", TEXT, "ok".to_string())
            }
        }
        (_, "/app/quit") => {
            if !control_allowed(origin) {
                (
                    "403 Forbidden",
                    TEXT,
                    "forbidden: local origin only".to_string(),
                )
            } else {
                crate::request_quit();
                ("200 OK", TEXT, "quitting".to_string())
            }
        }
        _ => ("404 Not Found", TEXT, "not found".to_string()),
    }
}

/// 自描述索引：让别的程序（或人）一眼看出有哪些数据可取。
fn index() -> String {
    serde_json::json!({
        "name": "jiadian-monitor local data API",
        "version": env!("CARGO_PKG_VERSION"),
        "note": "只监听回环地址（127.0.0.1 / [::1]，localhost 亦可），仅本机可访问；数据接口不做鉴权，控制接口仅接受本机来源（无 Origin / Origin: null）",
        "base": base_url(),
        "fps": [
            { "method": "POST", "path": "/fps", "desc": "独立可选 FPS 扩展，按 fields 数组申请，直接返回指定字段" },
            { "method": "GET", "path": "/fps/schema", "desc": "FPS 和窗口字段字典，不启动采集" },
            { "method": "GET", "path": "/fps/snapshot", "desc": "一次性全字段快照（最多等待首帧 5 秒）" },
            { "method": "GET", "path": "/fps/window", "desc": "当前前台窗口状态及游标" },
            { "method": "POST", "path": "/fps/window", "desc": "读取 since 游标之后的窗口变化" }
        ],
        "activity": [
            { "method": "GET", "path": "/activity", "desc": "程序检测状态：全屏与各名单运行/前台，只读，不含程序名" }
        ],
        "endpoints": [
            { "method": "GET",  "path": "/",         "desc": "本索引" },
            { "method": "GET",  "path": "/version",  "desc": "版本号" },
            { "method": "GET",  "path": "/health",   "desc": "存活检查（返回 ok）" },
            { "method": "GET",  "path": "/metrics",  "desc": "23 项基础指标（规范单位）" },
            { "method": "GET",  "path": "/units",    "desc": "单位设置 { mode, units }" },
            { "method": "GET",  "path": "/advanced", "desc": "全部原始传感器快照（JSON，含 meta/help/sensors）" },
            { "method": "GET",  "path": "/advanced/schema", "desc": "可申请的硬件类型/传感器类型/identifier 列表" },
            { "method": "POST", "path": "/advanced", "desc": "按 advanced-request 过滤后的原始传感器（body 即请求对象）" },
            { "method": "GET",  "path": "/settings", "desc": "全部设置项" },
            { "method": "GET",  "path": "/devices",  "desc": "设备列表（本地枚举 + 上位机富化）" },
            { "method": "GET",  "path": "/link",     "desc": "USB 接管状态 { open, ready, serial }" },
            { "method": "GET",  "path": "/themes",   "desc": "素材主题列表" },
            { "method": "GET",  "path": "/peripherals", "desc": "外设（鼠标/键盘/耳机）显示名、型号、电量、休眠状态" },
            { "method": "POST", "path": "/peripherals/refresh", "desc": "重新读协议 TOML 并立刻轮询一轮" },
            { "method": "POST", "path": "/app/show", "desc": "唤起主窗口" },
            { "method": "POST", "path": "/app/quit", "desc": "归还设备后退出" }
        ]
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual loopback timing, run by itself with the FPS collector disabled"]
    fn profile_fps_http() {
        use std::time::Instant;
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
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let send = |keys: &[&str]| {
            let body = serde_json::json!({"fields":keys}).to_string();
            let req = format!(
                "POST /fps HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let mut client = TcpStream::connect(addr).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(req.as_bytes()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200"));
            let reply: serde_json::Value =
                serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(reply.as_object().unwrap().len(), keys.len());
            req.len() + response.len()
        };
        const ROUNDS: usize = 30;
        thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..(ROUNDS + 1) * 20 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let (head, body) = read_request(&mut stream).unwrap();
                    assert!(head.starts_with("POST /fps HTTP/1.1"));
                    let (status, ty, json) = fps_dispatch("POST", "/fps", None, &body);
                    respond(&mut stream, status, ty, &json).unwrap();
                }
            });
            let mut samples: [Vec<u128>; 5] = Default::default();
            let mut bytes = [0; 5];
            let origin = Instant::now();
            for r in 0..=ROUNDS {
                let target = origin + Duration::from_secs(r as u64);
                thread::sleep(target.saturating_duration_since(Instant::now()));
                for pos in 0..5 {
                    let i = (r + pos) % 5;
                    let start = Instant::now();
                    bytes[i] = if i == 4 {
                        names.chunks(1).map(send).sum()
                    } else {
                        send(&names[..[2, 3, 12, 16][i]])
                    };
                    if r > 0 {
                        samples[i].push(start.elapsed().as_nanos());
                    }
                }
            }
            for (i, v) in samples.iter_mut().enumerate() {
                v.sort_unstable();
                eprintln!(
                    "http={} rounds={} bytes={} p50_ns={} p95_ns={} max_ns={}",
                    ["2", "3", "12", "16", "16x1"][i],
                    v.len(),
                    bytes[i],
                    v[14],
                    v[28],
                    v[29]
                );
            }
        });
    }

    #[test]
    fn fps_routes_and_legacy_filters() {
        use super::fps_dispatch as dispatch;
        let body = r#"{"fields":["isFullscreen"]}"#;
        let (status, _, data) = dispatch("POST", "/fps", Some("null"), body);
        assert_eq!(status, "200 OK");
        let data: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(data.as_object().unwrap().len(), 1);
        assert!(data.get("isFullscreen").is_some());
        assert_eq!(
            dispatch("POST", "/fps", Some("https://example.org"), body).0,
            "403 Forbidden"
        );
        for invalid in [
            r#"{"all":true}"#,
            r#"{"fields":[]}"#,
            r#"{"fields":["CPU"]}"#,
        ] {
            assert_eq!(dispatch("POST", "/fps", None, invalid).0, "400 Bad Request");
        }
        let legacy_schema = crate::advanced::schema_json();
        assert!(!legacy_schema.contains("presentedFps"));
        assert_eq!(
            dispatch("GET", "/advanced/schema", None, "").0,
            "404 Not Found"
        );
        assert_eq!(
            dispatch("GET", "/fps/snapshot", Some("https://example.org"), "").0,
            "403 Forbidden"
        );
        assert_eq!(
            dispatch("POST", "/fps/window", None, r#"{"since":-1}"#).0,
            "400 Bad Request"
        );
        assert_eq!(
            dispatch("POST", "/fps/window", None, r#"{"panel":0}"#).2,
            r#"{"paused":true}"#
        );
        let legacy = serde_json::from_str::<crate::advanced::AdvancedRequest>(
            r#"{"enabled":true,"all":true}"#,
        )
        .unwrap();
        let old = crate::advanced::filtered_json(&legacy).unwrap();
        assert!(
            serde_json::from_str::<serde_json::Value>(&old)
                .unwrap()
                .get("fps")
                .is_none()
        );
        let catalog: serde_json::Value = serde_json::from_str(&index()).unwrap();
        assert!(
            catalog["fps"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["path"].as_str().unwrap().starts_with("/fps"))
        );
        assert!(!catalog["endpoints"].to_string().contains("/fps"));
    }

    /// 程序检测只读：素材直接读取状态，接口不接受程序名或切换指令。
    #[test]
    fn activity_route_is_read_only() {
        let (status, _, body) = activity_dispatch("GET", None, "");
        assert_eq!(status, "200 OK");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        for key in ["isFullscreen", "windowMode", "processes", "lists"] {
            assert!(v.get(key).is_some(), "{key}");
        }
        assert_eq!(
            activity_dispatch("POST", None, "{}").0,
            "405 Method Not Allowed"
        );
        assert_eq!(activity_dispatch("OPTIONS", None, "").0, "204 No Content");
    }

    /// 端口状态分类：三种典型错误必须落到正确分支，界面靠它决定要不要给「一键修复」。
    #[test]
    fn bind_error_classification_matches_ui_contract() {
        // 10013 = WSAEACCES：Windows 保留段（WinNAT 动态端口段）→ 可修复
        let reserved = classify(&std::io::Error::from_raw_os_error(10013));
        assert_eq!(reserved.status, "reserved");
        assert!(reserved.message.contains("保留端口段"));

        // 10048 = WSAEADDRINUSE：被别的程序监听着 → 只能让用户自己关
        let busy = classify(&std::io::Error::from_raw_os_error(10048));
        assert_eq!(busy.status, "unavailable");
        assert!(busy.message.contains("已被其他程序占用"));

        // 其它错误码：归到 unavailable，且带上错误码，别让用户看到空白原因
        let other = classify(&std::io::Error::from_raw_os_error(109));
        assert_eq!(other.status, "unavailable");
        assert!(other.message.contains("109"));
    }

    /// 状态字符串是前端 TS 联合类型的契约，改了会静默走错分支。
    #[test]
    fn local_api_state_serializes_camel_case_contract() {
        let v = serde_json::to_value(LocalApiState {
            status: "reserved",
            message: "x".into(),
        })
        .unwrap();
        assert_eq!(v["status"], "reserved");
        assert_eq!(v["message"], "x");
        // 只有两个字段：前端 interface 里没有多余项
        assert_eq!(v.as_object().unwrap().len(), 2);
    }

    fn head_for(body_len: usize) -> Vec<u8> {
        format!(
            "POST /advanced HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
             Content-Length: {body_len}\r\n\r\n"
        )
        .into_bytes()
    }

    /// 起一对回环连接：客户端按 `parts` 分几次发送（每段之间停 `gap`），服务端用 `read_request` 读。
    fn round_trip(parts: Vec<Vec<u8>>, gap: Duration) -> Result<(String, String), &'static str> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut c = TcpStream::connect(addr).unwrap();
            for p in parts {
                c.write_all(&p).unwrap();
                c.flush().unwrap();
                thread::sleep(gap);
            }
            // 服务端读完之前不关闭连接
            thread::sleep(Duration::from_millis(500));
        });
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let got = read_request(&mut s);
        client.join().unwrap();
        got
    }

    fn post(body: &str, gap: Duration) -> Result<(String, String), &'static str> {
        let body = body.as_bytes().to_vec();
        let h = head_for(body.len());
        if gap.is_zero() {
            let mut one = h.clone();
            one.extend_from_slice(&body);
            round_trip(vec![one], Duration::ZERO)
        } else {
            round_trip(vec![h, body], gap)
        }
    }

    #[test]
    fn request_head_and_body_in_one_segment() {
        let (h, b) = post(r#"{"enabled":true}"#, Duration::ZERO).unwrap();
        assert!(h.starts_with("POST /advanced HTTP/1.1\r\n"));
        assert_eq!(b, r#"{"enabled":true}"#);
    }

    #[test]
    fn request_body_arrives_in_a_later_segment() {
        // 以前只读一次：请求体晚到就被当成空请求体，POST /advanced 因此解析失败。
        for gap_ms in [15u64, 150] {
            let expected = r#"{"enabled":true,"identifiers":["/amdcpu/0/clock/0"]}"#;
            let (h, b) = post(expected, Duration::from_millis(gap_ms))
                .unwrap_or_else(|e| panic!("间隔 {gap_ms}ms：{e}"));
            assert!(h.contains(&format!("Content-Length: {}", expected.len())));
            assert_eq!(b, expected);
        }
    }

    #[test]
    fn request_body_larger_than_one_read() {
        // 以前一次最多读 4096 字节，超过就被截断。
        let body = format!(
            r#"{{"enabled":true,"identifiers":[{}]}}"#,
            (0..400)
                .map(|i| format!("\"/amdcpu/0/clock/{i}\""))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(body.len() > 4096);
        let (_, b) = post(&body, Duration::ZERO).unwrap();
        assert_eq!(b, body);
        let (_, b) = post(&body, Duration::from_millis(20)).unwrap();
        assert_eq!(b, body);
    }

    #[test]
    fn request_without_body() {
        let (_, b) = round_trip(
            vec![b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n".to_vec()],
            Duration::ZERO,
        )
        .unwrap();
        assert_eq!(b, "");
    }

    #[test]
    fn body_over_limit_is_rejected() {
        let big = vec![b' '; MAX_BODY_BYTES + 1];
        let e = post(std::str::from_utf8(&big).unwrap(), Duration::ZERO).unwrap_err();
        assert_eq!(e, "413 Payload Too Large");
    }
}
