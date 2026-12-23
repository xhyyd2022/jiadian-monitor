mod activity;
mod advanced;
mod fps;
mod fps_csv;
mod fps_process;
mod fps_window;
mod api;
mod theme;
mod assets;
mod autostart;
mod cpu_usage;
mod device;
mod diff;
mod handoff;
mod live_frame;
mod lhws_install;
mod source_lhws;
mod logging;
mod last_material;
mod metrics;
mod online;
mod peripherals;
mod process_util;
mod units;

/// 离屏面板 WebView2 的 CDP 端口（`main.rs` 设环境变量时要用）。
pub use render::PANEL_CDP_PORT;
mod pipeline;
mod pipeline_lifecycle;
mod render;
mod settings;
pub mod single;
mod tray;
mod winusb;

use serde_json::json;
use std::sync::OnceLock;
use std::time::Duration;
use tauri::Manager;

/// 主 AppHandle（`setup` 时存入）：本地 API 线程靠它切到主线程干活。
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// LibreHardwareService（第三方组件，MPL-2.0）状态：装没装、在不在跑 + 来源/许可信息。
#[tauri::command]
fn lhws_state() -> serde_json::Value {
    lhws_install::state()
}

/// 一键安装 LibreHardwareService：官方源下载 → sha256 校验 → msiexec 提权安装（会弹一次 UAC）。
#[tauri::command]
async fn lhws_install() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(lhws_install::install)
        .await
        .map_err(|e| e.to_string())?
}

/// **重新启动** LibreHardwareService：停 → 起 → 等数据就绪（会弹一次 UAC，除非已有权限）。
///
/// 除了"服务没在跑"，也能治"服务在跑但读不到数据"（卡住）的情况。
#[tauri::command]
async fn lhws_restart() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(lhws_install::restart)
        .await
        .map_err(|e| e.to_string())?
}

/// **卸载** LibreHardwareService：提权 `msiexec /x` + 清理我们自己的下载缓存。
#[tauri::command]
async fn lhws_uninstall() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(lhws_install::uninstall)
        .await
        .map_err(|e| e.to_string())?
}

/// 单独的进度查询：安装/下载过程中界面每 300ms 拉一次画进度条。
#[tauri::command]
fn lhws_progress() -> serde_json::Value {
    lhws_install::progress()
}

/// 当前**启用了哪几路**数据源（前端据此决定要不要提示装 LibreHardwareService）。
#[tauri::command]
fn data_sources() -> serde_json::Value {
    serde_json::json!({
        "lhws": crate::metrics::lhws_enabled(),
    })
}

/// 读全部设置（真值在 exe 同级 `settings.ini`，程序启动时读进内存）。
#[tauri::command]
fn settings_get() -> serde_json::Value {
    settings::to_json(&settings::current())
}

/// 局部更新设置（只认传进来的键）：写回 `settings.ini`，并**立即应用**受影响的运行时状态
/// （日志开关 / 帧率档位 / 单位换算）。返回最新设置。
#[tauri::command]
fn settings_set(patch: serde_json::Value) -> Result<serde_json::Value, String> {
    let s = settings::apply_patch(&patch)?;
    fps::configure();
    logging::info(&format!(
        "[ui] 设置已保存（silent_start={} logging={} high_fps={} units={}）",
        s.silent_start as u8, s.logging as u8, s.high_fps as u8, s.unit_mode
    ));
    Ok(settings::to_json(&s))
}

/// 用系统默认浏览器打开链接。
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    tauri_plugin_opener::open_url(url.as_str(), None::<&str>).map_err(|e| e.to_string())
}

pub fn app_handle() -> Option<&'static tauri::AppHandle> {
    APP.get()
}

/// 给 `main.rs` 用的日志入口（logging 模块是私有的）。
pub fn log_info(msg: &str) {
    logging::info(msg);
}

/// CLI：打印 LibreHardwareService 状态（JSON）。
pub fn lhws_state_json() -> String {
    serde_json::to_string_pretty(&lhws_install::state()).unwrap_or_default()
}

/// CLI：打印本机数据接口的端口状态（`ready` / `reserved` / `unavailable`）。
///
/// 排查「面板没数据」时先跑这个：能直接看出是被系统保留段占了、还是被别的程序占了。
/// 会真实试绑一次端口，但不启动服务、不常驻。
pub fn api_status_json() -> String {
    api::api_status_json()
}

/// CLI：修复「端口被 Windows 保留段占用」（**会弹一次 UAC**），返回修复后的状态 JSON。
///
/// 等价于界面上的「一键修复」：提权重启 WinNAT，并在空窗期抢回端口。
pub fn api_repair_json() -> String {
    match api::local_api_repair() {
        Ok(st) => serde_json::to_string_pretty(&st).unwrap_or_default(),
        Err(e) => serde_json::json!({ "status": "unavailable", "message": e }).to_string(),
    }
}

/// CLI：提权侧的实际动作（`--api-repair` 通过 UAC 拉起，别手动调）。
pub fn api_repair_helper() -> String {
    api::repair_elevated_helper()
}
/// CLI：FPS 管理员采集辅助进程（由主程序经 UAC 拉起，持续运行到停止文件/父进程退出）。
pub fn fps_admin_helper() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 6 || args.get(1).map(String::as_str) != Some("--fps-admin-helper") {
        return Err("--fps-admin-helper 参数不完整".into());
    }
    let out = std::path::PathBuf::from(&args[2]);
    let stop = std::path::PathBuf::from(&args[3]);
    let parent: u32 = args[4]
        .parse()
        .map_err(|_| "父进程号无效".to_string())?;
    let pm = std::path::PathBuf::from(&args[5]);
    fps_process::run_admin_helper(&pm, &out, &stop, parent)
}

