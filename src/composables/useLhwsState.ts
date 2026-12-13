// 数据源（LibreHardwareService）状态：**单例**。
//
// 为什么必须是单例：首页的「数据源自检」弹窗和设置页「性能与数据源」卡片是两套界面，
// 但指向同一个后台状态。以前两边各存一份 `ref`，在弹窗里点「一键安装 / 重新启动」后，
// 只有弹窗那份更新，设置页卡片仍显示旧的「未安装 / 已停止」，要手动重进页面才刷新。
// 现在统一走这里：谁改了状态都写同一个 ref，两边自动同步。
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";

export interface LhwsState {
  version: string;
  installed: boolean;
  running: boolean;
  /** SCM 里的真实服务状态：notInstalled / stopped / startPending / running / stopPending / paused / unknown */
  serviceState: string;
  /** 共享内存是否存在（= 真在发布数据） */
  publishing: boolean;
  /** 合并态，界面直接显示：notInstalled / stopped / starting / running / unknown */
  status: string;
  /** 上面的中文文案 */
  statusText: string;
  source: string;
  license: string;
  licenseUrl: string;
  msi: string | null;
}

/** 当前状态（首页弹窗与设置页卡片共用）。 */
export const lhwsState = ref<LhwsState | null>(null);

let revision = 0;
let pendingRead: Promise<LhwsState> | undefined;
async function request(command: string): Promise<LhwsState> {
  const reading = command === 'lhws_state';
  if (!reading) pendingRead = undefined;
  const ticket = reading ? revision : ++revision;
  const s = await invoke<LhwsState>(command);
  if (!s || typeof s.installed !== 'boolean' || typeof s.running !== 'boolean' ||
      !['running', 'stopped', 'notInstalled', 'starting', 'unknown'].includes(s.status) ||
      typeof s.statusText !== 'string' || !s.statusText.trim()) {
    throw new Error('服务状态格式异常，请重新检测');
  }
  if (ticket === revision) {
    if (!reading) {
      // 操作期间发起的检测也可能迟到，不能覆盖已完成的操作。
      revision++;
      pendingRead = undefined;
    }
    lhwsState.value = s;
  }
  return s;
}

/** 读一次真实状态并同步给所有界面。 */
export async function fetchLhwsState(): Promise<LhwsState> {
  if (pendingRead) return pendingRead;
  const read = request("lhws_state");
  pendingRead = read;
  try {
    return await read;
  } finally {
    if (pendingRead === read) pendingRead = undefined;
  }
}

/** 一键安装（含下载 / 校验 / 提权安装），完成后同步状态。 */
export async function installLhwsState(): Promise<LhwsState> {
  return request("lhws_install");
}

/** 重新启动服务（停 → 起 → 等数据就绪），完成后同步状态。 */
export async function restartLhwsState(): Promise<LhwsState> {
  return request("lhws_restart");
}

/** 卸载服务，完成后同步状态。 */
export async function uninstallLhwsState(): Promise<LhwsState> {
  return request("lhws_uninstall");
}
