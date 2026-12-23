//! Official standalone PresentMon CLI. Only `install()` accesses the network.
//!
//! Sources checked 2026-12-14:
//! https://api.github.com/repos/GameTechDev/PresentMon/releases/tags/v2.6.1
//! https://github.com/GameTechDev/PresentMon/blob/v2.6.1/README-ConsoleApplication.md
//! https://github.com/GameTechDev/PresentMon/blob/v2.6.1/PresentMon/MainThread.cpp
//! https://github.com/GameTechDev/PresentMon/blob/v2.6.1/PresentMon/CsvOutput.cpp
//! https://learn.microsoft.com/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow
//!
//! Admin mode: when the main app is already elevated, PresentMon inherits the
//! token and streams stdout like regular mode. Otherwise one UAC elevation
//! launches this exe with `--fps-admin-helper <out> <stop> <parent_pid> <pm>`,
//! which runs PresentMon continuously and appends its stdout to a temp file.
//! The helper exits when the stop file appears or the parent process exits;
//! the parent waits for it instead of terminating across integrity levels.
//! Stop immediately suppresses callbacks, and a pending secure-desktop UAC
//! dialog can only be dismissed by the user.
//! Regular mode streams stdout and posts WM_QUIT only to its own PID's hidden
//! message window, with a private kill-on-close job as a last-resort safeguard.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const VERSION: &str = "2.6.1";
pub const SOURCE_URL: &str =
    "https://github.com/GameTechDev/PresentMon/releases/download/v2.6.1/PresentMon-2.6.1-x64.exe";
// Both the official API digest and SHA-256 of the 980320-byte asset matched.
pub const SHA256: &str = "809c339627136cb618b1c702a330045614d90bed42a9a4c74f0d817d8142845a";
const EXE_NAME: &str = "PresentMon-2.6.1-x64.exe";
const EXE_BYTES: u64 = 980_320;
const LICENSE_NAME: &str = "PresentMon-LICENSE.txt";
const LICENSE: &str = r#"PresentMon 2.6.1
Source: https://github.com/GameTechDev/PresentMon/tree/v2.6.1
License: https://github.com/GameTechDev/PresentMon/blob/v2.6.1/LICENSE.txt

Copyright (C) 2017-2024 Intel Corporation
Copyright (c) 2025 NVIDIA CORPORATION & AFFILIATES. All rights reserved.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom
the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included
in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES
OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE
OR OTHER DEALINGS IN THE SOFTWARE.
"#;
const POLL: Duration = Duration::from_millis(25);
static INSTALL_LOCK: Mutex<()> = Mutex::new(());
static SERIAL: AtomicU64 = AtomicU64::new(0);