/// CLI：只下载 + 校验，不安装（不弹 UAC，用来验证下载链路）。
pub fn lhws_fetch_only() -> Result<String, String> {
    lhws_install::fetch_only()
}

/// CLI：当前下载 / 安装进度（JSON 一行）。
pub fn lhws_progress_json() -> String {
    serde_json::to_string(&lhws_install::progress()).unwrap_or_default()
}

/// CLI：一键安装 LibreHardwareService（官方源下载 + sha256 校验 + 提权安装）。
pub fn lhws_install_now() -> Result<String, String> {
    let v = lhws_install::install()?;
    Ok(serde_json::to_string_pretty(&v).unwrap_or_default())
}

/// 唤起主窗口（第二实例启动时用）。
pub fn show_main_window() {
    if let Some(app) = app_handle() {
        tray::show_main(app);
    }
}

/// 优雅退出：先发退出帧并归还设备，再退出（编译脚本/外部调用用，避免被强杀留下租约）。
///
/// 为什么要有兜底：`AppHandle::exit` 只是往事件循环投一个退出请求，若主窗口已隐藏
/// 到托盘、或离屏面板窗口仍存在，事件循环可能收不到 `ExitRequested`，进程会挂着不退
/// （实测 `POST /app/quit` 返回 `quitting` 后 18 秒仍在跑）。所以这里在投递请求后
/// 等一小会儿，仍未退出就自己 `exit(0)` —— 此时设备租约已在上面归还过，不会留残留。
pub fn request_quit() {
    let Some(app) = app_handle() else {
        // 极端早期（setup 尚未跑完）：没有句柄可用，直接结束进程即可。
        logging::warn("退出请求：尚未拿到应用句柄，直接结束进程");
        std::process::exit(0);
    };
    let app = app.clone();
    std::thread::spawn(move || {
        // 先让调用方把 `200 quitting` 收完再动手：这条命令是 HTTP 请求，
        // 进程退得比应答还快的话，脚本会收到空响应、误判成失败。
        std::thread::sleep(Duration::from_millis(150));
        fps::shutdown();
        logging::info("退出请求：开始归还设备");
        let released = pipeline::release(2000);
        logging::info(&format!(
            "退出请求：设备{}，请求应用退出",
            if released { "已归还" } else { "未确认归还（继续退出）" }
        ));
        // 离屏面板窗口会让 Tauri 认为「还有窗口」，这里主动关掉，避免退出请求被吞。
        if let Some(w) = app.get_webview_window("panel") {
            let _ = w.close();
            logging::info("退出请求：一并关闭离屏面板窗口");
        }
        app.exit(0);
        // 兜底：给事件循环一点时间处理；若它没处理，就自己结束进程。
        std::thread::sleep(Duration::from_millis(1500));
        logging::warn("退出请求：事件循环未在 1.5 秒内退出，强制结束进程");
        std::process::exit(0);
    });
}

#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

/// 基础指标（LibreHardwareService + Windows API 汇总）。
#[tauri::command]
fn basic_metrics() -> Vec<metrics::BasicMetric> {
    metrics::basic()
}

#[tauri::command]
async fn fps_install() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(fps::install).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn fps_status() -> serde_json::Value { fps::status() }

#[tauri::command]
async fn fps_export(path: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = serde_json::to_vec_pretty(&fps::snapshot()).map_err(|e| e.to_string())?;
        std::fs::write(&path, &bytes).map_err(|e| format!("写入失败：{e}"))?;
        Ok(json!({"path":path,"bytes":bytes.len()}))
    }).await.map_err(|e| e.to_string())?
}

/// 导出进阶数据快照（.toml / .txt 内容相同，仅扩展名不同）。
#[tauri::command]
async fn advanced_export(path: String) -> Result<serde_json::Value, String> {
    let (path, bytes) = tauri::async_runtime::spawn_blocking(move || advanced::export_to(&path))
        .await
        .map_err(|e| format!("导出失败：{e}"))??;
    Ok(json!({ "path": path, "bytes": bytes }))
}

/// 前端把关键动作/结果写进同一个日志文件，方便和后台时序对齐。
#[tauri::command]
fn log_event(msg: String) {
    logging::info(&format!("[ui] {msg}"));
}

/// 打开主窗口的 DevTools（设置页的开关打开后才允许调用）。
#[tauri::command]
fn open_devtools(app: tauri::AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("main") {
        w.open_devtools();
        logging::info("[ui] 打开 DevTools");
    }
}

/// 设置窗口主题（Windows 上会一并把**原生标题栏**切深/浅色）。
#[tauri::command]
fn set_window_theme(app: tauri::AppHandle, dark: bool) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("main") {
        let t = if dark { tauri::Theme::Dark } else { tauri::Theme::Light };
        let _ = w.set_theme(Some(t));
    }
}

/// 设备信息：SN / 能力(JED) / 电压 / 显示状态。
///
/// **必须 async + `spawn_blocking`**：内部要接管设备（可能向 GUI 申请移交并重试退避），
/// 是同步阻塞调用。放在 tokio worker 上会占住运行时；设备被拔掉时更会把后续 invoke
/// 一起拖住，界面表现为「死机」。丢到阻塞线程池后界面始终可响应，失败也能正常回错。
#[tauri::command]
async fn device_info(serial: Option<String>) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || device::info(serial))
        .await
        .map_err(|e| format!("读取设备信息失败：{e}"))?
}

