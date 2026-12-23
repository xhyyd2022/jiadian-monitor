// 本地素材主题列表与 assets 目录的共享状态（App.vue 与 MaterialsPage.vue 共用）。
// 统一维护单例 ref，避免两个页面各自缓存一份主题列表和重复调用 `list_themes` / `assets_dir`。
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { withTimeout } from "../renderSession";

export interface ThemeVariant {
  /** 归类标签：`v1p`（320×170）/ `v2`（320×240）/ `any` */
  tag: string;
  /** 相对 `assets/` 的页面路径，如 `玻璃拟态/v2/index.html` */
  page: string;
  width: number | null;
  height: number | null;
  advanced: boolean;
  fps: boolean;
  activity: boolean;
}

export interface Theme {
  /** 主题名 = `assets/` 下的文件夹名（可中文） */
  name: string;
  /** 默认页面（后端给的第一个变体） */
  page: string;
  /** 各尺寸变体 */
  variants: ThemeVariant[];
  /** 任一变体使用进阶数据（原始传感器） */
  advanced: boolean;
  /** 任一变体申请 FPS 扩展 */
  fps: boolean;
  /** 任一变体读取程序检测状态 */
  activity: boolean;
}

export const themes = ref<Theme[]>([]);
export const themesLoaded = ref(false);
export const assetsDir = ref("");

let themesRevision = 0;
let assetsDirPromise: Promise<string> | null = null;

/** 读取 `assets/` 下的主题清单（15s 超时保护；并发调用以最后一次为准）。
 * 失败时抛错并保留既有列表，由调用方决定提示文案或回退策略。 */
export async function loadThemes(): Promise<Theme[]> {
  const ticket = ++themesRevision;
  try {
    const next = await withTimeout(invoke<Theme[]>("list_themes"), 15000, "读取主题");
    if (ticket === themesRevision) {
      themes.value = next;
    }
    return next;
  } finally {
    if (ticket === themesRevision) {
      themesLoaded.value = true;
    }
  }
}

/** 读取 `assets/` 目录路径（3s 超时保护；并发调用复用同一次 IPC）。 */
export async function loadAssetsDir(): Promise<string> {
  if (assetsDirPromise) return assetsDirPromise;
  assetsDirPromise = withTimeout(invoke<string | null>("assets_dir"), 3000, "素材目录")
    .then((dir) => {
      assetsDir.value = dir ?? "";
      return assetsDir.value;
    })
    .catch(() => {
      assetsDir.value = "";
      return "";
    })
    .finally(() => {
      assetsDirPromise = null;
    });
  return assetsDirPromise;
}

export function useThemes() {
  return {
    themes,
    themesLoaded,
    assetsDir,
    loadThemes,
    loadAssetsDir,
  };
}
