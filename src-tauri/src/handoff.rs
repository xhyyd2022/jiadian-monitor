//! 本地 HTTP API 客户端：`/usb/status` 与 `/usb/handoff/*`（GUI 在 `127.0.0.1:8765`）。
//!
//! 移交（handoff）让 GUI 暂时让出 USB，本 app 因此可与 GUI 共存。
//! 租约由调用方申请：管线固定申请 **120s**（`handoff_start(..., 120)`），
//! 每 ~20s keepalive；退出前必须 `finish`。
//!
//! **「连不上」不等于「没运行」**：GUl 进程还在、但它自己的 8765 服务没起来
//! （端口被 Hyper-V/WSL 保留段临时占用时就是这样）也会连接失败。把两者混为一谈
//! 会让我们误判「GUI 未运行 → 直接接管」，然后撞 `CreateFileW` WinError 5。
//! 所以对外只暴露 [`probe()`]：运行中 / 明确未运行 / 接口不可达，三种分开。

use serde_json::{json, Value};
use std::io::ErrorKind;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

const BASE: &str = "http://127.0.0.1:8765";

/// 单次请求超时。**必须设**：ureq 默认不设全局超时，GUI 卡死/无响应时
/// `probe()` / `handoff_*` 会一直阻塞 —— 而 `UsbLink::open` 是**持着 OPEN_LOCK** 调它们的，
/// 一旦挂住，设备操作（切设备 / 读信息 / 下发）全部跟着卡死。本地回环 4s 足够。
const TIMEOUT: Duration = Duration::from_secs(4);

/// 请求失败的**类别**：只有「连接被拒绝」才可能是 GUI 真的没运行；
/// 超时 / 协议错误 / HTTP 错误都说明「状态未知」，绝不能当成没运行。
enum PostError {
    /// 连接被拒绝（连不上端口，可能没进程，也可能进程在但服务没绑定）。
    Refused,
    /// 其它失败（超时、HTTP 状态码、读包/解析失败……）：上位机状态未知。
    Other(String),
}

fn classify(e: ureq::Error) -> PostError {
    match e {
        ureq::Error::Io(io)
            if matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionReset
                    | ErrorKind::NotConnected
            ) =>
        {
            PostError::Refused
        }
        // ureq 对「连接阶段没给出具体原因」时的兜底：同样属于连不上。
        ureq::Error::ConnectionFailed => PostError::Refused,
        other => PostError::Other(other.to_string()),
    }
}

fn post_raw(path: &str, payload: Value) -> Result<Value, PostError> {
    let req = ureq::post(&format!("{BASE}{path}"))
        .config()
        .timeout_global(Some(TIMEOUT))
        .build();
    let resp = req.send_json(payload).map_err(classify)?;
    let text = resp
        .into_body()
        .read_to_string()
        .map_err(|e| PostError::Other(format!("{path} 读响应失败：{e}")))?;
    serde_json::from_str(&text)
        .map_err(|e| PostError::Other(format!("{path} 解析失败：{e}（{text}）")))
}

fn post(path: &str, payload: Value) -> Result<Value, String> {
    post_raw(path, payload).map_err(|e| match e {
        PostError::Refused => format!("{path} 请求失败：连接被拒绝（上位机未运行或服务未就绪）"),
        PostError::Other(m) => m,
    })
}

/// 上位机探测结果。**三分**而不是 bool：
/// - `Running`：接口有响应，GUI 确实在运行（顺带带回设备占用状态）；
/// - `NotRunning`：连接被拒绝 **且** 找不到上位机进程 —— 可以放心直接接管；
/// - `Unreachable`：进程还在但接口不可用，或超时/协议异常 —— 状态未知，**不许抢设备**。
pub enum GuiProbe {
    Running {
        /// `/usb/status` 原始响应（含设备 SN、connected/busy 等）。
        status: Value,
    },
    NotRunning,
    Unreachable(String),
}

/// 上位机主程序 / 它拉起的素材引擎进程名（小写比较）。
///
/// 官方 GUI 是 PyInstaller 打的 `佳点V1PRO控制工具.exe`；下发素材时它还会拉起
/// `usb_send_gif.exe`。任一在跑都说明「上位机还开着」，此时端口连不上只能是服务异常。
fn gui_process_running() -> bool {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut entry) != 0;
        while more {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
            if name.contains("usb_send_gif")
                || (name.contains("v1pro") && name.contains("控制工具"))
            {
                CloseHandle(snap);
                return true;
            }
            more = Process32NextW(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
        false
    }
}

/// 探测上位机：接口优先，连不上再看进程。
pub fn probe() -> GuiProbe {
    match post_raw("/usb/status", json!({})) {
        // 接口能回包 = 进程一定在（哪怕 guiRunning 字段异常）。占用状态从 status 里读。
        Ok(v) => GuiProbe::Running { status: v },
        Err(PostError::Refused) => {
            if gui_process_running() {
                GuiProbe::Unreachable(
                    "上位机进程正在运行，但本地接口 127.0.0.1:8765 无响应".into(),
                )
            } else {
                GuiProbe::NotRunning
            }
        }
        Err(PostError::Other(e)) => {
            GuiProbe::Unreachable(format!("上位机接口异常：{e}"))
        }
    }
}

pub fn status() -> Result<Value, String> {
    post("/usb/status", json!({}))
}

pub fn handoff_start(serial: &str, client_id: &str, ttl_seconds: u32) -> Result<Value, String> {
    post(
        "/usb/handoff/start",
        json!({ "serial": serial, "clientId": client_id, "ttlSeconds": ttl_seconds }),
    )
}

pub fn handoff_keepalive(lease_id: &str, serial: &str) -> Result<Value, String> {
    post(
        "/usb/handoff/keepalive",
        json!({ "leaseId": lease_id, "serial": serial }),
    )
}

pub fn handoff_finish(lease_id: &str, serial: &str) -> Result<Value, String> {
    post(
        "/usb/handoff/finish",
        json!({ "leaseId": lease_id, "serial": serial }),
    )
}