/// 设亮度 0..=255（0 = 息屏）。
#[tauri::command]
async fn device_set_brightness(serial: Option<String>, value: u8) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || device::set_brightness(serial, value))
        .await
        .map_err(|e| format!("设置亮度失败：{e}"))?
}

/// 设旋转 0..=3。
#[tauri::command]
async fn device_set_rotation(serial: Option<String>, value: u8) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || device::set_rotation(serial, value))
        .await
        .map_err(|e| format!("设置旋转失败：{e}"))?
}

/// 跟随息屏 开/关。
#[tauri::command]
async fn device_set_follow_off(serial: Option<String>, value: bool) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || device::set_follow_off(serial, value))
        .await
        .map_err(|e| format!("设置跟随息屏失败：{e}"))?
}

/// 完整下发一次设备配置（亮度 + 旋转 + 跟随息屏），改任一项都调它。
#[tauri::command]
async fn device_apply_config(
    serial: Option<String>,
    brightness: u8,
    rotation: u8,
    follow_off: bool,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        device::apply_config(serial, brightness, rotation, follow_off)
    })
    .await
    .map_err(|e| format!("下发配置失败：{e}"))?
}

/// 是否已设置开机自启动。
#[tauri::command]
fn autostart_get() -> bool {
    autostart::enabled()
}

/// 设置 / 取消开机自启动。
#[tauri::command]
fn autostart_set(value: bool) -> Result<String, String> {
    let r = autostart::set(value)?;
    logging::info(&format!("[ui] {r}"));
    Ok(r)
}

/// 是否开启静默启动（读 `settings.ini` 的 `[app] silent_start`）。
///
/// 必须在 `setup()` 里就能拿到：窗口显不显示那时就要定，前端还没跑，
/// 所以这个值只能来自文件（`settings.ini`）而不是前端设置。
pub fn silent_start_enabled() -> bool {
    settings::current().silent_start
}

/// 初始化文件日志（CLI 无界面模式也用）。
pub fn init_logging() {
    logging::init();
}

/// 前端订阅预览：交进来一个 `Channel`，之后每帧 PNG **原始字节**直接推过去。
///
/// **不走事件**（`emit` 会把 payload 内联进 JS 源码再 eval，每帧编译一段新脚本 →
/// 渲染进程内存持续上涨）；`Channel` 走 IPC 队列 + 二进制传输，不逐帧编译。
#[tauri::command]
fn preview_subscribe(channel: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>) {
    pipeline::set_preview_channel(channel);
}

/// 枚举 WinUSB 设备（path + serial）。会逐个打开设备读 SN，属阻塞操作 → 丢阻塞线程池。
#[tauri::command]
async fn usb_list() -> Result<Vec<serde_json::Value>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        Ok(winusb::list_devices()?
            .into_iter()
            .map(|(p, sn)| json!({ "path": p, "serial": sn }))
            .collect())
    })
    .await
    .map_err(|e| format!("枚举 USB 设备失败：{e}"))?
}

/// 设备列表：本地 WinUSB 物理枚举 + GUI `/usb/status` 的 `devices[]` 富化（尺寸 / 机型）。
///
/// 物理枚举保证「没点连接也能看到设备」；GUI 那份顺带给出 `panelWidth/Height` 与
/// `hardwareVariant`，**不用逐台开 USB 读 JED** 就能知道是 320×240 还是 320×170。
/// 扫描设备：本地 WinUSB 物理枚举 + GUI `/usb/status` 的 `devices[]` 富化（尺寸 / 机型）。
///
/// `force = true`（界面上「刷新」按钮）：强制以物理枚举为准，
/// 不再合并「GUI 认为还连着、但本地枚举不到」的幽灵设备；设备被拔掉后不会残留在列表里。
#[tauri::command]
async fn device_list(force: Option<bool>) -> Result<Vec<serde_json::Value>, String> {
    // 物理枚举要逐个开设备 + 问 GUI，都是阻塞调用 → 丢阻塞线程池，别占住 tokio worker
    tauri::async_runtime::spawn_blocking(move || device_list_blocking(force.unwrap_or(false)))
        .await
        .map_err(|e| format!("扫描设备失败：{e}"))?
}

