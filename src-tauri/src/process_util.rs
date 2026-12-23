//! 共享 Windows 进程快照工具（RAII 句柄管理）。

use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    },
};

struct ToolHelpSnapshot(HANDLE);

impl Drop for ToolHelpSnapshot {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            // SAFETY: 句柄由本结构独占拥有，且已确认有效。
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// 进程快照中的单条记录（仅含 PID、父 PID 与 EXE 文件名）。
#[derive(Debug, Clone)]
pub struct ProcessEntry {
    pub pid: u32,
    pub parent_pid: u32,
    pub exe: String,
}

/// 枚举当前系统进程快照。快照创建失败或遍历未正常结束时返回 `None`。
pub fn snapshot_processes() -> Option<Vec<ProcessEntry>> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE || raw.is_null() {
        return None;
    }
    let snap = ToolHelpSnapshot(raw);
    let mut row = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut ok = unsafe { Process32FirstW(snap.0, &mut row) };
    let mut entries = Vec::new();
    while ok != 0 {
        let len = row
            .szExeFile
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(row.szExeFile.len());
        entries.push(ProcessEntry {
            pid: row.th32ProcessID,
            parent_pid: row.th32ParentProcessID,
            exe: String::from_utf16_lossy(&row.szExeFile[..len]),
        });
        ok = unsafe { Process32NextW(snap.0, &mut row) };
    }
    // 必须在 Drop（CloseHandle）之前读取 GetLastError，避免被覆盖。
    let complete = unsafe { GetLastError() } == ERROR_NO_MORE_FILES;
    drop(snap);
    complete.then_some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_includes_current_process() {
        let me = std::process::id();
        let list = snapshot_processes().expect("process snapshot should succeed");
        assert!(
            list.iter().any(|p| p.pid == me),
            "snapshot must contain current process pid {me}"
        );
    }
}
