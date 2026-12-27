<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { Icon } from "@iconify/vue";
import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import { ElMessage } from "element-plus";
import { getVersion } from "@tauri-apps/api/app";
import { useSettings } from "../composables/useSettings";
import AppearanceCard from "./settings/AppearanceCard.vue";
import ActivityCard from "./settings/ActivityCard.vue";
import {
  prog,
  pct,
  indeterminate,
  sizeText,
  speedText,
  attemptText,
  watchProgress,
  unwatchProgress,
} from "../composables/useLhwsProgress";
import {
  lhwsState as lhws,
  fetchLhwsState,
  installLhwsState,
  restartLhwsState,
  uninstallLhwsState,
  type LhwsState,
} from "../composables/useLhwsState";
import { APP_LICENSE, APP_LICENSE_URL, NOTICES_FILE, NOTICES_URL, OSS_GROUPS, OSS_TOTALS } from "../data/third-party";
import { paneIn } from "../motion";

defineProps<{ apiIssue: boolean }>();
const emit = defineEmits<{ "check-api": []; "show-api": [] }>();

/// <details> 原生折叠的“连点保护”：快速连点会「开→关」抵消，看起来像第一次没响应。
/// 350ms 内的重复点击直接取消默认行为，保留第一次点击的结果（仍可用键盘 Enter/Space 操作）。
let lastDetailAt = 0;
function guardDetail(e: MouseEvent): void {
  const now = Date.now();
  if (now - lastDetailAt < 350) {
    e.preventDefault();
    return;
  }
  lastDetailAt = now;
}