pub(crate) fn device_list_blocking(force: bool) -> Result<Vec<serde_json::Value>, String> {
    let phys = winusb::list_devices().unwrap_or_default();
    let gui_devs: Vec<serde_json::Value> = handoff::status()
        .ok()
        .and_then(|v| v.get("devices").and_then(|d| d.as_array()).cloned())
        .unwrap_or_default();
    // SN 忽略大小写匹配：GUI 与本地枚举的来源可能大小写不同，直接用 `==` 会漏富化
    let find_gui = |sn: &str| {
        gui_devs.iter().find(|d| {
            d.get("serial")
                .and_then(|s| s.as_str())
                .is_some_and(|x| x.eq_ignore_ascii_case(sn))
        })
    };
    let enrich = |d: Option<&serde_json::Value>| {
        (
            d.and_then(|d| d.get("panelWidth")).and_then(|v| v.as_u64()),
            d.and_then(|d| d.get("panelHeight")).and_then(|v| v.as_u64()),
            d.and_then(|d| d.get("hardwareVariant"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            d.and_then(|d| d.get("connected"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        )
    };

    let mut out: Vec<serde_json::Value> = Vec::new();
    for (path, sn) in &phys {
        let (w, h, variant, connected) = enrich(sn.as_deref().and_then(find_gui));
        out.push(json!({
            "serial": sn,
            "path": path,
            "width": w,
            "height": h,
            "variant": variant,
            "connected": connected,
        }));
    }
    // GUI 报告但本地没枚举到的（少见，兜底）。
    // 强制刷新时不合并这些「GUI 认为还连着、但物理枚举不到」的条目，
    // 否则拔掉后残留的幽灵设备会一直卡在列表里；但**本程序正在接管的设备**必须保留
    // （渲染中刷新时，WinUSB 句柄被管线占着，物理枚举可能读不到 SN）。
    if force {
        if let Some(sn) = pipeline::link_serial() {
            if !out.iter().any(|o| {
                o.get("serial")
                    .and_then(|s| s.as_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case(&sn))
            }) {
                let (w, h, variant, _connected) = enrich(find_gui(&sn));
                out.push(json!({
                    "serial": sn,
                    "path": serde_json::Value::Null,
                    "width": w,
                    "height": h,
                    "variant": variant,
                    "connected": true,
                }));
            }
        }
        crate::logging::info(&format!(
            "强制重新枚举：物理 {} 台，GUI {} 台（不合并 GUI 独有条目）",
            phys.len(),
            gui_devs.len()
        ));
    } else {
        for d in &gui_devs {
            let sn = d.get("serial").and_then(|s| s.as_str()).unwrap_or("");
            if sn.is_empty()
                || out.iter().any(|o| {
                    o.get("serial")
                        .and_then(|s| s.as_str())
                        .is_some_and(|x| x.eq_ignore_ascii_case(sn))
                })
            {
                continue;
            }
            let (w, h, variant, connected) = enrich(Some(d));
            out.push(json!({
                "serial": sn,
                "path": serde_json::Value::Null,
                "width": w,
                "height": h,
                "variant": variant,
                "connected": connected,
            }));
        }
    }
    Ok(out)
}

/// 查询 GUI 的 `/usb/status`（GUI 未运行时返回 Err）。
#[tauri::command]
async fn usb_gui_status() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(handoff::status)
        .await
        .map_err(|e| format!("查询上位机状态失败：{e}"))?
}

/// 走「移交 → 打开 → 发一帧全屏测试图 → 读回执 → 结束移交」验证 USB 下发。
#[tauri::command]
async fn usb_test_pattern(
    serial: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        usb_test(serial, width.unwrap_or(320), height.unwrap_or(240))
    })
    .await
    .map_err(|e| format!("USB 测试失败：{e}"))?
}

/// 启动实时渲染管线（app 自带 WebView2 离屏窗口 → 差分 → USB 下发），每帧推 `preview` 事件。
/// **必须 async**：里面要创建 WebView2 窗口，同步命令跑在主线程上会死锁。
#[tauri::command]
async fn render_start(
    app: tauri::AppHandle,
    html: String,
    serial: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    request_id: Option<String>,
) -> Result<String, String> {
    // **先注册再入队**：前端超时后可能立刻发 `render_cancel`，若等阻塞线程排到才开始
    // 注册，取消就会落空、后台照样开一轮新管线。注册持 fail-fast 占用，忙时直接报错，
    // 不会排队后执行一个已经过时的启动。
    let request = pipeline::prepare_start(request_id)?;
    // `start_prepared` 内部有「等上一轮收尾 + 建离屏窗口 + 等 CDP 目标 + 接管 USB」的
    // 阻塞等待 → 丢阻塞线程池。USB 接管也在这里完成，所以命令返回时 `link_open` 已是
    // 最终结果，不再是「返回 started 但 USB 还没接管」。
    let started = tauri::async_runtime::spawn_blocking(move || {
        pipeline::start_prepared(
            app,
            html,
            serial,
            width.unwrap_or(320),
            height.unwrap_or(240),
            request,
        )
    })
    .await
    .map_err(|e| format!("启动渲染失败：{e}"))??;
    let open = pipeline::link_open();
    crate::logging::info(&format!(
        "render_start 完成：{}（{started}）",
        if open { "USB 已接管" } else { "仅预览" }
    ));
    Ok(if open {
        started
    } else {
        format!("{started}（USB 未接管，仅预览）")
    })
}

/// 停止管线并等设备归还。返回给界面提示。
#[tauri::command]
async fn render_stop() -> Result<String, String> {
    Ok(if pipeline::stop_and_wait(1500).await {
        "已停止".into()
    } else {
        "已停止（仍在收尾）".into()
    })
}

/// **取消接管**：发 LIVE 退出帧（设备回默认素材）+ 归还控制权给官方上位机。
#[tauri::command]
async fn render_release() -> Result<String, String> {
    // 与 `render_start` 同理：**先占坑再入队**。否则阻塞线程排队期间用户又启动了一轮，
    // 排到的释放会把**新一轮**的链路关掉。占坑后这次释放只针对「此刻已有的会话」。
    let request = match pipeline::prepare_release() {
        Ok(request) => request,
        // 启停操作忙时，`prepare_release` 已经定向取消当前/待启动会话；这里不抛错：
        // 抛错只会让界面显示失败，而后台其实已在收尾。字符串仍**不是**释放凭据，
        // 前端会继续轮询 `render_state` 直到 `idle`。
        Err(e) => return Ok(format!("已请求取消接管（仍在收尾）：{e}")),
    };
    let ok = tauri::async_runtime::spawn_blocking(move || {
        pipeline::release_prepared(request, 1500)
    })
    .await
    .unwrap_or(false);
    Ok(if ok {
        "已取消接管，控制权已归还".into()
    } else {
        "已取消接管（仍在收尾）".into()
    })
}

/// 管线会话状态快照：纯内存、不碰 USB/网络，前端轮询用它判断「是否真的已释放」。
#[tauri::command]
fn render_state() -> serde_json::Value {
    pipeline::state()
}

/// 界面点「刷新」时让正在运行的会话立刻重试接管 USB（平时是 0.8–8s 自动重试）。
#[tauri::command]
fn usb_retry_now() {
    pipeline::retry_usb_now();
}

/// 定向取消某个启动请求（只命中 requestId 完全相同的会话；重复调用幂等）。
#[tauri::command]
fn render_cancel(request_id: String) -> Result<serde_json::Value, String> {
    pipeline::cancel_request(&request_id)
}

/// 扫描 `assets/` 下的主题（一级子文件夹），返回 主题名 + 相对页面路径（已排序）。
#[tauri::command]
fn list_themes() -> Vec<assets::Theme> {
    assets::list_themes()
}

/// 当前 USB 链路状态：`open` = 已接管、`ready` = 管线已做过接管尝试、`serial` = 接管中的 SN。
/// 前端用它等「管线真正接管完」再读设备信息，避免和管线并发抢设备。
#[tauri::command]
fn link_state() -> serde_json::Value {
    serde_json::json!({
        "open": pipeline::link_open(),
        "ready": pipeline::link_ready(),
        "serial": pipeline::link_serial(),
    })
}

/// 「手动导入」对话框的默认定位目录（`assets/` 的绝对路径）。
#[tauri::command]
fn assets_dir() -> Option<String> {
    assets::dir().map(|p| p.to_string_lossy().to_string())
}

/// 读取当前主题（`Theme/theme.toml` 或选中的子目录），没有文件时自动建一份默认主题。
#[tauri::command]
fn theme_load() -> Result<theme::ThemeData, String> {
    theme::load()
}

/// 保存主题（颜色、图片缩放/位置、不透明度都在 TOML 内）。
#[tauri::command]
fn theme_save(config: theme::ThemeConfig) -> Result<(), String> {
    theme::save(&config)
}

/// 导入背景图到 `Theme/background.<ext>`，返回文件名。
#[tauri::command]
fn theme_import_image(path: String) -> Result<String, String> {
    theme::import_image(&path)
}

/// 读取 `Theme/` 下的图片字节，前端转 Blob URL 预览。
#[tauri::command]
fn theme_image_bytes(name: String) -> Result<Option<Vec<u8>>, String> {
    theme::image_bytes(&name)
}

/// 清除主题背景图（TOML 里的 image 由前端置空后再保存）。
#[tauri::command]
fn theme_clear_image() -> Result<(), String> {
    theme::clear_image()
}

/// 打开 `Theme/` 文件夹，方便用户直接编辑/备份。
#[tauri::command]
fn theme_open_dir() -> Result<(), String> {
    theme::open_dir()
}

/// 把当前主题包（theme.toml + 背景图）保存到用户选择的文件夹。
#[tauri::command]
fn theme_export(dir: String, overwrite: bool) -> Result<String, String> {
    theme::export(&dir, overwrite)
}

/// 手动导入：把选中的 HTML（连同同目录图片）整理成主题文件夹，返回落位后的主题。
#[tauri::command]
fn import_panel(src: String) -> Result<assets::Theme, String> {
    assets::import(&src)
}

/// 在线素材列表：`online/*.toml`（一条 = 一个在线页面）。字段为 snake_case。
#[tauri::command]
fn online_list() -> Result<Vec<online::OnlineSource>, String> {
    online::list()
}

/// 在线素材保存（`id = None` 新建；否则覆盖）。返回落盘后的完整对象。
#[tauri::command]
fn online_save(
    id: Option<String>,
    title: String,
    description: String,
    url_v1p: String,
    url_v2: String,
) -> Result<online::OnlineSource, String> {
    online::save(id, title, description, url_v1p, url_v2)
}

#[tauri::command]
fn online_delete(id: String) -> Result<(), String> {
    online::delete(id)
}

/// `online/` 的相对标签（界面显示用，不暴露本机绝对路径）。
#[tauri::command]
fn online_dir() -> Result<String, String> {
    online::dir_label_string()
}

/// 在资源管理器里打开 `online/`（缺失时自动创建）。
#[tauri::command]
fn online_open_dir() -> Result<(), String> {
    let p = online::ensure_dir()?;
    tauri_plugin_opener::open_path(p, None::<&str>).map_err(|e| e.to_string())
}

/// 只取内存中的外设快照。
#[tauri::command]
fn peripherals_state() -> serde_json::Value {
    peripherals::json()
}

/// 本机数据接口自检（端口 8766 是否可用、为什么不可用）。只读内存，不碰网络。
#[tauri::command]
fn local_api_status() -> api::LocalApiState {
    api::local_api_state()
}

/// 修复端口被 Windows 保留段占用：提权重启 WinNAT 后重新检测。
///
/// 走阻塞线程：提权要等 UAC 确认 + 服务重启，不能卡住界面主线程。
#[tauri::command]
async fn local_api_repair() -> Result<api::LocalApiState, String> {
    tauri::async_runtime::spawn_blocking(api::local_api_repair)
        .await
        .map_err(|e| format!("修复任务异常结束：{e}"))?
}

/// 首次展示前只确认在场，不等待任何设备回包。
#[tauri::command]
async fn peripherals_discover() -> Result<peripherals::Snapshot, String> {
    peripherals::discover(false).await
}

#[tauri::command]
async fn peripherals_refresh() -> Result<peripherals::Snapshot, String> {
    peripherals::discover(true).await
}

/// 改一只外设的显示名（写进 settings.ini，返回改名后的快照）。
///
/// `instance` 为空 = 同型号共用；`name` 为空 = 恢复默认名。
#[tauri::command]
fn peripherals_rename(
    vid: String,
    pid: String,
    instance: Option<String>,
    name: Option<String>,
) -> Result<serde_json::Value, String> {
    let vid_num = u16::from_str_radix(vid.trim(), 16)
        .map_err(|_| format!("VID 不是合法的十六进制：{vid}"))?;
    let pid_num = u16::from_str_radix(pid.trim(), 16)
        .map_err(|_| format!("PID 不是合法的十六进制：{pid}"))?;
    peripherals::rename(vid_num, pid_num, instance.as_deref(), name.as_deref())?;
    logging::info(&format!(
        "[peripherals] 改名：{:04X}:{:04X}{} -> {}",
        vid_num,
        pid_num,
        instance
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!("@{s}"))
            .unwrap_or_default(),
        name.as_deref().unwrap_or("（恢复默认）")
    ));
    Ok(peripherals::json())
}