fn unique_name() -> String {
    format!(
        "jiadian-fps-{}-{:x}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}

/// 只清理本程序命名的诊断 / 采集会话，不碰其它软件的 ETW 会话。
fn own_session_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("jiadian-fps-")
        || lower.starts_with("jiadian-diag-")
        || lower.starts_with("jd-diag-")
}

/// 清理上次异常退出 / 诊断遗留的 ETW 会话。
///
/// 这些会话没有消费者时会占着缓冲区并造成全机事件丢失，进而让新的
/// PresentMon 会话收不到帧。只在启动和退出时清理本程序前缀的会话。
#[cfg(windows)]
pub fn cleanup_stale_sessions() -> usize {
    // 直接声明 advapi32 的两个导出，避免为一个诊断清理功能引入 windows-sys 的 ETW 特性。
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn QueryAllTracesW(properties: *mut *mut u8, count: u32, out: *mut u32) -> u32;
        fn ControlTraceW(trace: u64, name: *const u16, props: *mut u8, control: u32) -> u32;
    }
    const BUF: usize = 4096;
    const MAX: usize = 128;
    const LOGGER_NAME_OFFSET: usize = 116;
    const CONTROL_STOP: u32 = 1;
    #[repr(align(8))]
    struct Aligned([u8; BUF]);
    let mut bufs: Vec<Aligned> = (0..MAX).map(|_| Aligned([0u8; BUF])).collect();
    let mut ptrs: Vec<*mut u8> = Vec::with_capacity(MAX);
    for buf in bufs.iter_mut() {
        let p = buf.0.as_mut_ptr();
        unsafe {
            // WNODE_HEADER.BufferSize 位于结构开头（u32）。
            std::ptr::write_unaligned(p as *mut u32, BUF as u32);
        }
        ptrs.push(p);
    }
    let mut count = 0u32;
    let rc = unsafe { QueryAllTracesW(ptrs.as_mut_ptr(), MAX as u32, &mut count) };
    if rc != 0 {
        return 0;
    }
    let mut stopped = 0usize;
    for i in 0..(count as usize).min(MAX) {
        let p = ptrs[i];
        unsafe {
            let off = std::ptr::read_unaligned(p.add(LOGGER_NAME_OFFSET) as *const u32) as usize;
            if off < 8 || off + 4 >= BUF {
                continue;
            }
            let np = p.add(off) as *const u16;
            let mut len = 0usize;
            while len < 512 && *np.add(len) != 0 {
                len += 1;
            }
            let name = String::from_utf16_lossy(std::slice::from_raw_parts(np, len));
            if !own_session_name(&name) {
                continue;
            }
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            std::ptr::write_unaligned(p as *mut u32, BUF as u32);
            let r = ControlTraceW(0, wide.as_ptr(), p, CONTROL_STOP);
            if r == 0 {
                stopped += 1;
            }
        }
    }
    stopped
}

#[cfg(not(windows))]
pub fn cleanup_stale_sessions() -> usize {
    0
}

fn cache_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .ok_or("无法定位 LOCALAPPDATA，未下载安装 PresentMon")?;
    let base = PathBuf::from(base);
    if !base.is_absolute() {
        return Err("LOCALAPPDATA 必须为绝对路径".into());
    }
    Ok(base
        .join("jiadian-monitor")
        .join("presentmon")
        .join(VERSION))
}

/// Fast UI probe only. Every execution still verifies the entire SHA-256.
pub fn installed() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
        && cache_dir().ok().is_some_and(|d| {
            fs::symlink_metadata(d.join(EXE_NAME))
                .is_ok_and(|m| m.is_file() && m.len() == EXE_BYTES)
                && fs::metadata(d.join(LICENSE_NAME)).is_ok_and(|m| m.is_file() && m.len() > 100)
        })
}

/// Call only from an explicit user install action, on a background worker.
/// Downloads the pinned official CLI, never the MSI/service, with no UAC.
pub fn install() -> Result<String, String> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Err("PresentMon 2.6.1 CLI 仅支持 Windows x64".into());
    }
    let _guard = INSTALL_LOCK.lock().map_err(|_| "PresentMon 安装锁不可用")?;
    let dir = cache_dir()?;
    fs::create_dir_all(&dir).map_err(|e| format!("创建 PresentMon 缓存目录失败，{e}"))?;
    let dst = dir.join(EXE_NAME);
    #[cfg(windows)]
    if let Ok(_verified) = verified_file(&dst) {
        write_license(&dir)?;
        return Ok(dst.to_string_lossy().into_owned());
    }
    // 与 LibreHardwareService 共用同一条下载链路：官方源 + 加速站、换源重试、
    // 流式进度与 sha256 校验。区别只在这里固定 PresentMon 的地址、哈希与字节数。
    crate::lhws_install::fetch_pinned(&dst, SOURCE_URL, SHA256, Some(EXE_BYTES))?;
    #[cfg(windows)]
    {
        let _verified = verified_file(&dst)?;
    }
    write_license(&dir)?;
    Ok(dst.to_string_lossy().into_owned())
}