function exportStamp(): string {
  const d = new Date();
  const p2 = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${p2(d.getMonth() + 1)}${p2(d.getDate())}-${p2(d.getHours())}${p2(
    d.getMinutes(),
  )}${p2(d.getSeconds())}`;
}

/// 导出全部快照：原始传感器 + 标准指标 + 外设电量，静态写入 .toml / .txt。
const exporting = ref(false);
async function exportSnapshot(): Promise<void> {
  try {
    const path = await save({
      title: "导出全部传感器快照",
      defaultPath: `jiadian-snapshot-${exportStamp()}.toml`,
      filters: [
        { name: "TOML", extensions: ["toml"] },
        { name: "文本", extensions: ["txt"] },
      ],
    });
    if (!path) return;
    exporting.value = true;
    const r = await invoke<{ path: string; bytes: number }>("advanced_export", { path });
    ElMessage.success(`已导出 ${r.bytes} 字节：${r.path}`);
  } catch (e) {
    ElMessage.error(`导出失败：${e}`);
  } finally {
    exporting.value = false;
  }
}

// ---- 设置项（真值在 exe 同级的 settings.ini，见 useSettings.ts）----
const {
  autostart,
  silentStart,
  closeToTray,
  devtools,
  logging,
  logLevel,
  highFps,
  fpsEnabled,
  fpsAdmin,
  hybridCompat,
  settingsError,
  settingsSaving,
  settingsReady,
  loadSettings,
  unitMode,
  unitCapacity,
  unitRate,
  unitTemp,
  unitDuration,
  startupBusy, startupKnown, startupError, loadAutostart, retrySave,
  toggleAutostart,
  openDevtools,
} = useSettings();

const appVersion = ref("");
/// 「关于」页展示的开源组件数量（不含 LibreHardwareService 与 WebView2）
const ossCount = OSS_GROUPS.reduce((n, g) => n + g.items.length, 0);
/// 开源清单默认折叠：需要时再展开，避免「关于」页一进来就被几十行占满
const ossOpen = ref(false);

interface Opt {
  value: string;
  label: string;
}

const logLevelOptions: Opt[] = [
  { value: "info", label: "全部" },
  { value: "warn", label: "警告及以上" },
  { value: "error", label: "仅错误" },
];
const unitModeOptions: Opt[] = [
  { value: "auto", label: "全自动" },
  { value: "manual", label: "手动指定" },
];
const capacityOptions: Opt[] = [
  { value: "", label: "跟随素材" },
  { value: "B", label: "B" },
  { value: "KB", label: "KB" },
  { value: "MB", label: "MB" },
  { value: "GB", label: "GB" },
  { value: "TB", label: "TB" },
];
const rateOptions: Opt[] = [
  { value: "", label: "跟随素材" },
  { value: "B/s", label: "B/s" },
  { value: "KB/s", label: "KB/s" },
  { value: "MB/s", label: "MB/s" },
  { value: "GB/s", label: "GB/s" },
];
const tempOptions: Opt[] = [
  { value: "", label: "跟随素材" },
  { value: "℃", label: "℃" },
  { value: "℉", label: "℉" },
];
const durationOptions: Opt[] = [
  { value: "", label: "跟随素材" },
  { value: "秒", label: "秒" },
  { value: "分", label: "分" },
  { value: "小时", label: "小时" },
  { value: "天", label: "天" },
];

function setLogLevel(v: string | number): void {
  logLevel.value = String(v) as "info" | "warn" | "error";
}
function setUnitMode(v: string | number): void {
  unitMode.value = String(v) as "auto" | "manual";
}
function setUnitCapacity(v: string | number): void {
  unitCapacity.value = String(v);
}
function setUnitRate(v: string | number): void {
  unitRate.value = String(v);
}
function setUnitTemp(v: string | number): void {
  unitTemp.value = String(v);
}
function setUnitDuration(v: string | number): void {
  unitDuration.value = String(v);
}

// ---- 稳定分类入口 ----
// S01：五类一眼可达，类内纵向设置行，不再靠双列长滚动找设置项。
// 使用 aria tab 模式 + 左右方向键，Tab 顺序与视觉阅读顺序一致。
type CatId = "general" | "appearance" | "units" | "perf" | "logs" | "about";
interface Category {
  id: CatId;
  label: string;
}
const categories: Category[] = [
  { id: "general", label: "通用" },
  { id: "appearance", label: "主题" },
  { id: "units", label: "单位" },
  { id: "perf", label: "性能与数据源" },
  { id: "logs", label: "日志与快照" },
  { id: "about", label: "关于" },
];
const catIds = categories.map((c) => c.id);
const cat = ref<CatId>("general");

// 分类指示条：只用 transform/width 位移，不阻塞切换；内容进入动画也不等待旧内容退出。
const tabsRef = ref<HTMLElement | null>(null);
const inkLeft = ref(0);
const inkWidth = ref(0);
const inkReady = ref(false);
let inkRaf = 0;
let inkObserver: ResizeObserver | null = null;

function measureInk(): void {
  const tabs = tabsRef.value;
  const active = tabs?.querySelector<HTMLElement>(".cat-tab.on");
  if (!tabs || !active) return;
  inkLeft.value = active.offsetLeft;
  inkWidth.value = active.offsetWidth;
  inkReady.value = true;
}

function measureInkSoon(): void {
  cancelAnimationFrame(inkRaf);
  inkRaf = requestAnimationFrame(measureInk);
}

watch(cat, async () => {
  await nextTick();
  measureInkSoon();
  paneIn(document.getElementById(`set-pane-${cat.value}`));
});

function focusCat(id: CatId): void {
  document.getElementById(`set-tab-${id}`)?.focus();
}
function onTabKey(e: KeyboardEvent, index: number): void {
  const n = catIds.length;
  let next = index;
  if (e.key === "ArrowRight" || e.key === "ArrowDown") next = (index + 1) % n;
  else if (e.key === "ArrowLeft" || e.key === "ArrowUp") next = (index - 1 + n) % n;
  else if (e.key === "Home") next = 0;
  else if (e.key === "End") next = n - 1;
  else return;
  e.preventDefault();
  const id = catIds[next];
  cat.value = id;
  focusCat(id);
}

// ---- 自动保存状态（S02）----
// 状态只来自 useSettings 的真实 ref，不伪造「已保存」；失败时说明当前生效值可能仍是上次保存值。

type SaveState = "reading" | "saving" | "saved" | "failed" | "readFailed";
const saveState = computed<SaveState>(() => {
  if (settingsSaving.value) return "saving";
  if (settingsError.value) return settingsReady.value ? "failed" : "readFailed";
  return settingsReady.value ? "saved" : "reading";
});
const saveText = computed(() => {
  switch (saveState.value) {
    case "saving":
      return "保存中…";
    case "saved":
      return "已保存";
    case "failed":
      return "保存失败";
    case "readFailed":
      return "读取失败";
    default:
      return "正在读取…";
  }
});


// ---- FPS：只查询状态，不在切换开关或打开设置时下载、采样 ----
interface FpsStatus {
  status: string;
  message: string;
  installed: boolean;
}
const fpsState = ref<FpsStatus | null>(null);
const fpsError = ref("");
const fpsTask = ref<"check" | "install" | "choose" | "export" | null>(null);
const fpsLocked = computed(() => !settingsReady.value || settingsSaving.value || !!fpsTask.value);

async function refreshFps() {
  if (fpsLocked.value || !fpsEnabled.value) return;
  fpsTask.value = "check";
  fpsError.value = "";
  try {
    fpsState.value = await invoke<FpsStatus>("fps_status");
  } catch (e) {
    fpsState.value = null;
    fpsError.value = `FPS 状态检测失败：${e}`;
  } finally {
    fpsTask.value = null;
  }
}

// 等设置保存完成再读状态，保存失败时按回滚后的开关处理。
watch([cat, settingsReady, settingsSaving, fpsEnabled, fpsAdmin], () => {
  if (!fpsEnabled.value) {
    fpsState.value = null;
    fpsError.value = "";
  } else if (cat.value === "perf") {
    void refreshFps();
  }
});

async function installFps() {
  if (fpsLocked.value || !fpsEnabled.value) return;
  fpsTask.value = "install";
  fpsError.value = "";
  try {
    const message = await invoke<string>("fps_install");
    ElMessage.success(message || "PresentMon 下载与校验完成");
  } catch (e) {
    ElMessage.error(`PresentMon 下载或校验失败：${e}`);
  } finally {
    fpsTask.value = null;
    await refreshFps();
  }
}

async function exportFps() {
  if (fpsLocked.value || !fpsEnabled.value || !fpsState.value?.installed) return;
  fpsTask.value = "choose";
  try {
    const path = await save({
      title: "导出 FPS 采样数据",
      defaultPath: `jiadian-fps-${exportStamp()}.json`,
      filters: [{ name: "JSON", extensions: ["json"] }],
    });
    if (!path) return;
    fpsTask.value = "export";
    const r = await invoke<{ path: string; bytes: number }>("fps_export", { path });
    ElMessage.success(`已导出 ${r.bytes} 字节：${r.path}`);
  } catch (e) {
    ElMessage.error(`FPS 导出失败：${e}`);
  } finally {
    const sampled = fpsTask.value === "export";
    fpsTask.value = null;
    if (sampled) await refreshFps();
  }
}

// ---- 数据源：LibreHardwareService（第三方组件，MPL-2.0）----
// 状态来自 useLhwsState 的单例：首页自检弹窗里点「一键安装 / 重新启动」后，
// 这里的卡片会立刻跟着变，不用切页面手动重新检测。
const lhwsBusy = ref(false);
const lhwsMsg = ref("");

/// 状态色：绿（正常）· 黄（装好了但没在跑，可一键修）· 灰（未安装 / 未知）
const lhwsTagType = computed<"success" | "warning" | "info">(() => {
  const s = lhws.value;
  if (!s) return "info";
  if (s.status === "running") return "success";
  if (s.status === "notInstalled") return "info";
  return "warning";
});

/// 只有确认“未安装”才给一键安装，检测中不冒充未安装。
const checking = ref(false);
const checkError = ref("");
const needInstall = computed(() => lhws.value?.status === 'notInstalled');
/// 装好了但没在正常发布数据 = 需要恢复动作（此时才把“重新启动”提为主操作）。
const needRecover = computed(() => {
  const s = lhws.value;
  return !!s && s.installed && s.status !== "running";
});
const lhwsMsgBad = ref(false);

/// 状态下方的一句解释（点明"装好了但没在跑"和"没装"的区别）
function stateHint(s: LhwsState | null): string {
  if (!s) return "正在检查硬件检测组件…";
  switch (s.status) {
    case "running":
      return "运行正常，温度、功耗和风扇数据已就绪。";
    case "starting":
      return "刚启动，通常需要 5~7 秒准备数据，请稍等后再检测。";
    case "stopped":
      return "已安装但未启动，点「重新启动」恢复。";
    case "notInstalled":
      return "还没安装，装好后才能读取温度、功耗和风扇数据。";
    default:
      return "暂时读不到状态，请点「重新检测」。";
  }
}

function recheckSources() {
  emit("check-api");
  void refreshLhws();
}

async function refreshLhws() {
  if (checking.value) return;
  if (!lhwsBusy.value) {
    lhwsMsg.value = "";
    lhwsMsgBad.value = false;
  }
  checking.value = true;
  checkError.value = "";
  try {
    await fetchLhwsState();
  } catch (e) {
    checkError.value = `检测失败：${e}`;
  } finally {
    checking.value = false;
  }
}

async function installLhws() {
  lhwsBusy.value = true;
  lhwsMsg.value = "";
  lhwsMsgBad.value = false;
  watchProgress();
  try {
    const s = await installLhwsState();
    lhwsMsg.value = s.status === 'running' ? '安装完成，数据已就绪' : '安装命令已完成，请根据服务状态重新检测。';
  } catch (e) {
    lhwsMsgBad.value = true;
    lhwsMsg.value = `安装失败：${e}`;
    await refreshLhws();
  } finally {
    unwatchProgress();
    lhwsBusy.value = false;
  }
}

/// 重新启动服务（停 → 起 → 等数据就绪）。失败也要刷新状态，让用户看到真实情况。
async function restartLhws() {
  lhwsBusy.value = true;
  lhwsMsgBad.value = false;
  lhwsMsg.value = "正在重新启动服务，请在系统提示中确认…";
  try {
    await restartLhwsState();
    lhwsMsg.value = "";
  } catch (e) {
    lhwsMsgBad.value = true;
    lhwsMsg.value = `重启失败：${e}`;
  } finally {
    await refreshLhws();
    lhwsBusy.value = false;
  }
}

const uninstallOpen = ref(false);

function askUninstall() {
  uninstallOpen.value = true;
}

async function uninstallLhws() {
  lhwsBusy.value = true;
  lhwsMsgBad.value = false;
  lhwsMsg.value = "正在卸载，请在系统提示中确认…";
  try {
    const result = await uninstallLhwsState();
    lhwsMsg.value = result.status === 'notInstalled' ? '已卸载' : '卸载命令已完成，请确认服务状态。';
  } catch (e) {
    lhwsMsgBad.value = true;
    lhwsMsg.value = `卸载失败：${e}`;
  } finally {
    await refreshLhws();
    lhwsBusy.value = false;
  }
}

/// 确认卸载：先收弹窗再执行，避免按钮连点
function confirmUninstall() {
  uninstallOpen.value = false;
  void uninstallLhws();
}

const openUrl = (url: string) => invoke("open_url", { url }).catch(e => ElMessage.error(`打开链接失败：${e}`));

onMounted(() => {
  measureInkSoon();
  window.addEventListener("resize", measureInkSoon);
  if (tabsRef.value) {
    inkObserver = new ResizeObserver(measureInkSoon);
    inkObserver.observe(tabsRef.value);
  }
  refreshLhws();
  getVersion()
    .then((v) => {
      appVersion.value = v;
    })
    .catch(() => {
      /* 非 Tauri 环境读不到版本号，界面显示 — 即可 */
    });
});

// 切走页面时把进度轮询停掉：安装还在后台继续，但没必要在看不见的页面上每 300ms 打一次
onUnmounted(() => {
  cancelAnimationFrame(inkRaf);
  window.removeEventListener("resize", measureInkSoon);
  inkObserver?.disconnect();
  unwatchProgress();
});
</script>

<template>
  <div class="settings">
    <!-- 稳定分类入口 + 常驻保存状态（S01/S02）：头部不随内容滚走 -->
    <div class="settings-head">
      <div ref="tabsRef" class="cat-tabs" role="tablist" aria-label="设置分类">
        <button
          v-for="(c, i) in categories"
          :id="`set-tab-${c.id}`"
          :key="c.id"
          type="button"
          role="tab"
          class="cat-tab"
          :class="{ on: cat === c.id }"
          :aria-selected="cat === c.id"
          :aria-controls="`set-pane-${c.id}`"
          :tabindex="cat === c.id ? 0 : -1"
          @click="cat = c.id"
          @keydown="onTabKey($event, i)"
        >
          {{ c.label }}
        </button>
        <span
          class="cat-ink"
          :class="{ ready: inkReady }"
          :style="{ transform: `translateX(${inkLeft}px)`, width: `${inkWidth}px` }"
          aria-hidden="true"
        ></span>
      </div>
      <div class="save-status" role="status" aria-live="polite" :class="`is-${saveState}`">
        <span
          v-if="saveState === 'saving' || saveState === 'reading'"
          class="save-spinner"
          aria-hidden="true"
        ></span>
        <Icon v-else-if="saveState === 'saved'" icon="line-md:confirm-circle" class="ss-ic" />
        <Icon v-else icon="line-md:close-circle" class="ss-ic" />
        <span class="ss-text">{{ saveText }}</span>
      </div>
    </div>

    <!-- 失败：原因 + 当前生效值说明 + 重试；成功状态绝不伪造 -->
    <div v-if="settingsError" class="save-error" role="alert">
      <Icon icon="line-md:close-circle" class="se-ic" />
      <div class="se-body">
        <span class="se-msg">{{ settingsError }}</span>
        <span class="se-note">
          {{
            settingsReady
              ? "重试将重新提交未保存的修改。"
              : "设置尚未读取，修改暂不会保存。请先重新读取。"
          }}
        </span>
      </div>
      <el-button v-if="!settingsReady" size="small" @click="loadSettings">重新读取</el-button>
      <el-button v-else size="small" :loading="settingsSaving" @click="retrySave">重试保存</el-button>
    </div>

    <!-- ================= 通用 ================= -->
    <section
      v-show="cat === 'general'"
      id="set-pane-general"
      class="cat-pane"
      role="tabpanel"
      aria-labelledby="set-tab-general"
      tabindex="0"
    >
      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:cog" /><span>启动与行为</span>
            </span>
          </div>
        </template>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">开机自启动</div>
            <p class="row-desc">登录 Windows 后自动启动佳点监控。</p>
            <p v-if="startupError" class="src-msg bad" role="alert">{{ startupError }}</p>
          </div>
          <div class="row-ctl">
            <el-button v-if="!startupKnown" size="small" :loading="startupBusy" @click="loadAutostart">{{ startupBusy ? '读取中' : '重新读取' }}</el-button>
            <el-switch v-else v-model="autostart" :loading="startupBusy" aria-label="开机自启动" @change="toggleAutostart" />
          </div>
        </div>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">静默启动</div>
            <p class="row-desc">启动时不弹窗口，直接收进右下角托盘。</p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">展开详情</span>
                <span class="det-open">收起详情</span>
              </summary>
              <div class="row-detail-body">
                <p>适合配合开机自启动在后台运行。左键点托盘图标打开窗口，右键退出；下次启动生效。</p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-switch v-model="silentStart" aria-label="静默启动" />
          </div>
        </div>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">关闭时收进系统托盘</div>
            <p class="row-desc">点右上角关闭时留在后台继续运行；关掉则直接退出。</p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">展开详情</span>
                <span class="det-open">收起详情</span>
              </summary>
              <div class="row-detail-body">
                <p>左键托盘图标重新打开，右键退出（退出会自动释放小屏）。</p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-switch v-model="closeToTray" aria-label="关闭时收进系统托盘" />
          </div>
        </div>
      </el-card>

      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:folder" /><span>设置存储</span>
            </span>
          </div>
        </template>
        <div class="set-row">
          <div class="row-main">
            <div class="row-title">自动保存</div>
            <p class="row-desc">所有修改自动保存到程序目录的 <code>settings.ini</code>，不用手动保存。</p>
          </div>
        </div>
        <div class="set-row">
          <div class="row-main">
            <div class="row-title">何时生效</div>
            <p class="row-desc">除了「静默启动」下次启动生效，其余改完立刻生效。</p>
          </div>
        </div>
      </el-card>
    </section>

    <!-- ================= 主题 ================= -->
    <section
      v-show="cat === 'appearance'"
      id="set-pane-appearance"
      class="cat-pane"
      role="tabpanel"
      aria-labelledby="set-tab-appearance"
      tabindex="0"
    >
      <AppearanceCard />
    </section>

    <!-- ================= 性能与数据源 ================= -->
    <section
      v-show="cat === 'perf'"
      id="set-pane-perf"
      class="cat-pane"
      role="tabpanel"
      aria-labelledby="set-tab-perf"
      tabindex="0"
    >
      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:gauge" /><span>性能</span>
            </span>
          </div>
        </template>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">高刷模式</div>
            <p class="row-desc">画面刷新更顺滑（约 30 fps），关掉更省电脑资源（约 10 fps）。数值始终每秒更新。</p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">展开详情</span>
                <span class="det-open">收起详情</span>
              </summary>
              <div class="row-detail-body">
                <p>改完立刻生效；带动画的面板建议开启。</p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-switch v-model="highFps" aria-label="高刷模式" />
          </div>
        </div>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">CPU 占用率自算</div>
            <p class="row-desc">觉得 CPU 占用率跟任务管理器对不上时再开；大小核电脑还能分开看 P/E 核。</p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">展开详情</span>
                <span class="det-open">收起详情</span>
              </summary>
              <div class="row-detail-body">
                <p>
                  关闭：直接用硬件检测组件给出的总占用率（无 P/E 核分组）。开启：改用系统计数计算，刚切换需等几秒预热；暂无数据时显示「—」。
                </p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-switch
              v-model="hybridCompat"
              aria-label="CPU 占用率自算"
              :disabled="settingsSaving || !settingsReady"
            />
          </div>
        </div>
      </el-card>

      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:gauge" /><span>FPS</span>
            </span>
            <span class="head-sub">可选扩展 · PresentMon</span>
            <el-tag v-if="fpsEnabled && fpsState && !fpsTask" class="head-tag"
              :type="fpsState.installed ? 'success' : 'info'" round size="small" effect="plain">
              {{ fpsState.installed ? '已安装' : '未安装' }}
            </el-tag>
          </div>
        </template>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">显示帧率（FPS）</div>
            <p class="row-desc">想在小屏看游戏帧率再打开，然后点「下载并校验」。只判断全屏不用开。</p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">展开详情</span>
                <span class="det-open">收起详情</span>
              </summary>
              <div class="row-detail-body">
                <p>使用 PresentMon 按需采集，无需安装系统服务。开发者接口：<code>POST /fps</code>、<code>GET /fps/schema</code>、<code>GET /fps/snapshot</code>。</p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-switch v-model="fpsEnabled" aria-label="允许按需采集 FPS" :disabled="fpsLocked" />
          </div>
        </div>
        <div class="set-row">
          <div class="row-main">
            <div class="row-title">给帧率工具管理员权限</div>
            <p class="row-desc">读不到帧率时打开，只在采集时弹窗授权一次（主程序本身不用管理员权限）。</p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">展开详情</span>
                <span class="det-open">收起详情</span>
              </summary>
              <div class="row-detail-body">
                <p>开启后会在授权时启动持续采集，停止或退出程序时自动结束。也可保持关闭，把当前 Windows 账户加入「Performance Log Users」组并重新登录。</p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-switch v-model="fpsAdmin" aria-label="始终以管理员身份运行 PresentMon"
              :disabled="fpsLocked || !fpsEnabled" />
          </div>
        </div>

        <div class="set-actions">
          <el-button size="small" :type="fpsState?.installed ? 'default' : 'primary'" :loading="fpsTask === 'install'"
            :disabled="fpsLocked || !fpsEnabled" @click="installFps">下载并校验</el-button>
          <el-button size="small" :loading="fpsTask === 'check'" :disabled="fpsLocked || !fpsEnabled"
            @click="refreshFps">重新检测</el-button>
          <el-button size="small" :loading="fpsTask === 'export'" :disabled="fpsLocked || !fpsEnabled || !fpsState?.installed"
            @click="exportFps">导出 FPS JSON</el-button>
        </div>
        <p v-if="fpsEnabled" role="status" class="src-msg keep" :class="{ bad: !!fpsError }">
          <template v-if="fpsTask === 'check'">正在检测 PresentMon 状态…</template>
          <template v-else-if="fpsTask === 'install'">正在下载并校验 PresentMon…</template>
          <template v-else-if="fpsTask === 'export'">正在等待采样并导出 JSON，期间可切换到其他页面。</template>
          <template v-else>{{ fpsError || fpsState?.message || fpsState?.status }}</template>
        </p>
      </el-card>

      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:cloud-alt-download" /><span>数据源</span>
            </span>
            <span class="head-sub">LibreHardwareService</span>
            <el-tag class="head-tag" :type="checkError ? 'danger' : checking ? 'info' : lhwsTagType" round size="small" effect="plain">
              {{ checkError ? '检测失败' : checking ? '检测中…' : lhws?.statusText || '状态未知' }}
            </el-tag>
          </div>
        </template>

        <p v-if="checkError" class="src-msg bad" role="alert">{{ checkError }}</p>
        <p v-else class="src-hint">{{ stateHint(checking ? null : lhws) }}</p>
        <p v-if="apiIssue" class="src-hint">
          面板数据接口异常，实时指标可能无法更新。
          <el-button link type="primary" @click="emit('show-api')">查看原因</el-button>
        </p>

        <!-- 下载 / 安装进度：只在有任务时出现。来源、第几次尝试、速度都写出来，
             用户能判断"是在下"还是"在换源重试"。 -->
        <div v-if="prog?.active" class="lhws-progress">
          <div class="prog-line">
            <span class="prog-msg">{{ prog.message }}</span>
            <span v-if="sizeText" class="prog-meta">{{ sizeText }}</span>
            <span v-if="speedText" class="prog-meta">{{ speedText }}</span>
          </div>
          <el-progress
            :percentage="pct"
            :indeterminate="indeterminate"
            :show-text="false"
            :stroke-width="6"
            :status="prog?.phase === 'failed' ? 'exception' : undefined"
          />
          <div class="prog-line">
            <span class="prog-msg">{{ attemptText }}</span>
            <span v-if="!indeterminate" class="prog-meta">{{ pct }}%</span>
          </div>
        </div>

        <!-- 按钮层级：正常运行时「重新启动 / 重新检测」同为次要；异常才突出恢复；卸载始终危险样式 -->
        <div class="set-actions">
          <el-button v-if="checking || checkError || !lhws || lhws.status === 'unknown'"
            :loading="checking" :disabled="lhwsBusy" @click="recheckSources">重新检测</el-button>
          <template v-else-if="needInstall">
            <el-button type="primary" :loading="lhwsBusy" @click="installLhws">
              {{ lhwsBusy ? "处理中…" : "一键安装" }}
            </el-button>
            <el-button :disabled="lhwsBusy" @click="recheckSources">重新检测</el-button>
          </template>
          <template v-else>
            <el-button
              :type="needRecover ? 'primary' : 'default'"
              :loading="lhwsBusy"
              @click="restartLhws"
            >
              {{ lhwsBusy ? "处理中…" : "重新启动" }}
            </el-button>
            <el-button :disabled="lhwsBusy" @click="recheckSources">重新检测</el-button>
            <el-button
              v-if="lhws?.installed"
              type="danger"
              plain
              :disabled="lhwsBusy"
              @click="askUninstall"
            >
              卸载
            </el-button>
          </template>
        </div>

        <p v-if="!checkError && !checking && lhws?.installed" class="src-impact">
          卸载后读不到温度、功耗和风扇（会先弹窗确认）。
        </p>

        <!-- 状态消息常驻占位，避免反复出现/消失时卡片高度跳动 -->
        <p role="status" class="src-msg keep" :class="{ bad: lhwsMsgBad }">{{ lhwsMsg }}</p>

        <details class="row-details">
          <summary @click="guardDetail">
            <span class="det-closed">说明</span>
            <span class="det-open">收起说明</span>
          </summary>
          <div class="row-detail-body">
            <p>安装、重启和卸载都会弹窗请求管理员授权；网络速度和磁盘容量由系统提供，不受影响。</p>
          </div>
        </details>
      </el-card>

      <ActivityCard />
    </section>

    <section v-show="cat === 'logs'" id="set-pane-logs" class="cat-pane"
      role="tabpanel" aria-labelledby="set-tab-logs" tabindex="0">
      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:cloud-alt-download" /><span>传感器快照</span>
            </span>
            <span class="head-sub">全部传感器快照</span>
          </div>
        </template>
        <div class="set-row">
          <div class="row-main">
            <div class="row-title">导出全部传感器</div>
            <p class="row-desc">
              把电脑能读到的传感器导出成文件（做自定义素材或排查问题时发给 AI 看）。
            </p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">开发者接口</span>
                <span class="det-open">收起</span>
              </summary>
              <div class="row-detail-body">
                <p>支持导出 <code>.toml</code> 或 <code>.txt</code>（含字段说明）。本机接口：<code>GET http://127.0.0.1:8766/advanced</code> 返回全量 JSON，素材筛选用 <code>POST</code> 请求同一地址。</p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-button :loading="exporting" @click="exportSnapshot">
              <Icon icon="line-md:cloud-alt-download" /><span>导出全部快照</span>
            </el-button>
          </div>
        </div>
      </el-card>

      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:list" /><span>运行日志</span>
            </span>
          </div>
        </template>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">输出运行日志</div>
            <p class="row-desc">遇到卡顿、连不上时打开，日志保存在 <code>log/jiadian.log</code>。</p>
            <details class="row-details">
              <summary @click="guardDetail">
                <span class="det-closed">展开详情</span>
                <span class="det-open">收起详情</span>
              </summary>
              <div class="row-detail-body">
                <p>单个文件最大 1 MB，超出自动覆盖旧文件；关闭后不再写入。</p>
              </div>
            </details>
          </div>
          <div class="row-ctl">
            <el-switch v-model="logging" aria-label="输出运行日志" />
          </div>
        </div>

        <!-- 级别只在开启日志时才有意义：关掉时整行隐藏，避免「选了却不生效」 -->
        <div v-if="logging" class="set-row">
          <div class="row-main">
            <div class="row-title">日志级别</div>
            <p class="row-desc">设置记录的最低级别：所选级别及更严重的日志都会写入。</p>
          </div>
          <div class="row-ctl">
            <el-select
              class="set-select w-lg"
              :model-value="logLevel"
              aria-label="日志级别"
              @change="setLogLevel"
            >
              <el-option v-for="o in logLevelOptions" :key="o.label" :label="o.label" :value="o.value" />
            </el-select>
          </div>
        </div>
      </el-card>

    </section>

    <section v-show="cat === 'units'" id="set-pane-units" class="cat-pane"
      role="tabpanel" aria-labelledby="set-tab-units" tabindex="0">
      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:hash" /><span>单位设置</span>
            </span>
          </div>
        </template>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">显示单位</div>
            <p class="row-desc">自动：跟着素材走。手动：统一换成下面选的单位。</p>
          </div>
          <div class="row-ctl">
            <el-select
              class="set-select w-md"
              :model-value="unitMode"
              aria-label="显示单位"
              @change="setUnitMode"
            >
              <el-option v-for="o in unitModeOptions" :key="o.label" :label="o.label" :value="o.value" />
            </el-select>
          </div>
        </div>

        <template v-if="unitMode === 'manual'">
          <div class="set-row">
            <div class="row-main">
              <div class="row-title">容量</div>
              <p class="row-desc">磁盘、显存、内存容量。</p>
            </div>
            <div class="row-ctl">
              <el-select
                class="set-select w-md"
                :model-value="unitCapacity"
                aria-label="容量单位"
                @change="setUnitCapacity"
              >
                <el-option v-for="o in capacityOptions" :key="o.label" :label="o.label" :value="o.value" />
              </el-select>
            </div>
          </div>
          <div class="set-row">
            <div class="row-main">
              <div class="row-title">速率</div>
              <p class="row-desc">网络与磁盘读写速率。</p>
            </div>
            <div class="row-ctl">
              <el-select
                class="set-select w-md"
                :model-value="unitRate"
                aria-label="速率单位"
                @change="setUnitRate"
              >
                <el-option v-for="o in rateOptions" :key="o.label" :label="o.label" :value="o.value" />
              </el-select>
            </div>
          </div>
          <div class="set-row">
            <div class="row-main">
              <div class="row-title">温度</div>
              <p class="row-desc">CPU / GPU / 磁盘温度。</p>
            </div>
            <div class="row-ctl">
              <el-select
                class="set-select w-md"
                :model-value="unitTemp"
                aria-label="温度单位"
                @change="setUnitTemp"
              >
                <el-option v-for="o in tempOptions" :key="o.label" :label="o.label" :value="o.value" />
              </el-select>
            </div>
          </div>
          <div class="set-row">
            <div class="row-main">
              <div class="row-title">时长</div>
              <p class="row-desc">开机时长等时间类指标。</p>
            </div>
            <div class="row-ctl">
              <el-select
                class="set-select w-md"
                :model-value="unitDuration"
                aria-label="时长单位"
                @change="setUnitDuration"
              >
                <el-option v-for="o in durationOptions" :key="o.label" :label="o.label" :value="o.value" />
              </el-select>
            </div>
          </div>
        </template>

        <p class="cat-note">功耗固定为 W；「跟随素材」表示沿用素材中该类单位。</p>
      </el-card>
    </section>

    <!-- ================= 关于 ================= -->
    <section
      v-show="cat === 'about'"
      id="set-pane-about"
      class="cat-pane"
      role="tabpanel"
      aria-labelledby="set-tab-about"
      tabindex="0"
    >
      <el-card class="set-card" shadow="never">
        <template #header>
          <div class="panel-head">
            <span class="panel-title">
              <Icon icon="line-md:computer" /><span>开发者与关于</span>
            </span>
          </div>
        </template>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">启用开发者工具</div>
            <p class="row-desc">排查界面问题时才用，平时关着即可。</p>
          </div>
          <div class="row-ctl">
            <el-switch v-model="devtools" aria-label="启用 DevTools" />
          </div>
        </div>

        <div class="set-row">
          <div class="row-main">
            <div class="row-title">打开调试窗口</div>
            <p class="row-desc">需先开启上方开关。</p>
          </div>
          <div class="row-ctl">
            <el-button :disabled="!devtools" @click="openDevtools">打开</el-button>
          </div>
        </div>

        <div class="about-block">
          <div class="about-line">
            <span class="about-name">佳点监控</span>
            <span v-if="appVersion" class="about-ver">v{{ appVersion }}</span>
          </div>
          <p class="row-desc">
            数据源组件 LibreHardwareService {{ lhws?.version || "—" }}（{{ lhws?.license || "MPL-2.0" }}）
            <span class="about-links">
              · <a @click="openUrl(lhws?.source || '')">来源</a>
              · <a @click="openUrl(lhws?.licenseUrl || '')">许可</a>
            </span>
          </p>
          <p class="row-desc">
            本程序许可：<b>{{ APP_LICENSE }}</b>
            <span class="about-links">· <a @click="openUrl(APP_LICENSE_URL)">许可全文</a></span>
          </p>
        </div>

        <div class="about-oss">
          <button
            type="button"
            class="oss-toggle"
            :class="{ open: ossOpen }"
            :aria-expanded="ossOpen"
            @click="ossOpen = !ossOpen"
          >
            <Icon icon="line-md:chevron-down" class="oss-toggle-ic" />
            <span class="oss-head-title">开源项目与许可</span>
            <span class="oss-head-desc">共 {{ ossCount }} 项主要依赖</span>
            <span class="oss-toggle-btn">{{ ossOpen ? "收起" : "展开" }}</span>
          </button>
          <p class="oss-note">
            另含 LibreHardwareService（MPL-2.0）与 Microsoft WebView2 Runtime。
          </p>
          <div class="oss-fold" :class="{ open: ossOpen }" :aria-hidden="!ossOpen" :inert="!ossOpen">
            <div class="oss-fold-inner">
              <div class="oss-body">
                <div v-for="g in OSS_GROUPS" :key="g.id" class="oss-group">
                  <div class="oss-group-title">
                    {{ g.title }}<span class="oss-group-desc">{{ g.desc }}</span>
                  </div>
                  <ul class="oss-list">
                    <li v-for="it in g.items" :key="g.id + ':' + it.name" class="oss-item">
                      <span class="oss-name" :title="it.name">{{ it.name }}</span>
                      <el-tag
                        size="small"
                        effect="plain"
                        :type="it.license.includes('MPL') ? 'warning' : 'info'"
                        class="oss-lic"
                      >{{ it.license }}</el-tag>
                      <a v-if="it.url" class="oss-link" :title="it.url" @click="openUrl(it.url)">主页</a>
                      <span v-else></span>
                    </li>
                  </ul>
                </div>
                <div class="oss-more">
                  <span>其余依赖（共 {{ OSS_TOTALS.npm }} 个前端包、{{ OSS_TOTALS.rust }} 个底层组件，含 MPL-2.0 / CDLA-Permissive-2.0 等）</span>
                  <el-button
                    size="small"
                    class="oss-more-btn"
                    :title="`${NOTICES_FILE}（本地程序目录亦有离线副本）`"
                    @click="openUrl(NOTICES_URL)"
                  >
                    <Icon icon="line-md:list" /><span>查看完整清单</span>
                  </el-button>
                </div>
              </div>
            </div>
          </div>
        </div>
      </el-card>
    </section>

    <!-- 卸载确认：用 EP 弹窗替代原生 confirm()，写清影响范围与取消路径 -->
    <el-dialog v-model="uninstallOpen" title="卸载 LibreHardwareService" width="360px" align-center>
      <p class="dlg-text">确定卸载硬件检测组件吗？</p>
      <p class="dlg-text">卸载后读不到温度、功耗和风扇（网络与磁盘容量正常），需要时随时点「一键安装」装回。</p>
      <template #footer>
        <el-button @click="uninstallOpen = false">取消</el-button>
        <el-button type="danger" @click="confirmUninstall">确定卸载</el-button>
      </template>
    </el-dialog>
  </div>
</template>

<style scoped>
/* 整个设置页：固定高度，头部（分类 + 保存状态）不动，仅分类内容区滚动。
   Element Plus 的少量 CSS 变量在这里对齐 app 的浅/深色主题（变量本身来自 styles.css）。 */
.settings {
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-width: 0;
  --el-border-radius-base: var(--r-ctl);
  --el-text-color-primary: var(--fg);
  --el-text-color-regular: var(--fg);
  --el-text-color-secondary: var(--sub);
  --el-text-color-placeholder: var(--sub);
  --el-border-color: var(--line);
  --el-border-color-light: var(--line);
  --el-border-color-lighter: var(--line);
  --el-fill-color-blank: var(--btn);
  --el-bg-color-overlay: var(--panel);
}

/* ---- 分类入口 + 保存状态 ---- */
.settings-head {
  flex: none;
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
  border-bottom: 1px solid var(--line);
}
.cat-tabs {
  position: relative;
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  overflow: hidden;
}
.cat-ink {
  position: absolute;
  left: 0;
  bottom: 0;
  height: 2px;
  border-radius: 2px;
  background: var(--accent);
  opacity: 0;
  pointer-events: none;
  transition:
    transform 180ms cubic-bezier(0.2, 0.7, 0.2, 1),
    width 180ms cubic-bezier(0.2, 0.7, 0.2, 1),
    opacity 120ms ease;
}
.cat-ink.ready {
  opacity: 1;
}
.cat-tab {
  position: relative;
  flex: none;
  min-height: 32px;
  margin-right: 4px;
  padding: 0 9px;
  border-radius: 6px 6px 0 0;
  border: none;
  background: transparent;
  color: var(--sub);
  font-size: 12.5px;
  line-height: 1.2;
  white-space: nowrap;
  cursor: pointer;
  transition: color 140ms ease, background-color 140ms ease;
}
.cat-tab:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.cat-tab:is(:hover, .on) {
  background: color-mix(in srgb, var(--accent) 8%, transparent);
}
.cat-tab:hover {
  color: var(--fg);
}
.cat-tab.on {
  color: var(--accent);
  font-weight: 600;
}


.save-status {
  flex: none;
  display: flex;
  align-items: center;
  gap: 5px;
  min-height: 20px;
  max-width: 200px;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.4;
}
.save-status.is-saved .ss-ic {
  color: var(--ok);
}
.save-status.is-failed .ss-ic,
.save-status.is-readFailed .ss-ic {
  color: var(--danger);
}
.save-status.is-failed .ss-text,
.save-status.is-readFailed .ss-text {
  color: var(--danger);
}
.save-status.is-saving .ss-text {
  color: var(--accent);
}
.ss-ic {
  flex: none;
  font-size: 13px;
}
.ss-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.save-spinner {
  flex: none;
  width: 10px;
  height: 10px;
  border: 1.5px solid var(--line);
  border-top-color: var(--accent);
  border-radius: 50%;
  animation: set-spin 0.8s linear infinite;
}
@keyframes set-spin {
  to {
    transform: rotate(360deg);
  }
}

/* ---- 保存失败条 ---- */
.save-error {
  flex: none;
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 6px 8px;
  border: 1px solid color-mix(in srgb, var(--danger) 42%, transparent);
  border-radius: var(--r-ctl);
  background: color-mix(in srgb, var(--danger) 10%, transparent);
  font-size: 11.5px;
  line-height: 1.5;
}
.se-ic {
  flex: none;
  margin-top: 1px;
  color: var(--danger);
  font-size: 14px;
}
.se-body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}
.se-msg {
  color: var(--danger);
  overflow-wrap: anywhere;
}
.se-note {
  color: var(--sub);
}

/* ---- 分类内容：唯一滚动区 ---- */
.cat-pane {
  flex: 1;
  min-height: 0;
  overflow: auto;
  overflow-x: hidden;
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 1px 2px 4px 0;
}
.cat-pane:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.cat-note {
  margin: 0;
  padding: 0 2px;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}

/* ---- 子卡片 ---- */
.set-card {
  --el-card-border-color: var(--line);
  --el-card-bg-color: var(--panel);
  flex: none;
  overflow: hidden;
}
.set-card :deep(.el-card__header) {
  padding: 8px 12px;
  border-bottom: 1px solid var(--line);
}
.set-card :deep(.el-card__body) {
  padding: 2px 12px 8px;
}
.head-sub {
  margin-left: 2px;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.4;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.head-tag {
  margin-left: auto;
  flex: none;
}

/* ---- 纵向设置行：一项一句用途 ---- */
.set-row {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  padding: 7px 0;
}
.set-row + .set-row {
  border-top: 1px solid var(--line);
}
.row-main {
  flex: 1;
  min-width: 0;
}
.row-title {
  color: var(--fg);
  font-size: 12px;
  font-weight: 500;
  line-height: 1.4;
}
.row-desc {
  margin: 1px 0 0;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.5;
  overflow-wrap: anywhere;
}
.row-ctl {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
  min-height: 26px;
}
.row-ctl :deep(.el-button) {
  margin-left: 0;
}
/* 点击目标 ≥ 26px：EP 开关默认 24 高，补足可点击高度（视觉尺寸不变） */
.row-ctl :deep(.el-switch) {
  min-height: 26px;
}
.set-select {
  flex: none;
}
.set-select.w-lg {
  width: 140px;
}
.set-select.w-md {
  width: 120px;
}
.set-select.w-sm {
  width: 96px;
}

/* ---- 就地折叠的详情 ---- */
.row-details {
  margin-top: 2px;
}
.row-details > summary {
  list-style: none;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-height: 26px;
  margin-left: -2px;
  padding: 0 2px;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.4;
  cursor: pointer;
  user-select: none;
}
.row-details > summary::-webkit-details-marker {
  display: none;
}
.row-details > summary::before {
  content: "";
  width: 5px;
  height: 5px;
  margin-left: 1px;
  border-right: 1.5px solid currentColor;
  border-bottom: 1.5px solid currentColor;
  transform: rotate(-45deg);
  transition: transform 0.12s ease;
}
.row-details[open] > summary::before {
  transform: rotate(45deg);
}
.row-details > summary:hover {
  color: var(--fg);
}
.row-details > summary:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
  border-radius: 3px;
}
.det-open {
  display: none;
}
.row-details[open] .det-open {
  display: inline;
}
.row-details[open] .det-closed {
  display: none;
}
.row-detail-body {
  margin: 2px 0 2px;
  padding: 5px 0 5px 8px;
  border-left: 2px solid var(--line);
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.65;
  overflow-wrap: anywhere;
}
.row-detail-body p {
  margin: 0;
}
.row-detail-body p + p {
  margin-top: 4px;
}
.row-detail-body a {
  color: var(--accent);
  cursor: pointer;
}

/* ---- 数据源 ---- */
.src-hint {
  margin: 4px 0 0;
  color: var(--fg);
  font-size: 12px;
  line-height: 1.5;
}
.src-impact {
  margin: 6px 0 0;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}
.src-msg {
  margin: 4px 0 0;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.5;
  overflow-wrap: anywhere;
}
.src-msg.keep {
  min-height: 18px;
}
.src-msg.bad {
  color: var(--danger);
}
.set-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin: 10px 0 0;
}
/* 卸载按钮保持危险语义，但浅色下 EP 默认 plain 底色对比度只有 4.35:1；改为面板底色。 */
.set-actions :deep(.el-button--danger.is-plain) {
  --el-button-text-color: var(--danger);
  --el-button-bg-color: var(--panel);
  --el-button-border-color: color-mix(in srgb, var(--danger) 45%, var(--line));
  --el-button-hover-text-color: var(--danger);
  --el-button-hover-bg-color: color-mix(in srgb, var(--danger) 10%, var(--panel));
  --el-button-hover-border-color: var(--danger);
  --el-button-active-text-color: var(--danger);
  --el-button-active-bg-color: color-mix(in srgb, var(--danger) 16%, var(--panel));
  --el-button-active-border-color: var(--danger);
}
.lhws-progress {
  margin: 8px 0 0;
}
.prog-line {
  display: flex;
  align-items: baseline;
  gap: 8px;
  margin-bottom: 4px;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}
.prog-line:last-child {
  margin: 4px 0 0;
}
.prog-msg {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.prog-meta {
  flex: none;
  font-variant-numeric: tabular-nums;
}
.lhws-progress :deep(.el-progress-bar__outer) {
  background-color: var(--btn);
}
.lhws-progress :deep(.el-progress-bar__inner) {
  border-radius: 999px;
}

/* ---- 关于 ---- */
.about-block {
  margin-top: 4px;
  padding-top: 10px;
  border-top: 1px solid var(--line);
}
.about-line {
  display: flex;
  align-items: baseline;
  gap: 8px;
  margin-bottom: 3px;
  font-size: 12px;
  line-height: 1.5;
  color: var(--sub);
}
.about-name {
  color: var(--fg);
  font-weight: 600;
}
.about-ver {
  color: var(--sub);
  font-size: 11.5px;
  font-variant-numeric: tabular-nums;
}
.about-links {
  color: var(--sub);
}
.about-links a {
  color: var(--accent);
  cursor: pointer;
}
.about-oss {
  margin-top: 12px;
  padding-top: 12px;
  border-top: 1px solid var(--line);
}
.oss-toggle {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  min-height: 32px;
  padding: 4px 8px;
  border: 1px solid var(--line);
  border-radius: var(--r-ctl);
  background: color-mix(in srgb, var(--btn) 45%, transparent);
  color: var(--fg);
  font-size: 12.5px;
  font-weight: 600;
  text-align: left;
  cursor: pointer;
  transition: background-color var(--dur-fast) var(--ease-out), border-color var(--dur-fast) var(--ease-out);
}
.oss-toggle:hover {
  background: var(--btn);
}
.oss-toggle:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 1px;
}
.oss-toggle-ic {
  flex: none;
  color: var(--sub);
  font-size: 14px;
  transition: transform var(--dur-mid) var(--ease-out);
}
.oss-toggle.open .oss-toggle-ic {
  transform: rotate(180deg);
}
.oss-toggle-btn {
  margin-left: auto;
  display: inline-flex;
  align-items: center;
  height: 22px;
  padding: 0 9px;
  border: 1px solid var(--line);
  border-radius: var(--r-ctl);
  background: var(--panel-bg);
  color: var(--fg);
  font-size: 11px;
  font-weight: 500;
  transition: border-color var(--dur-fast) var(--ease-out), color var(--dur-fast) var(--ease-out);
}
.oss-toggle:hover .oss-toggle-btn {
  border-color: var(--accent);
  color: var(--accent);
}
.oss-note {
  margin: 4px 0 0 8px;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}
.oss-fold {
  display: grid;
  grid-template-rows: 0fr;
  opacity: 0;
  transition: grid-template-rows 240ms var(--ease-out), opacity 180ms var(--ease-out);
}
.oss-fold.open {
  grid-template-rows: 1fr;
  opacity: 1;
}
.oss-fold-inner {
  overflow: hidden;
  min-height: 0;
}
.oss-body {
  margin: 8px 0 0 8px;
}
.oss-head-title {
  color: var(--fg);
  font-size: 12.5px;
  font-weight: 600;
}
.oss-head-desc {
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}
.oss-group {
  margin-bottom: 10px;
}
.oss-group-title {
  color: var(--fg);
  font-size: 11.5px;
  font-weight: 600;
  margin-bottom: 3px;
  padding: 0 6px;
}
.oss-group-desc {
  margin-left: 6px;
  color: var(--sub);
  font-weight: 400;
  font-size: 10.5px;
}
.oss-list {
  margin: 0;
  padding: 0;
  list-style: none;
}
.oss-item {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 136px 34px;
  align-items: center;
  gap: 10px;
  min-height: 24px;
  padding: 0 6px;
  border-radius: var(--r-ctl);
  transition: background-color var(--dur-fast) var(--ease-out);
}
.oss-item:hover {
  background: var(--btn);
}
.oss-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--fg);
  font-size: 11.5px;
}
.oss-lic {
  width: 100%;
  justify-content: center;
  height: 19px;
  padding: 0 6px;
  font-size: 10px;
}
.oss-link {
  text-align: right;
  color: var(--accent);
  font-size: 11px;
  cursor: pointer;
}
.oss-more {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-top: 8px;
  padding: 8px 6px 0;
  border-top: 1px dashed var(--line);
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}
.oss-more-btn {
  flex: none;
  gap: 4px;
  margin: 0;
}
.oss-link:hover {
  text-decoration: underline;
}

/* ---- 卸载确认弹窗 ---- */
.dlg-text {
  margin: 0 0 6px;
  font-size: 12px;
  line-height: 1.7;
  color: var(--fg);
}
.dlg-text:last-child {
  margin-bottom: 0;
}
</style>