/// 外设协议库目录的**相对标签**（如 `<程序目录>\peripherals`）。
///
/// 界面显示这个而不是绝对路径：程序装在哪个盘、哪个目录都不影响显示，
/// 也就不会把某台机器的位置写死进界面或文档。
#[tauri::command]
fn peripherals_dir() -> Option<String> {
    peripherals::dir().map(|p| peripherals::dir_label(&p))
}

/// 在资源管理器里打开协议库目录（界面上点「打开目录」）。
///
/// 绝对路径只在这一处交给系统文件管理器，不进界面文本。
#[tauri::command]
fn peripherals_open_dir() -> Result<(), String> {
    let p = peripherals::dir().ok_or_else(|| {
        "找不到 peripherals 目录（应在程序同级，或当前目录下的 peripherals）".to_string()
    })?;
    tauri_plugin_opener::open_path(p, None::<&str>).map_err(|e| e.to_string())
}

/// 无界面：跑一轮外设识别并输出 JSON（供 `--peripherals-dump`）。
pub fn dump_peripherals_json() -> String {
    peripherals::dump_text()
}

/// 无界面：列出本机 HID 端点（供 `--peripherals-hid`）。
pub fn dump_peripherals_hid() -> String {
    peripherals::hid_dump()
}

/// 无界面：逐 HID 集合展开（`--peripherals-hid-all`），协议排查用。
pub fn dump_peripherals_hid_all() -> String {
    peripherals::hid_dump_all()
}