fn write_license(dir: &Path) -> Result<(), String> {
    fs::write(dir.join(LICENSE_NAME), LICENSE).map_err(|e| format!("保存 PresentMon 许可失败，{e}"))
}

struct RemoveFile(PathBuf);
impl Drop for RemoveFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Synchronous worker. Captures all PIDs. The caller handles foreground/PID
/// filtering and must not run this on the UI thread. Never downloads anything.
pub fn run(admin: bool, stop: impl Fn() -> bool, on_line: impl FnMut(&str)) -> Result<(), String> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        if stop() {
            return Ok(());
        }
        let path = cache_dir()?.join(EXE_NAME);
        // Keep the read-only, non-write/non-delete-shared handle alive until
        // the child exits, closing the hash-to-execution replacement window.
        let _verified = verified_file(&path)?;
        if !path.with_file_name(LICENSE_NAME).is_file() {
            return Err("PresentMon 许可文件缺失，请点击安装修复".into());
        }
        if stop() {
            return Ok(());
        }
        // 主程序已提权时，PresentMon 直接继承管理员令牌，走连续 stdout 管道即可；
        // 只有主程序未提权而用户勾选管理员采集时，才走一次 UAC 的辅助进程（持续运行，停止即退出）。
        if admin && !is_elevated() {
            return win::run_admin(&path, &stop, on_line);
        }
        win::run_regular(&path, &stop, on_line)
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = (admin, stop, on_line);
        Err("FPS 采集仅支持 Windows x64".into())
    }
}

/// 当前进程是否已经以管理员（高完整性）身份运行。
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Security::{
            GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut elev: TOKEN_ELEVATION = std::mem::zeroed();
            let mut len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                (&raw mut elev).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            ) != 0;
            CloseHandle(token);
            ok && elev.TokenIsElevated != 0
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 管理员采集辅助进程：由提权后的本程序以 `--fps-admin-helper` 启动，
/// 持续运行 PresentMon（带管理员令牌）并把 stdout 逐行写入输出文件；
/// 父进程写入停止文件或父进程退出时结束 PresentMon 并退出。
pub fn run_admin_helper(
    path: &Path,
    out: &Path,
    stop_file: &Path,
    parent_pid: u32,
) -> Result<(), String> {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        use std::io::Write;
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };
        let _verified = verified_file(path)?;
        if !path.with_file_name(LICENSE_NAME).is_file() {
            return Err("PresentMon 许可文件缺失，请点击安装修复".into());
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(out)
            .map_err(|e| format!("打开管理员采集输出失败，{e}"))?;
        let parent = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, parent_pid) };
        let should_stop = || {
            if stop_file.exists() {
                return true;
            }
            !parent.is_null() && unsafe { WaitForSingleObject(parent, 0) == WAIT_OBJECT_0 }
        };
        let result = win::run_regular(path, &should_stop, |line| {
            let _ = file.write_all(line.as_bytes());
            let _ = file.write_all(b"\n");
            let _ = file.flush();
        });
        if !parent.is_null() {
            unsafe { CloseHandle(parent) };
        }
        result
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = (path, out, stop_file, parent_pid);
        Err("FPS 采集仅支持 Windows x64".into())
    }
}

#[cfg(windows)]
fn verified_file(path: &Path) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == EXE_BYTES) {
        return Err("PresentMon 未安装或大小异常，请点击安装修复".into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|e| format!("锁定 PresentMon 校验文件失败，{e}"))?;
    if sha256(&mut file)? != SHA256 {
        return Err("PresentMon SHA-256 校验失败，已阻止启动，请点击安装修复".into());
    }
    Ok(file)
}

