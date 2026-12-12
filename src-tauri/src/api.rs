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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

/// 本机数据 API 端口。
pub const PORT: u16 = 8766;

/// IPv4 回环是否绑定成功。
static BOUND_V4: AtomicBool = AtomicBool::new(false);
/// IPv6 回环是否绑定成功。
static BOUND_V6: AtomicBool = AtomicBool::new(false);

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

/// 多条监听之间的串行闸门：保持「同一时刻只处理一个请求」的原有语义。
/// `/devices` 这类会碰 USB 的接口最坏要等控制管道超时，不希望两个地址同时打进来。
static DISPATCH: Mutex<()> = Mutex::new(());

const JSON: &str = "application/json; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";

pub fn spawn() {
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
                thread::sleep(Duration::from_secs(5));
                continue;
            }
            warned = false;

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
        let Some((k, v)) = line.split_once(':') else { continue };
        if k.trim().eq_ignore_ascii_case("origin") {
            origin = Some(v.trim().to_string());
            break;
        }
    }

    let (status, ctype, body) = {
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
        ("POST", "/advanced") => match serde_json::from_str::<crate::advanced::AdvancedRequest>(body) {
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
                serde_json::json!({ "error": format!("advanced-request 解析失败：{e}") }).to_string(),
            ),
        },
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
        ("GET", "/peripherals") => ("200 OK", JSON, crate::peripherals::json().to_string()),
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
                ("403 Forbidden", TEXT, "forbidden: local origin only".to_string())
            } else {
                crate::show_main_window();
                ("200 OK", TEXT, "ok".to_string())
            }
        }
        (_, "/app/quit") => {
            if !control_allowed(origin) {
                ("403 Forbidden", TEXT, "forbidden: local origin only".to_string())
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
            (0..400).map(|i| format!("\"/amdcpu/0/clock/{i}\"")).collect::<Vec<_>>().join(",")
        );
        assert!(body.len() > 4096);
        let (_, b) = post(&body, Duration::ZERO).unwrap();
        assert_eq!(b, body);
        let (_, b) = post(&body, Duration::from_millis(20)).unwrap();
        assert_eq!(b, body);
    }

    #[test]
    fn request_without_body() {
        let (_, b) = round_trip(vec![b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n".to_vec()], Duration::ZERO)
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