/// 无界面：把「PID 命中、VID 没命中」的设备逐个候选档位试一遍（供 `--peripherals-probe`）。
pub fn dump_peripherals_probe() -> String {
    peripherals::probe_dump()
}

/// 无界面：读一次设备信息（供 `--device-info`）。
///
/// 存在的意义是**排除界面的干扰**：型号显示 UNKNOWN 时，先用它确认是设备回包问题还是前端问题。
pub fn dump_device_info() -> String {
    match device::info(None) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|e| format!("序列化失败：{e}")),
        Err(e) => format!("ERR: {e}"),
    }
}

/// 无界面：回放所有品牌 JSON 里的 `sample`（供 `--peripherals-selftest`）。
pub fn peripherals_selftest() -> Result<String, String> {
    let (checked, fails) = peripherals::selftest();
    if fails.is_empty() {
        Ok(format!("外设协议自检通过：回放 {checked} 条 sample"))
    } else {
        Err(format!(
            "外设协议自检失败（回放 {checked} 条）：\n{}",
            fails.join("\n")
        ))
    }
}

/// 关闭按钮（设置开启时）：收进系统托盘；托盘不可用则回退任务栏最小化。
#[tauri::command]
fn hide_to_tray(app: tauri::AppHandle) -> Result<String, String> {
    use tauri::Manager;
    let w = app.get_webview_window("main").ok_or("主窗口不存在")?;
    if !tray::available() {
        w.minimize().map_err(|e| e.to_string())?;
        logging::info("[ui] 托盘不可用 → 已回退任务栏最小化");
        return Ok("minimized".into());
    }
    w.hide().map_err(|e| e.to_string())?;
    logging::info("[ui] 关闭 → 已收进系统托盘（左键托盘图标恢复）");
    Ok("hidden".into())
}

/// 无界面：跑 N 秒渲染管线（验证用）。
pub fn render_headless(html: String, seconds: f64) -> Result<String, String> {
    pipeline::run_headless(html, None, 320, 240, seconds)
}

/// 无界面：打开面板并截图（诊断用）。
pub fn capture_shot(html: String, out: String) -> Result<String, String> {
    pipeline::capture_shot(&html, &out)
}