#[cfg(windows)]
fn sha256(reader: &mut impl Read) -> Result<String, String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Security::Cryptography::*;
    struct Hash {
        alg: BCRYPT_ALG_HANDLE,
        hash: BCRYPT_HASH_HANDLE,
    }
    impl Drop for Hash {
        fn drop(&mut self) {
            unsafe {
                if !self.hash.is_null() {
                    BCryptDestroyHash(self.hash);
                }
                if !self.alg.is_null() {
                    BCryptCloseAlgorithmProvider(self.alg, 0);
                }
            }
        }
    }
    let mut state = Hash {
        alg: null_mut(),
        hash: null_mut(),
    };
    unsafe {
        if BCryptOpenAlgorithmProvider(&mut state.alg, BCRYPT_SHA256_ALGORITHM, null(), 0) < 0 {
            return Err("BCrypt SHA-256 初始化失败".into());
        }
        if BCryptCreateHash(state.alg, &mut state.hash, null_mut(), 0, null(), 0, 0) < 0 {
            return Err("BCrypt SHA-256 创建失败".into());
        }
        let mut buffer = [0u8; 32768];
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|e| format!("读取哈希内容失败，{e}"))?;
            if n == 0 {
                break;
            }
            if BCryptHashData(state.hash, buffer.as_ptr(), n as u32, 0) < 0 {
                return Err("BCrypt SHA-256 计算失败".into());
            }
        }
        let mut digest = [0u8; 32];
        if BCryptFinishHash(state.hash, digest.as_mut_ptr(), 32, 0) < 0 {
            return Err("BCrypt SHA-256 完成失败".into());
        }
        Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
    }
}

fn capture_args(session: &str) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let mut args: Vec<OsString> = crate::fps_csv::CSV_ARGS
        .iter()
        .map(OsString::from)
        .collect();
    args.extend([
        "--no_console_stats".into(),
        "--session_name".into(),
        session.into(),
        "--output_stdout".into(),
    ]);
    args
}

