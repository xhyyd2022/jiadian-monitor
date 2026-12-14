<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { Icon } from "@iconify/vue";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { ElMessage } from "element-plus";

interface ActivityList {
  id: string;
  name: string;
  exe: string[];
}
interface ActivityConfig {
  enabled: boolean;
  fullscreen: boolean;
  lists: ActivityList[];
}
interface Candidate {
  exe: string;
  title: string;
  instances: number;
  windowed: boolean;
}

const MAX_LISTS = 16;
const MAX_NAMES = 64;

/// 名单行默认收起，只保留最近展开的一份，列表长时也不会把页面撑高。
const openId = ref("");
function isOpen(id: string): boolean {
  return openId.value === id;
}
function toggle(id: string): void {
  openId.value = isOpen(id) ? "" : id;
}

const cfg = ref<ActivityConfig>({ enabled: false, fullscreen: false, lists: [] });
const loading = ref(true);
const saving = ref(false);
const saveError = ref("");
let ready = false;
let timer = 0;
let pending = false;

/// 程序名上限按两份名单去重后仍可能超限，这里提前拦住并说明原因。
const total = computed(() => cfg.value.lists.reduce((n, l) => n + l.exe.length, 0));
const saveText = computed(() => {
  if (saving.value) return "保存中…";
  return saveError.value ? "保存失败" : "已保存";
});

function schedule(): void {
  clearTimeout(timer);
  timer = window.setTimeout(() => void flush(), 600);
}

async function flush(): Promise<void> {
  if (saving.value) {
    pending = true;
    return;
  }
  saving.value = true;
  saveError.value = "";
  try {
    // 只提交本机配置，返回值可能做过去空格 / 去重，不覆盖正在编辑的输入框。
    await invoke<ActivityConfig>("activity_save", { config: cfg.value });
  } catch (e) {
    saveError.value = String(e);
  } finally {
    saving.value = false;
    if (pending) {
      pending = false;
      schedule();
    }
  }
}

watch(
  cfg,
  () => {
    if (!ready) return;
    saveError.value = "";
    schedule();
  },
  { deep: true },
);

onMounted(async () => {
  try {
    cfg.value = await invoke<ActivityConfig>("activity_config");
  } catch (e) {
    saveError.value = `读取名单失败：${e}`;
  } finally {
    loading.value = false;
    ready = true;
  }
});

onUnmounted(() => {
  clearTimeout(timer);
  if (timer) void flush();
});