pub fn usb_test(serial: Option<String>, w: u32, h: u32) -> Result<String, String> {
    // 与渲染管线同一套三态判定：接口不可达时不能当成「没运行」去抢设备。
    let (gui, probe_status) = match handoff::probe() {
        handoff::GuiProbe::Running { status, .. } => (true, Some(status)),
        handoff::GuiProbe::NotRunning => (false, None),
        handoff::GuiProbe::Unreachable(why) => {
            return Err(format!(
                "上位机接口不可达：{why}。为避免错误接管，本次未做 USB 测试；请稍后重试或先退出上位机。"
            ))
        }
    };

    let target = match serial {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ if gui => {
            let st = probe_status.unwrap_or_else(|| json!({}));
            st.get("devices")
                .and_then(|d| d.as_array())
                .and_then(|a| {
                    a.iter()
                        .find_map(|e| e.get("serial").and_then(|s| s.as_str()))
                })
                .or_else(|| st.get("serial").and_then(|s| s.as_str()))
                .ok_or("GUI 未列出设备 SN")?
                .to_string()
        }
        _ => winusb::list_devices()?
            .into_iter()
            .find_map(|(_, sn)| sn)
            .ok_or("没有可用设备")?,
    };

    let client_id = format!("jiadian-monitor-{}", std::process::id());
    let mut lease: Option<String> = None;
    if gui {
        let r = handoff::handoff_start(&target, &client_id, 90)?;
        if r.get("ok").and_then(|b| b.as_bool()) != Some(true) {
            return Err(format!("移交失败：{r}"));
        }
        lease = r
            .get("leaseId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        std::thread::sleep(Duration::from_millis(1500));
    }

    let result = (|| -> Result<String, String> {
        let dev = winusb::find_by_serial(&target)?;
        let frame = build_test_frame(w, h);
        let sent = dev.write(&frame)?;
        let ack = dev.read(256)?;
        let (kind, reason) = live_frame::parse_ack(ack.as_deref());
        Ok(format!(
            "SN={:?} sent={}B ack={} {}",
            dev.serial,
            sent,
            kind,
            reason.unwrap_or_default()
        ))
    })();

    if let Some(id) = lease {
        let _ = handoff::handoff_finish(&id, &target);
    }
    result
}

/// 8 段彩色竖条测试图（全屏 mode 0）。
fn build_test_frame(w: u32, h: u32) -> Vec<u8> {
    let bars: [[u8; 3]; 8] = [
        [255, 255, 255],
        [255, 255, 0],
        [0, 255, 255],
        [0, 255, 0],
        [255, 0, 255],
        [255, 0, 0],
        [0, 0, 255],
        [0, 0, 0],
    ];
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let b = bars[(((x * 8) / w).min(7)) as usize];
            let o = ((y * w + x) * 3) as usize;
            rgb[o] = b[0];
            rgb[o + 1] = b[1];
            rgb[o + 2] = b[2];
        }
    }
    let payload = live_frame::rgb888_to_rgb565_be(&rgb);
    live_frame::frame_full(&payload)
}

/// 启动本地指标 API（CLI 无界面模式下也能用）。
pub fn start_api() {
    // GUI / 独立截图与渲染共用模式门控；关闭时不启动自算采样。
    cpu_usage::spawn();
    api::spawn();
}

/// 无界面用途：把 23 项基础指标序列化成 JSON（供 `--dump-metrics` 命令行使用）。
/// **采样两次**（间隔 1.2 s）：网络速率要两次采样才推得出来，只采一次永远是 `—`。
pub fn dump_metrics_json() -> String {
    // 网络速率要两次采样才推得出来；这段等待顺便当作 CPU 自算的采样间隔
    let _ = metrics::basic();
    cpu_usage::sample_once(std::time::Duration::from_millis(1200));
    match serde_json::to_string_pretty(&metrics::basic()) {
        Ok(s) => s,
        Err(e) => format!("{{\"error\": \"{e}\"}}"),
    }
}

/// CPU 诊断：遵守大小核兼容模式，关闭时不强制采样。
/// Utility 是效用口径，Time/GetSystemTimes 是时间口径，不承诺与任务管理器恒等。
/// 保留 PDH 默认封顶语义，不把输出称为原始 uncapped 数值。
pub fn dump_cpu_json() -> String {
    // 开启时等待唯一worker的一轮采样；关闭时只等待，不启动自算。
    cpu_usage::sample_once(std::time::Duration::from_millis(1200));
    cpu_usage::dump_json()
}

/// 无界面用途：LibreHardwareService 共享内存里的**全部原始传感器**（供 `--dump-lhws` 排查用）。
pub fn dump_lhws_json() -> String {
    crate::source_lhws::dump_raw_json()
}

/// 无界面用途：Win32 看到的**物理网卡**原样列表（供 `--dump-nics` 排查用）。
pub fn dump_nics_json() -> String {
    metrics::dump_nics_json()
}

/// 无界面用途：当前单位设置 JSON（供 `--dump-units` 排查用）。
pub fn dump_units_json() -> String {
    units::json()
}