// Both regular stdout and the UTF-8 BOM file use this bounded byte framer.
// A partial UTF-8 code point is retained until its line is complete.
#[derive(Default)]
struct Lines {
    pending: Vec<u8>,
}
impl Lines {
    fn feed(&mut self, bytes: &[u8], callback: &mut impl FnMut(&str)) -> Result<(), String> {
        self.pending.extend_from_slice(bytes);
        let mut begin = 0;
        for (i, byte) in self.pending.iter().enumerate() {
            if *byte == b'\n' {
                let text = String::from_utf8_lossy(&self.pending[begin..i]);
                let text = text.trim_end_matches('\r').trim_start_matches('\u{feff}');
                if !text.is_empty() {
                    callback(text);
                }
                begin = i + 1;
            }
        }
        self.pending.drain(..begin);
        if self.pending.len() > 1024 * 1024 {
            return Err("PresentMon CSV 行超过 1 MiB，已停止采集".into());
        }
        Ok(())
    }
    fn finish(&mut self, callback: &mut impl FnMut(&str)) {
        if !self.pending.is_empty() {
            let text = String::from_utf8_lossy(&self.pending);
            let text = text.trim_end_matches('\r').trim_start_matches('\u{feff}');
            if !text.is_empty() {
                callback(text);
            }
            self.pending.clear();
        }
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod win {
    use super::*;
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, GetExitCodeProcess, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }
    fn error(context: &str) -> String {
        format!("{context}，{}", io::Error::last_os_error())
    }

    // Only our own Command child is assigned. Never enumerate or terminate
    // arbitrary PresentMon instances, and never stop another ETW session.
    struct RegularChild {
        child: Child,
        _job: Handle,
    }
    impl Drop for RegularChild {
        fn drop(&mut self) {
            if !matches!(self.child.try_wait(), Ok(Some(_))) {
                post_quit(self.child.id());
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(2) {
                    if matches!(self.child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(POLL);
                }
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }
    fn post_quit(pid: u32) {
        // PresentMon creates a message-only window called PresentMonWnd.
        // Verify the PID on every match before sending its graceful WM_QUIT.
        let class = wide(OsStr::new("PresentMon"));
        let title = wide(OsStr::new("PresentMonWnd"));
        let mut after = null_mut();
        loop {
            let hwnd =
                unsafe { FindWindowExW(HWND_MESSAGE, after, class.as_ptr(), title.as_ptr()) };
            if hwnd.is_null() {
                break;
            }
            let mut owner = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner);
            }
            if owner == pid {
                unsafe {
                    PostMessageW(hwnd, WM_QUIT, 0, 0);
                }
            }
            after = hwnd;
        }
    }
    fn job() -> Result<Handle, String> {
        let handle = Handle(unsafe { CreateJobObjectW(null(), null()) });
        if handle.0.is_null() {
            return Err(error("创建 PresentMon 专用作业失败"));
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                handle.0,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as _,
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(error("配置 PresentMon 作业失败"));
        }
        Ok(handle)
    }
    pub(super) fn run_regular(
        path: &Path,
        stop: &impl Fn() -> bool,
        mut on_line: impl FnMut(&str),
    ) -> Result<(), String> {
        let session = unique_name();
        let job = job()?;
        let child = Command::new(path)
            .args(capture_args(&session))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动 PresentMon 失败，{e}"))?;
        let mut owned = RegularChild { child, _job: job };
        if unsafe { AssignProcessToJobObject(owned._job.0, owned.child.as_raw_handle() as _) } == 0
        {
            return Err(error("将 PresentMon 加入专用作业失败"));
        }
        let mut stdout = owned
            .child
            .stdout
            .take()
            .ok_or("PresentMon stdout 不可用")?;
        let mut stderr = owned
            .child
            .stderr
            .take()
            .ok_or("PresentMon stderr 不可用")?;
        let mut lines = Lines::default();
        let mut errors = String::new();
        loop {
            if stop() {
                return Ok(());
            }
            drain_pipe(&mut stdout, &mut lines, &mut |line| {
                if !stop() {
                    on_line(line);
                }
            })?;
            let mut errlines = Lines::default();
            drain_pipe(&mut stderr, &mut errlines, &mut |line| {
                if errors.len() < 8192 {
                    errors.push_str(line);
                    errors.push('\n');
                }
            })?;
            errlines.finish(&mut |line| {
                if errors.len() < 8192 {
                    errors.push_str(line);
                }
            });
            if let Some(status) = owned
                .child
                .try_wait()
                .map_err(|e| format!("查询 PresentMon 状态失败，{e}"))?
            {
                drain_pipe(&mut stdout, &mut lines, &mut |line| {
                    if !stop() {
                        on_line(line);
                    }
                })?;
                lines.finish(&mut |line| {
                    if !stop() {
                        on_line(line);
                    }
                });
                drain_pipe(&mut stderr, &mut Lines::default(), &mut |line| {
                    if errors.len() < 8192 {
                        errors.push_str(line);
                    }
                })?;
                if status.success() {
                    return Ok(());
                }
                return Err(format!(
                    "PresentMon 退出 ({status})。普通权限可能缺少 ETW 权限，请显式选择管理员采集。{errors}"
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    // Peek first, then read only available bytes. This avoids a blocking reader
    // thread that would prevent stop/join when a game isn't producing frames.
    fn drain_pipe<R: Read + AsRawHandle>(
        pipe: &mut R,
        lines: &mut Lines,
        callback: &mut impl FnMut(&str),
    ) -> Result<(), String> {
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let mut buffer = [0u8; 16384];
        // Bound a single drain pass so an always-busy producer cannot starve stop.
        for _ in 0..16 {
            let mut available = 0;
            if unsafe {
                PeekNamedPipe(
                    pipe.as_raw_handle() as _,
                    null_mut(),
                    0,
                    null_mut(),
                    &mut available,
                    null_mut(),
                )
            } == 0
            {
                let code = unsafe { GetLastError() };
                if code == 109 || code == 232 {
                    return Ok(());
                } // broken/no-data pipe
                return Err(error("读取 PresentMon 管道失败"));
            }
            if available == 0 {
                break;
            }
            let length = buffer.len().min(available as usize);
            let n = pipe
                .read(&mut buffer[..length])
                .map_err(|e| format!("读取 PresentMon 输出失败，{e}"))?;
            if n == 0 {
                break;
            }
            lines.feed(&buffer[..n], callback)?;
        }
        Ok(())
    }

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }
    // Correct Windows C runtime escaping, including trailing backslashes and
    // quotes. There is no cmd.exe/PowerShell invocation or string interpolation.
    fn quote(value: &OsStr) -> Vec<u16> {
        let mut out = vec![b'"' as u16];
        let mut slashes = 0;
        for c in value.encode_wide() {
            if c == b'\\' as u16 {
                slashes += 1;
                continue;
            }
            if c == b'"' as u16 {
                out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
            } else {
                out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
            }
            slashes = 0;
            out.push(c);
        }
        out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
        out.push(b'"' as u16);
        out
    }
    fn parameters(args: &[OsString]) -> Vec<u16> {
        let mut out = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            if i != 0 {
                out.push(b' ' as u16);
            }
            out.extend(quote(arg));
        }
        out.push(0);
        out
    }

    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    windows_sys::Win32::System::Com::CoUninitialize();
                }
            }
        }
    }
    fn elevate(path: &Path, args: &[OsString]) -> Result<Handle, String> {
        use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        use windows_sys::Win32::UI::Shell::*;
        let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        // RPC_E_CHANGED_MODE means this caller already has a different COM
        // apartment, which ShellExecuteEx supports. Do not uninitialize it.
        if hr < 0 && hr != 0x80010106u32 as i32 {
            return Err(format!("初始化 UAC COM 失败，{hr:#x}"));
        }
        let _apartment = Apartment(hr >= 0);
        let verb = wide(OsStr::new("runas"));
        let exe = wide(path.as_os_str());
        let params = parameters(args);
        let directory = wide(path.parent().ok_or("PresentMon 目录缺失")?.as_os_str());
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of_val(&info) as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        info.lpVerb = verb.as_ptr();
        info.lpFile = exe.as_ptr();
        info.lpParameters = params.as_ptr();
        info.lpDirectory = directory.as_ptr();
        info.nShow = SW_HIDE;
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            let code = unsafe { GetLastError() };
            if code == 1223 {
                return Err("已取消 PresentMon 管理员授权".into());
            }
            return Err(format!("PresentMon 管理员启动失败，Windows 错误 {code}"));
        }
        if info.hProcess.is_null() {
            return Err("UAC 未返回 PresentMon 进程句柄".into());
        }
        Ok(Handle(info.hProcess))
    }