// ---- 名单维护 ----
function newId(): string {
  return `l-${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
}

function addList(): void {
  if (cfg.value.lists.length >= MAX_LISTS) {
    ElMessage.warning(`最多 ${MAX_LISTS} 份名单`);
    return;
  }
  const list = { id: newId(), name: `名单 ${cfg.value.lists.length + 1}`, exe: [] as string[] };
  cfg.value.lists.push(list);
  openId.value = list.id;
}

const deleting = ref<ActivityList | null>(null);

function confirmDelete(): void {
  const target = deleting.value;
  deleting.value = null;
  if (!target) return;
  cfg.value.lists = cfg.value.lists.filter((l) => l.id !== target.id);
  if (openId.value === target.id) openId.value = "";
}

function removeExe(list: ActivityList, name: string): void {
  list.exe = list.exe.filter((e) => e !== name);
}

// ---- 选择程序 ----
type Tab = "running" | "manual";
const picking = ref<ActivityList | null>(null);
const tab = ref<Tab>("running");
const candidates = ref<Candidate[]>([]);
const picked = ref<string[]>([]);
const query = ref("");
const busy = ref(false);
const candidateError = ref("");
const manual = ref("");

const filtered = computed(() => {
  const q = query.value.trim().toLowerCase();
  if (!q) return candidates.value;
  return candidates.value.filter(
    (c) => c.exe.toLowerCase().includes(q) || c.title.toLowerCase().includes(q),
  );
});

function exists(list: ActivityList, name: string): boolean {
  const lower = name.toLowerCase();
  return list.exe.some((e) => e.toLowerCase() === lower);
}

async function openPicker(list: ActivityList): Promise<void> {
  picking.value = list;
  tab.value = "running";
  query.value = "";
  manual.value = "";
  picked.value = [];
  candidateError.value = "";
  await refreshCandidates();
}

async function refreshCandidates(): Promise<void> {
  if (busy.value) return;
  busy.value = true;
  candidateError.value = "";
  try {
    candidates.value = await invoke<Candidate[]>("activity_candidates");
  } catch (e) {
    candidates.value = [];
    candidateError.value = `读取运行中的程序失败：${e}`;
  } finally {
    busy.value = false;
  }
}

/// 只保存 EXE 文件名：程序换目录、重启或换进程号后仍能匹配。
function baseName(path: string): string {
  return path.split(/[\\/]/).pop()?.trim() ?? "";
}

function addNames(list: ActivityList, names: string[]): number {
  let added = 0;
  for (const raw of names) {
    const name = baseName(raw);
    if (!name.toLowerCase().endsWith(".exe")) continue;
    if (exists(list, name)) continue;
    if (total.value >= MAX_NAMES) {
      ElMessage.warning(`程序总数最多 ${MAX_NAMES} 个`);
      break;
    }
    list.exe.push(name);
    added += 1;
  }
  return added;
}

function confirmPick(): void {
  const list = picking.value;
  if (!list) {
    return;
  }
  if (tab.value === "manual") {
    const name = baseName(manual.value);
    if (!name.toLowerCase().endsWith(".exe")) {
      ElMessage.warning("请填写以 .exe 结尾的程序名");
      return;
    }
    if (!addNames(list, [name])) {
      ElMessage.warning(`「${name}」已在名单中`);
      return;
    }
  } else if (!picked.value.length) {
    ElMessage.warning("请先选择要添加的程序");
    return;
  } else if (!addNames(list, picked.value)) {
    ElMessage.warning("所选程序都已在名单中");
    return;
  }
  if (!list.exe.length) {
    return;
  }
  if (list.name.startsWith("名单 ")) {
    list.name = list.exe[0].replace(/\.exe$/i, "");
  }
  picking.value = null;
}

async function browseExe(): Promise<void> {
  const list = picking.value;
  if (!list) return;
  try {
    const pickedPaths = await open({
      multiple: true,
      title: "选择要检测的程序",
      filters: [{ name: "程序", extensions: ["exe"] }],
    });
    if (!pickedPaths) return;
    const names = Array.isArray(pickedPaths) ? pickedPaths : [pickedPaths];
    const added = addNames(list, names);
    if (!added) {
      ElMessage.warning("所选程序都已在名单中");
      return;
    }
    if (list.name.startsWith("名单 ")) list.name = list.exe[0].replace(/\.exe$/i, "");
    picking.value = null;
  } catch (e) {
    ElMessage.error(`打开文件选择失败：${e}`);
  }
}
</script>

<template>
  <el-card class="set-card" shadow="never">
    <template #header>
      <div class="panel-head">
        <span class="panel-title">
          <Icon icon="line-md:search" /><span>程序检测</span>
        </span>
        <span class="head-sub">仅报告状态</span>
        <span class="head-save" :class="{ bad: !!saveError, busy: saving }" role="status">
          {{ saveText }}
        </span>
      </div>
    </template>

    <div class="set-row">
      <div class="row-main">
        <div class="row-title">指定应用检测</div>
        <p class="row-desc">检测名单内程序是否打开窗口，以及窗口是否位于前台。</p>
        <details class="row-details">
          <summary>
            <span class="det-closed">展开详情</span>
            <span class="det-open">收起详情</span>
          </summary>
          <div class="row-detail-body">
            <p>按 EXE 文件名精确匹配，不读取窗口标题、安装路径或进程内容。只认有窗口打开的程序；只剩托盘图标不算运行。</p>
            <p>同名多开时，窗口全部关闭才算停止。只输出状态；是否切页由素材决定。</p>
            <p>名单保存在 exe 同级的 activity.json，可随程序目录一起备份。</p>
          </div>
        </details>
      </div>
      <div class="row-ctl">
        <el-switch v-model="cfg.enabled" aria-label="指定应用检测" :disabled="loading" />
      </div>
    </div>

    <div class="set-row">
      <div class="row-main">
        <div class="row-title">全屏检测</div>
        <p class="row-desc">报告前台窗口是否全屏，并区分独占全屏、无边框全屏与窗口化。</p>
        <details class="row-details">
          <summary>
            <span class="det-closed">展开详情</span>
            <span class="det-open">收起详情</span>
          </summary>
          <div class="row-detail-body">
            <p>仅凭窗口几何无法区分独占全屏与无边框全屏，此时返回「全屏，模式未知」。开启 FPS 采集后由帧呈现模式补充判断。</p>
          </div>
        </details>
      </div>
      <div class="row-ctl">
        <el-switch v-model="cfg.fullscreen" aria-label="全屏检测" :disabled="loading" />
      </div>
    </div>

    <div class="set-row">
      <div class="row-main">
        <div class="row-title">状态接口</div>
        <p class="row-desc">
          <code>GET /activity</code> 每秒返回一次全屏状态与各名单结果；素材读取后自行判断是否切换页面。
        </p>
        <p class="row-desc">
          名单以固定标识下发，改名或调整顺序不影响素材读取；接口不返回程序名、路径与进程号。
        </p>
      </div>
    </div>

    <p v-if="saveError" class="src-msg bad" role="alert">
      保存失败：{{ saveError }}
      <el-button link type="primary" @click="flush">重试</el-button>
    </p>

    <div class="lists-head">
      <span class="lists-title">检测名单</span>
      <span class="lists-meta">共 {{ cfg.lists.length }} 份 · {{ total }} 个程序 · 名称可随时修改</span>
      <el-button class="lists-add" size="small" :disabled="loading" @click="addList">
        <Icon icon="line-md:plus" /><span>添加名单</span>
      </el-button>
    </div>

    <p v-if="loading" class="src-msg">正在读取名单…</p>
    <div v-else-if="!cfg.lists.length" class="lists-empty">
      <p>还没有检测名单。</p>
      <p>添加名单并选择程序后，素材即可读取窗口与前台状态。</p>
    </div>

    <div v-else class="lists">
      <div v-for="list in cfg.lists" :key="list.id" class="list-row">
        <div class="list-head">
          <button
            type="button"
            class="list-fold"
            :aria-expanded="isOpen(list.id)"
            :aria-label="isOpen(list.id) ? '收起名单' : '展开名单'"
            @click="toggle(list.id)"
          >
            <Icon :icon="isOpen(list.id) ? 'line-md:chevron-down' : 'line-md:chevron-right'" />
          </button>
          <el-input
            v-model="list.name"
            class="list-name"
            maxlength="24"
            aria-label="名单名称"
            placeholder="名单名称"
          />
          <span class="list-meta">{{ list.exe.length }} 个程序</span>
          <span class="list-id" :title="`名单标识：${list.id}`">{{ list.id }}</span>
          <el-button class="list-del" link type="danger" aria-label="删除名单" @click="deleting = list">
            <Icon icon="line-md:close" />
          </el-button>
        </div>
        <div v-show="isOpen(list.id)" class="list-body">
          <div class="exe-wrap">
            <span v-for="name in list.exe" :key="name" class="exe-chip">
              <span class="exe-name" :title="name">{{ name }}</span>
              <button type="button" class="exe-x" :aria-label="`移除 ${name}`" @click="removeExe(list, name)">
                <Icon icon="line-md:close" />
              </button>
            </span>
            <span v-if="!list.exe.length" class="exe-empty">尚未添加程序</span>
            <el-button class="exe-add" size="small" @click="openPicker(list)">添加程序</el-button>
          </div>
          <p class="list-note">名称可随时修改，名单标识保持不变；素材仍能照常读取。</p>
        </div>
      </div>
    </div>
  </el-card>

  <el-dialog
    :model-value="!!picking"
    :title="picking ? `添加程序到「${picking.name}」` : ''"
    width="440px"
    align-center
    @close="picking = null"
  >
    <div class="pick-tabs" role="tablist">
      <button
        type="button"
        role="tab"
        class="pick-tab"
        :class="{ on: tab === 'running' }"
        :aria-selected="tab === 'running'"
        @click="tab = 'running'"
      >运行中的程序</button>
      <button
        type="button"
        role="tab"
        class="pick-tab"
        :class="{ on: tab === 'manual' }"
        :aria-selected="tab === 'manual'"
        @click="tab = 'manual'"
      >手动输入</button>
    </div>

    <template v-if="tab === 'running'">
      <div class="pick-bar">
        <el-input v-model="query" clearable placeholder="搜索程序名或窗口标题" aria-label="搜索程序" />
        <el-button :loading="busy" @click="refreshCandidates">刷新</el-button>
      </div>
      <p v-if="!busy && candidates.length" class="pick-count">
        共 {{ candidates.length }} 个程序<template v-if="query.trim()">，匹配 {{ filtered.length }} 个</template>
      </p>
      <p v-if="candidateError" class="src-msg bad" role="alert">{{ candidateError }}</p>
      <p v-else-if="busy && !candidates.length" class="src-msg">正在读取运行中的程序…</p>
      <p v-else-if="!filtered.length" class="src-msg">没有可添加的程序。</p>
      <el-checkbox-group v-else v-model="picked" class="cand-list">
        <el-checkbox
          v-for="c in filtered"
          :key="c.exe.toLowerCase()"
          class="cand"
          :value="c.exe"
        >
          <span class="cand-title">{{ c.title || "后台进程" }}</span>
          <span class="cand-sub">
            {{ c.exe }}<template v-if="c.instances > 1"> · {{ c.instances }} 个实例</template>
          </span>
        </el-checkbox>
      </el-checkbox-group>
      <p class="pick-note">按 EXE 文件名保存；程序重启或多开时仍可匹配。</p>
    </template>

    <template v-else>
      <el-input
        v-model="manual"
        placeholder="例如 Game.exe"
        aria-label="程序文件名"
        @keyup.enter="confirmPick"
      />
      <p class="pick-note">只填写 EXE 文件名；粘贴完整路径时会自动截取文件名。</p>
    </template>

    <template #footer>
      <el-button @click="picking = null">取消</el-button>
      <el-button @click="browseExe">浏览 EXE</el-button>
      <el-button type="primary" @click="confirmPick">
        {{ tab === "manual" ? "添加" : `添加所选${picked.length ? `（${picked.length}）` : ""}` }}
      </el-button>
    </template>
  </el-dialog>

  <el-dialog
    :model-value="!!deleting"
    title="删除名单"
    width="360px"
    align-center
    @close="deleting = null"
  >
    <p class="dlg-text">确定删除「{{ deleting?.name }}」吗？</p>
    <p class="dlg-text">删除后素材将读不到该名单的状态，需要重新添加。</p>
    <template #footer>
      <el-button @click="deleting = null">取消</el-button>
      <el-button type="danger" @click="confirmDelete">删除</el-button>
    </template>
  </el-dialog>
</template>

<style scoped>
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
  padding: 2px 12px 10px;
}
.panel-head {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.panel-title {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--fg);
  font-size: 12.5px;
  font-weight: 600;
}
.panel-title :deep(svg) {
  color: var(--accent);
  font-size: 15px;
}
.head-sub {
  color: var(--sub);
  font-size: 11px;
  white-space: nowrap;
}
.head-save {
  margin-left: auto;
  flex: none;
  color: var(--sub);
  font-size: 11px;
}
.head-save.busy {
  color: var(--accent);
}
.head-save.bad {
  color: var(--danger);
}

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
.row-ctl :deep(.el-switch) {
  min-height: 26px;
}

.row-details {
  margin-top: 2px;
}
.row-details > summary {
  list-style: none;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-height: 26px;
  padding: 0 2px;
  color: var(--sub);
  font-size: 11px;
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
  margin: 2px 0;
  padding: 5px 0 5px 8px;
  border-left: 2px solid var(--line);
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.65;
}
.row-detail-body p {
  margin: 0;
}
.row-detail-body p + p {
  margin-top: 4px;
}

.src-msg {
  margin: 4px 0 0;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.5;
  overflow-wrap: anywhere;
}
.src-msg.bad {
  color: var(--danger);
}

.lists-head {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 10px 0 4px;
  padding-top: 8px;
  border-top: 1px solid var(--line);
}
.lists-title {
  color: var(--fg);
  font-size: 12px;
  font-weight: 500;
}
.lists-meta {
  color: var(--sub);
  font-size: 11px;
}
.lists-add {
  margin-left: auto;
}
.lists-empty {
  padding: 8px 10px;
  border: 1px dashed var(--line);
  border-radius: var(--r-ctl);
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.6;
}
.lists-empty p {
  margin: 0;
}

.lists {
  margin-top: 4px;
  border: 1px solid var(--line);
  border-radius: var(--r-ctl);
  overflow: hidden;
}
.list-row + .list-row {
  border-top: 1px solid var(--line);
}
.list-row {
  background: color-mix(in srgb, var(--panel) 90%, var(--btn));
}
.list-head {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 3px 8px;
}
.list-fold {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--sub);
  cursor: pointer;
}
.list-fold:hover {
  color: var(--fg);
  background: color-mix(in srgb, var(--accent) 8%, transparent);
}
.list-name {
  max-width: 190px;
}
.list-meta {
  color: var(--sub);
  font-size: 11px;
  white-space: nowrap;
}
.list-body {
  padding: 0 9px 7px 38px;
}
.list-note {
  margin: 4px 0 0;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}
.list-id {
  color: var(--sub);
  font-size: 10.5px;
  font-family: ui-monospace, SFMono-Regular, Consolas, monospace;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.list-del {
  margin-left: auto;
}
.exe-wrap {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  margin-top: 6px;
}
.exe-chip {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  max-width: 190px;
  padding: 1px 2px 1px 6px;
  border: 1px solid var(--line);
  border-radius: 10px;
  background: var(--btn);
  font-size: 11px;
}
.exe-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.exe-x {
  flex: none;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  padding: 0;
  border: none;
  border-radius: 50%;
  background: transparent;
  color: var(--sub);
  cursor: pointer;
}
.exe-x:hover {
  color: var(--danger);
  background: color-mix(in srgb, var(--danger) 12%, transparent);
}
.exe-empty {
  color: var(--sub);
  font-size: 11px;
}
.exe-add {
  margin-left: 2px;
}

.pick-tabs {
  display: flex;
  gap: 4px;
  margin-bottom: 8px;
  border-bottom: 1px solid var(--line);
}
.pick-tab {
  padding: 0 6px 6px;
  border: none;
  border-bottom: 2px solid transparent;
  background: transparent;
  color: var(--sub);
  font-size: 12px;
  cursor: pointer;
}
.pick-tab.on {
  border-bottom-color: var(--accent);
  color: var(--fg);
  font-weight: 500;
}
.pick-bar {
  display: flex;
  gap: 8px;
}
.cand-list {
  display: flex;
  flex-direction: column;
  max-height: min(300px, 46vh);
  margin-top: 4px;
  padding-right: 4px;
  overflow-y: auto;
  overscroll-behavior: contain;
}
.cand {
  height: auto;
  min-height: 34px;
  margin: 0;
  padding: 3px 0;
  align-items: flex-start;
}
.cand :deep(.el-checkbox__label) {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  line-height: 1.35;
}
.cand-title {
  color: var(--fg);
  font-size: 12px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.cand-sub {
  color: var(--sub);
  font-size: 11px;
}
.pick-count {
  margin: 6px 0 0;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.4;
}
.pick-note {
  margin: 8px 0 0;
  color: var(--sub);
  font-size: 11px;
  line-height: 1.5;
}
.dlg-text {
  margin: 0 0 6px;
  color: var(--fg);
  font-size: 12px;
  line-height: 1.5;
}
</style>