/// 无界面用途：设置单位配置（供 `--units` 用）。
/// 写法：`auto`（全自动）或 `manual:capacity=MB,rate=MB/s,temperature=℃,duration=分`
/// （冒号后没写的族 = 跟随素材）。
pub fn set_units_cli(spec: &str) -> Result<String, String> {
    let (mode, rest) = match spec.split_once(':') {
        Some((m, r)) => (m.trim(), r),
        None => (spec.trim(), ""),
    };
    let mut map = std::collections::HashMap::new();
    for kv in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (k, v) = kv
            .split_once('=')
            .ok_or_else(|| format!("单位条目要写成 族=单位：{kv}"))?;
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    units::set(mode.to_string(), map);
    Ok(units::json())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logging::init();
    // panic 也要落到日志文件：release 是 GUI 子系统、没有控制台，
    // 否则一次崩溃在日志里就是「上一条日志之后什么都没有」。
    logging::install_panic_hook();
    logging::info("=== jiadian-monitor 启动 ===");
    let stopped = fps_process::cleanup_stale_sessions();
    if stopped > 0 {
        logging::info(&format!("已清理 {stopped} 个残留 FPS 采集会话"));
    }
    last_material::cleanup();
    logging::info(&format!("数据源：{}", metrics::source_hint()));
    // 可选 CPU 自算控制器：关闭时不采样，默认 CPU 总值来自 LHS。
    cpu_usage::spawn();

    // 本地指标 API：面板网页直接 fetch，无需注入。
    api::spawn();

    // 外设电量：后台线程按 `peripherals/index.toml` 的间隔轮询 HID 设备。
    peripherals::spawn();

    // 改名（jiaidian → jiadian）后把旧的自启动值搬过来，别让它继续指向旧 exe。
    autostart::migrate_legacy();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            match APP.set(app.handle().clone()) {
                Ok(()) => logging::info("setup：应用句柄已登记"),
                Err(_) => logging::warn("setup：应用句柄登记失败（已有旧值）"),
            }
            lhws_install::set_app_handle(app.handle().clone());
            // 设置已从 `settings.ini` 读进内存（logging 初始化时触发的）：把运行时档位对齐一次。
            // 单位换算在 `settings::load()` 里已灌好，这里只补帧率档位。
            pipeline::set_high_fps(settings::current().high_fps);
            // 窗口图标 = 应用图标（任务栏/Alt+Tab 都用它）
            if let Some(w) = app.get_webview_window("main") {
                if let Some(ic) = app.default_window_icon() {
                    let _ = w.set_icon(ic.clone());
                }
            }
            if let Err(e) = tray::setup(app.handle()) {
                logging::warn(&format!(
                    "系统托盘创建失败：{e}（关闭按钮回退为最小化到任务栏）"
                ));
            }
            // 主窗口在配置里是 `visible:false`（避免启动瞬间闪一下）。这里按「静默启动」决定显示与否：
            // 开启 → 保持隐藏、只留托盘（左键恢复）；未开启 → 立即显示并聚焦。
            // 托盘不可用时**必须显示窗口**，否则用户无处可点、找不到程序。
            if let Some(w) = app.get_webview_window("main") {
                if silent_start_enabled() && tray::available() {
                    logging::info("静默启动：主窗口保持隐藏（托盘左键恢复）");
                } else {
                    if silent_start_enabled() {
                        logging::warn("静默启动已开启，但托盘不可用 → 显示主窗口（避免找不到）");
                    }
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            greet,
            basic_metrics,
            advanced_export,
            fps_install,
            fps_status,
            activity::activity_config,
            activity::activity_save,
            activity::activity_candidates,
            fps_export,
            log_event,
            open_devtools,
            set_window_theme,
            device_info,
            device_set_brightness,
            device_set_rotation,
            device_set_follow_off,
            device_apply_config,
            autostart_get,
            autostart_set,
            settings_get,
            settings_set,
            preview_subscribe,
            lhws_state,
        lhws_progress,
            lhws_install,
            lhws_restart,
            lhws_uninstall,
            data_sources,
            open_url,
            usb_list,
            device_list,
            usb_gui_status,
            usb_test_pattern,
            render_start,
            render_stop,
            render_release,
            render_state,
            usb_retry_now,
            render_cancel,
            list_themes,
            link_state,
            assets_dir,
            import_panel,
            theme_load,
            theme_save,
            theme_import_image,
            theme_image_bytes,
            theme_clear_image,
            theme_open_dir,
            theme_export,
            online_list,
            online_save,
            online_delete,
            online_dir,
            online_open_dir,
            peripherals_state,
            peripherals_discover,
            peripherals_refresh,
            peripherals_rename,
            peripherals_dir,
            peripherals_open_dir,
            local_api_status,
            local_api_repair,
            hide_to_tray,
            last_material::last_material_get,
            last_material::last_material_set
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| match event {
            // 退出：停管线，释放设备
            tauri::RunEvent::ExitRequested { .. } => {
                fps::shutdown();
                pipeline::shutdown(app);
            }
            tauri::RunEvent::Exit => {
                fps::shutdown();
                pipeline::shutdown(app);
            }
            // 主窗口销毁即释放（面板窗口还在时应用不退出，等不到 ExitRequested）
            tauri::RunEvent::WindowEvent {
                label,
                event: tauri::WindowEvent::Destroyed,
                ..
            } if label == "main" => {
                fps::shutdown();
                logging::info("主窗口已销毁：发退出帧并释放设备");
                pipeline::release(1500);
                // 关键：离屏面板窗口若还开着，Tauri 认为「还有窗口」→ 不发 ExitRequested →
                // 进程挂着退不掉（用户以为已关闭）。这里把它一并关掉，让应用真正退出。
                if let Some(w) = app.get_webview_window("panel") {
                    let _ = w.close();
                    logging::info("主窗口销毁：一并关闭离屏面板窗口");
                }
            }
            _ => {}
        });
}