    struct ElevatedChild(Handle);
    impl Drop for ElevatedChild {
        fn drop(&mut self) {
            // 跨完整性级别不能 TerminateProcess；父进程已写停止文件，这里只等辅助进程正常收尾。
            unsafe {
                WaitForSingleObject(self.0.0, 3000);
            }
        }
    }

    /// 非提权主程序：通过一次 UAC 启动自身辅助进程持续采集；停止文件/父进程退出时收尾。
    pub(super) fn run_admin(
        path: &Path,
        stop: &impl Fn() -> bool,
        mut on_line: impl FnMut(&str),
    ) -> Result<(), String> {
        use std::ffi::OsString;
        let session = unique_name();
        let dir = path.parent().ok_or("PresentMon 缓存目录缺失")?;
        let output = RemoveFile(dir.join(format!("{session}.csv")));
        let stop_file = RemoveFile(dir.join(format!("{session}.stop")));
        // Pre-create under the normal user's identity so an alternate admin
        // account's output remains readable/removable by this application.
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output.0)
            .map_err(|e| format!("创建管理员采集文件失败，{e}"))?;
        let _ = std::fs::remove_file(&stop_file.0);
        if stop() {
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| format!("定位主程序失败，{e}"))?;
        let args: Vec<OsString> = vec![
            "--fps-admin-helper".into(),
            output.0.as_os_str().to_owned(),
            stop_file.0.as_os_str().to_owned(),
            std::process::id().to_string().into(),
            path.as_os_str().to_owned(),
        ];
        let process = ElevatedChild(elevate(&exe, &args)?);
        let mut input = File::open(&output.0).map_err(|e| format!("打开采集结果失败，{e}"))?;
        let mut lines = Lines::default();
        let mut buffer = [0u8; 16384];
        let mut stopping = false;
        let signal_stop = || {
            let _ = std::fs::write(&stop_file.0, b"stop");
        };
        loop {
            stopping |= stop();
            if stopping {
                signal_stop();
                unsafe { WaitForSingleObject(process.0.0, 3000) };
                return Ok(());
            }
            for _ in 0..16 {
                if stop() {
                    stopping = true;
                    break;
                }
                let n = input
                    .read(&mut buffer)
                    .map_err(|e| format!("读取管理员采集结果失败，{e}"))?;
                if n == 0 {
                    break;
                }
                lines.feed(&buffer[..n], &mut |line| {
                    if !stop() {
                        on_line(line);
                    }
                })?;
            }
            match unsafe { WaitForSingleObject(process.0.0, POLL.as_millis() as u32) } {
                WAIT_TIMEOUT => continue,
                WAIT_OBJECT_0 => break,
                _ => return Err(error("等待管理员采集进程失败")),
            }
        }
        if stopping || stop() {
            signal_stop();
            return Ok(());
        }
        // 辅助进程意外退出：读完剩余输出，报告错误码。
        loop {
            let n = input
                .read(&mut buffer)
                .map_err(|e| format!("读取最终采集结果失败，{e}"))?;
            if n == 0 {
                break;
            }
            lines.feed(&buffer[..n], &mut |line| {
                if !stop() {
                    on_line(line);
                }
            })?;
        }
        lines.finish(&mut |line| {
            if !stop() {
                on_line(line);
            }
        });
        let mut code = 0;
        if unsafe { GetExitCodeProcess(process.0.0, &mut code) } == 0 {
            return Err(error("获取管理员采集进程退出状态失败"));
        }
        if code != 0 {
            return Err(format!(
                "管理员采集辅助进程退出，错误码 {code}。请检查 ETW 权限和安全软件设置"
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn quoting_preserves_paths_quotes_and_backslashes() {
            for (source, expected) in [
                ("", "\"\""),
                ("simple", "\"simple\""),
                ("C:\\路径 with spaces\\", "\"C:\\路径 with spaces\\\\\""),
                ("a\"b", "\"a\\\"b\""),
            ] {
                assert_eq!(
                    String::from_utf16(&quote(OsStr::new(source))).unwrap(),
                    expected
                );
            }
            assert_eq!(
                *parameters(&["--units".into(), "auto".into()]).last().unwrap(),
                0
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    #[ignore = "requires a verified official CLI path in JIADIAN_TEST_PRESENTMON and an active desktop"]
    fn live_stdout_roundtrip() {
        use std::time::Instant;
        let path = PathBuf::from(std::env::var_os("JIADIAN_TEST_PRESENTMON").expect("missing test CLI"));
        let _verified = verified_file(&path).unwrap();
        let mut collector = crate::fps_csv::Collector::default();
        let mut header = 0;
        let mut rows = 0;
        let mut valid = 0;
        let mut pid = 0;
        let started = Instant::now();
        win::run_regular(&path, &|| started.elapsed() > Duration::from_secs(4), |line| {
            let now = Instant::now();
            if line.contains("Application,ProcessID,SwapChainAddress") {
                header = line.split(',').count();
                collector.push(line, 0, now);
                return;
            }
            let Some(row_pid) = line.split(',').nth(1).and_then(|s| s.trim().parse::<u32>().ok()) else { return };
            rows += 1;
            // No foreground changes or application names in the test log. Select a live PID
            // with a valid interval, then feed only that PID through the normal collector.
            if pid == 0 || pid == row_pid {
                collector.push(line, row_pid, now);
                if collector.values(row_pid, now)["presentedFps"].as_f64().is_some_and(|v| v > 0.0) {
                    pid = row_pid;
                    valid += 1;
                }
            }
        }).unwrap();
        eprintln!("columns={header} rows={rows} valid_samples={valid} elapsed={:?}",started.elapsed());
        assert_eq!(header, 40);
        assert!(rows > 0 && valid > 0);
        assert!(started.elapsed() < Duration::from_secs(7));
    }

    #[test]
    #[ignore = "manual: downloads the pinned official PresentMon once"]
    fn manual_install_reports_real_error() {
        match install() {
            Ok(path) => println!("installed: {path}"),
            Err(e) => panic!("install failed: {e}"),
        }
        assert!(installed());
    }

    #[test]
    fn official_pin_is_complete_and_fixed() {
        assert_eq!(SHA256.len(), 64);
        assert!(SHA256.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(
            SOURCE_URL
                .starts_with("https://github.com/GameTechDev/PresentMon/releases/download/v2.6.1/")
        );
        assert!(SOURCE_URL.ends_with(EXE_NAME));
    }
    #[test]
    fn arguments_capture_all_pids_and_never_restart_or_replace_sessions() {
        let args = capture_args("unique-test-session");
        for forbidden in [
            "--process_id",
            "--process_name",
            "--restart_as_admin",
            "--stop_existing_session",
            "--terminate_existing_session",
            "--timed",
            "--terminate_after_timed",
        ] {
            assert!(!args.iter().any(|a| a == forbidden));
        }
        assert_eq!(args.iter().filter(|a| *a == "--session_name").count(), 1);
        assert_eq!(
            args.iter().filter(|a| *a == "--no_console_stats").count(),
            1
        );
        assert!(args.iter().any(|a| a == "--output_stdout"));
    }
    #[test]
    fn lines_preserve_split_utf8_bom_crlf_and_final_fragment() {
        let bytes = "\u{feff}Application,ProcessID\r\n游戏.exe,123\r\nlast".as_bytes();
        let mut lines = Lines::default();
        let mut actual = Vec::new();
        for byte in bytes {
            lines
                .feed(&[*byte], &mut |s| actual.push(s.to_owned()))
                .unwrap();
        }
        lines.finish(&mut |s| actual.push(s.to_owned()));
        assert_eq!(actual, ["Application,ProcessID", "游戏.exe,123", "last"]);
    }
    #[test]
    fn malformed_unbounded_line_is_rejected() {
        assert!(
            Lines::default()
                .feed(&vec![b'x'; 1024 * 1024 + 1], &mut |_| {})
                .is_err()
        );
    }
    #[test]
    fn session_names_are_unique() {
        assert_ne!(unique_name(), unique_name());
    }
    #[test]
    fn stale_cleanup_only_targets_own_prefixes() {
        assert!(own_session_name("jiadian-fps-123-abc-0"));
        assert!(own_session_name("jiadian-diag-x"));
        assert!(own_session_name("JD-DIAG-pipe2"));
        assert!(!own_session_name("PresentMon"));
        assert!(!own_session_name("NT Kernel Logger"));
        assert!(!own_session_name("Eventlog-Security"));
    }
    #[cfg(windows)]
    #[test]
    fn bcrypt_matches_standard_sha256_vectors_and_propagates_read_errors() {
        assert_eq!(
            sha256(&mut &b"abc"[..]).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256(&mut &b""[..]).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        struct Fails;
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("test"))
            }
        }
        assert!(sha256(&mut Fails).is_err());
    }
}
