<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { Icon } from "@iconify/vue";
import { hasExt, extTitle } from "../extFlags";
import { ElButton, ElCard, ElForm, ElFormItem, ElInput, ElTag } from "element-plus";
import { useOnline, usesAdvanced, type OnlineSource } from "../composables/useOnline";
import { paneIn } from "../motion";

const emit = defineEmits<{
  /** 选中某个在线素材并回首页应用 */
  applyOnline: [id: string];
}>();

// 在线素材：内嵌在「素材 → 在线素材」单层标签里。
// 列表态只显示工具栏 + 列表（或空态）+ 折叠使用说明；编辑态整页切换成表单，
// 表单操作区固定在卡片底部，滚动字段时「取消 / 保存」始终可达。
// 逻辑与原实现一致：列表来自 useOnline 的共享状态，保存/删除后首页下拉同步刷新。
const { sources, loading, loaded, error, dirLabel, refresh, loadDir, save, remove, openDir } =
  useOnline();

type View = "list" | "edit";
const view = ref<View>("list");
/// 正在编辑的 slug；null = 新建
const editId = ref<string | null>(null);
const title = ref("");
const description = ref("");
const v1p = ref("");
const v2 = ref("");

/// 字段级校验（就地显示在对应输入框下）
const titleError = ref("");
const descError = ref("");
const v1pError = ref("");
const v2Error = ref("");
/// 组级校验：V1P / V2 全空
const urlGroupError = ref("");

/// 是否点过「保存」：只有点过之后才显示整表校验摘要，避免一进来就报错。
const saveAttempted = ref(false);
/// 整表校验摘要（字段下另有具体红字；这里保证滚动时也能看到“为什么没保存”）
const formSummary = computed(() => {
  if (!saveAttempted.value) return "";
  const missing: string[] = [];
  if (titleError.value) missing.push("标题");
  if (urlGroupError.value || v1pError.value || v2Error.value) missing.push("页面地址");
  if (descError.value) missing.push("描述");
  if (!missing.length) return "";
  return `无法保存：请先补全${missing.join("、")}。`;
});
/// 表单底部常驻提示（保存失败 / 删除确认）
const formMsg = ref("");
const formBad = ref(false);
const saving = ref(false);
const deleting = ref(false);
/// 删除两段式：第一次点只把文案变成「确认删除」，第二次才真删
const confirmDelete = ref(false);
let deleteTimer: number | undefined;
function resetDelete(): void {
  clearTimeout(deleteTimer);
  if (!confirmDelete.value) return;
  confirmDelete.value = false;
  formMsg.value = "";
  formBad.value = false;
}
watch([title, description, v1p, v2], resetDelete);
/// 列表页常驻的一行提示（操作结果）
const listMsg = ref("");
const listBad = ref(false);
let listTimer: number | undefined;
/// 折叠的「使用说明」（默认收起，不压过主操作）
const helpOpen = ref(false);

const titleInput = ref<{ focus: () => void } | null>(null);
const v1pInput = ref<{ focus: () => void } | null>(null);
const v2Input = ref<{ focus: () => void } | null>(null);

const busy = computed(() => saving.value || deleting.value);
/// el-form 的 model（字段本身用 ref 绑定，这里只给表单一个响应式模型）
const formModel = computed(() => ({
  title: title.value,
  description: description.value,
  url_v1p: v1p.value,
  url_v2: v2.value,
}));

function flash(msg: string, bad = false): void {
  listMsg.value = msg;
  listBad.value = bad;
  clearTimeout(listTimer);
  listTimer = window.setTimeout(() => {
    listMsg.value = "";
    listBad.value = false;
  }, bad ? 6000 : 2200);
}

function clearFieldErrors(): void {
  titleError.value = "";
  descError.value = "";
  v1pError.value = "";
  v2Error.value = "";
  urlGroupError.value = "";
}

function clearForm(): void {
  title.value = "";
  description.value = "";
  v1p.value = "";
  v2.value = "";
  formMsg.value = "";
  formBad.value = false;
  confirmDelete.value = false;
  saveAttempted.value = false;
  clearFieldErrors();
}

const listEl = ref<HTMLElement>();
const rootEl = ref<HTMLElement>();
let returnId: string | null = null;
let returnScroll = 0;
watch(view, (mode) => {
  if (mode === 'edit') {
    returnId = editId.value;
    returnScroll = listEl.value?.scrollTop ?? 0;
  }
  void nextTick(() => {
    if (mode !== view.value || !rootEl.value?.getClientRects().length) return;
    paneIn(rootEl.value, 4);
    if (mode === 'edit') return titleInput.value?.focus();
    const list = listEl.value;
    if (list) list.scrollTop = returnScroll;
    const item = Array.from(list?.querySelectorAll<HTMLButtonElement>('.online-item') ?? [])
      .find(button => button.dataset.id === returnId);
    const target = item ?? rootEl.value.querySelector<HTMLButtonElement>('button:not(:disabled)');
    target?.focus({ preventScroll: true });
    item?.scrollIntoView({ block: 'nearest' });
  });
});

function startNew(): void {
  editId.value = null;
  clearForm();
  view.value = "edit";

}

function startEdit(src: OnlineSource): void {
  editId.value = src.id;
  title.value = src.title;
  description.value = src.description;
  v1p.value = src.url_v1p || "";
  v2.value = src.url_v2 || "";
  formMsg.value = "";
  formBad.value = false;
  confirmDelete.value = false;
  saveAttempted.value = false;
  clearFieldErrors();
  view.value = "edit";
}

function cancelEdit(): void {
  if (busy.value) return;
  view.value = "list";
  editId.value = null;
  formMsg.value = "";
  formBad.value = false;
  confirmDelete.value = false;
  saveAttempted.value = false;
  clearFieldErrors();
}

/// 与后端同规则的本地预校验（只做即时提示，最终仍以后端校验为准）：
/// https:// 任意站点；http:// 仅限本机/局域网地址；不允许带账号密码。
/// 本机/局域网地址判定：localhost、.local、127.x、10.x、172.16-31.x、192.168.x、169.254.x、
/// ::1、fc00::/7、fe80::/10。与后端 `online::is_private_host` 保持一致。
function isPrivateHost(hostname: string): boolean {
  const h = hostname.replace(/^\[|\]$/g, "").toLowerCase();
  if (h === "localhost" || h.endsWith(".local")) return true;
  if (h === "::1") return true;
  const v4 = h.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (v4) {
    const [a, b] = [Number(v4[1]), Number(v4[2])];
    if (a === 127 || a === 10) return true;
    if (a === 172 && b >= 16 && b <= 31) return true;
    if (a === 192 && b === 168) return true;
    if (a === 169 && b === 254) return true;
    return false;
  }
  // URL.hostname 已规范化 IPv6；要求完整首段和冒号，避免误判同前缀域名。
  return /^(?:f[cd][0-9a-f]{2}|fe[89ab][0-9a-f]):/.test(h);
}

function urlIssue(value: string): string {
  const raw = value.trim();
  if (!raw) return "";
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return "格式不对（例：https://example.com/panel/）";
  }
  if (url.username || url.password) return "不能带账号密码";
  if (url.protocol === "https:") return "";
  if (url.protocol === "http:" && isPrivateHost(url.hostname)) return "";
  return "http:// 仅支持本机或局域网地址（如 http://192.168.1.10:3002/）";
}

/// 标题 / 描述的单字段校验：失焦时立刻反馈，不只等点保存。
function checkTitle(): void {
  const trimmed = title.value.trim();
  if (!trimmed) titleError.value = "请填写标题";
  else if (trimmed.length > 40) titleError.value = "标题最多 40 个字";
  else titleError.value = "";
}
function checkDescription(): void {
  if (description.value.length > 2000) descError.value = "描述最多 2000 个字";
  else descError.value = "";
}
function checkUrl(which: "v1p" | "v2"): void {
  const target = which === "v1p" ? v1p : v2;
  const issue = urlIssue(target.value);
  if (which === "v1p") v1pError.value = issue;
  else v2Error.value = issue;
}
/// 输入时清掉对应字段错误；任一尺寸有内容就撤销“至少填一个”的组级提示。
function onUrlInput(which: "v1p" | "v2"): void {
  if (which === "v1p") v1pError.value = "";
  else v2Error.value = "";
  urlGroupError.value = "";
}

/// 保存前统一校验：全空 → 组级提示 + 聚焦 V1P；无效 URL → 对应字段报错并聚焦。
function validateForSave(): boolean {
  saveAttempted.value = true;
  clearFieldErrors();
  checkTitle();
  checkDescription();
  const a = v1p.value.trim();
  const b = v2.value.trim();
  if (!a && !b) {
    urlGroupError.value = "至少填写一种尺寸的页面地址（V1P 或 V2）";
  } else {
    if (a) v1pError.value = urlIssue(a);
    if (b) v2Error.value = urlIssue(b);
  }
  const ok = !titleError.value && !descError.value && !urlGroupError.value && !v1pError.value && !v2Error.value;
  if (titleError.value) titleInput.value?.focus();
  else if (urlGroupError.value || v1pError.value) v1pInput.value?.focus();
  else if (v2Error.value) v2Input.value?.focus();
  return ok;
}

async function saveForm(): Promise<void> {
  if (busy.value) return;
  resetDelete();
  if (!validateForSave()) return;
  saving.value = true;
  formMsg.value = "正在保存…";
  formBad.value = false;
  try {
    returnId = await save({
      id: editId.value,
      title: title.value.trim(),
      description: description.value,
      urlV1p: v1p.value.trim(),
      urlV2: v2.value.trim(),
    });
    // 保存成功：composable 已刷新共享列表 → 这里回列表即可（首页在线下拉也同步更新）
    view.value = "list";
    editId.value = null;
    formMsg.value = "";
    flash("已保存");
  } catch (e) {
    formMsg.value = `保存失败：${e}`;
    formBad.value = true;
  } finally {
    saving.value = false;
  }
}

async function deleteItem(): Promise<void> {
  if (!editId.value || busy.value) return;
  if (!confirmDelete.value) {
    confirmDelete.value = true;
    deleteTimer = window.setTimeout(resetDelete, 5000);
    formMsg.value = "请在 5 秒内再次点击确认删除，删除后无法恢复。";
    formBad.value = true;
    return;
  }
  resetDelete();
  deleting.value = true;
  formMsg.value = "正在删除…";
  formBad.value = false;
  try {
    await remove(editId.value);
    view.value = "list";
    editId.value = null;
    confirmDelete.value = false;
    flash("已删除");
  } catch (e) {
    formMsg.value = `删除失败：${e}`;
    formBad.value = true;
  } finally {
    deleting.value = false;
  }
}

/// 手动重扫 `online/`（手改 TOML 后靠它）
async function reload(): Promise<void> {
  listMsg.value = "";
  listBad.value = false;
  await refresh();
}

async function openFolder(): Promise<void> {
  try {
    await openDir();
  } catch (e) {
    flash(`打开目录失败：${e}`, true);
  }
}

/// 描述在列表里只显示第一行（留空时不占副行，保持和本地素材一样清爽）
function firstLine(value: string): string {
  return value.split(/\r?\n/)[0]?.trim() || "";
}

/// 行内「应用」：选中该在线素材并跳回首页（由 App 的 @apply-online 完成选择+切页）
function applySource(s: OnlineSource): void {
  emit("applyOnline", s.id);
}

onMounted(() => {
  // 首次进入（组件一开始是隐藏的）先把 `online/` 扫一遍；已加载过就只补目录标签
  if (loaded.value) void loadDir();
  else void refresh();
});
onUnmounted(() => {
  clearTimeout(listTimer);
  clearTimeout(deleteTimer);
});
</script>

<template>
  <div ref="rootEl" class="online-materials">
    <!-- ============ 列表态 ============ -->
    <template v-if="view === 'list'">
      <el-card shadow="never" class="panel online-card">
        <template #header>
          <div class="panel-head">
            <span class="panel-title"><Icon icon="line-md:cloud-alt-download" /><span>已添加素材</span></span>
            <span class="count">{{ loading ? "…" : sources.length }}</span>
            <span class="grow"></span>
            <div class="head-actions">
              <el-button v-if="sources.length" type="primary" @click="startNew">
                <Icon icon="line-md:edit" /><span>新建在线素材</span>
              </el-button>
              <el-button :disabled="loading" @click="reload">
                <Icon icon="line-md:backup-restore" /><span>刷新</span>
              </el-button>
              <el-button @click="openFolder">
                <Icon icon="line-md:folder" /><span>打开目录</span>
              </el-button>
            </div>
          </div>
        </template>

        <div class="online-body">
          <template v-if="sources.length">
            <p class="list-hint">
              填一个网页地址就能让小屏显示在线面板，V1P / V2 至少填一个。
              位置：<code>{{ dirLabel || "online/" }}</code>
            </p>
            <p v-if="listMsg || error" class="msg" :class="{ bad: listBad || !!error, ok: !listBad && !error && !!listMsg }">
              {{ error && listMsg && !listBad ? `${listMsg}，但列表刷新失败，请手动刷新` : listMsg || error }}
            </p>
            <div class="online-table">
              <div class="online-thead" aria-hidden="true">
                <span>名称与描述</span>
                <span>适用尺寸</span>
                <span class="th-act">操作</span>
              </div>
              <div ref="listEl" class="online-list">
                <div
                  v-for="s in sources"
                  :key="s.id"
                  class="online-row"
                >
                  <div class="oi-body" :title="`${s.title} · ${s.id}.toml`">
                    <span class="oi-title">
                      {{ s.title }}
                      <Icon
                        v-if="hasExt({ advanced: usesAdvanced(s.advanced) })"
                        icon="line-md:alert"
                        class="adv-flag"
                        :title="extTitle({ advanced: usesAdvanced(s.advanced) })"
                        aria-label="警告标志：该素材采用了进阶数据"
                      />
                    </span>
                    <span v-if="firstLine(s.description)" class="oi-desc">{{ firstLine(s.description) }}</span>
                  </div>
                  <div class="oi-tags">
                    <span class="size-slot">
                      <el-tag
                        v-if="s.url_v2"
                        size="small"
                        type="warning"
                        effect="plain"
                        :title="s.url_v2"
                      >
                        V2 320×240
                      </el-tag>
                    </span>
                    <span class="size-slot">
                      <el-tag
                        v-if="s.url_v1p"
                        size="small"
                        type="success"
                        effect="plain"
                        :title="s.url_v1p"
                      >
                        V1P 320×170
                      </el-tag>
                    </span>
                  </div>
                  <div class="oi-acts">
                    <el-button
                      text
                      class="act-apply"
                      :disabled="loading"
                      :title="`选中「${s.title}」并回首页应用`"
                      :aria-label="`应用在线素材 ${s.title}`"
                      @click="applySource(s)"
                    >
                      <Icon icon="line-md:play" /><span>应用</span>
                    </el-button>
                    <el-button
                      text
                      class="online-item act-edit"
                      :data-id="s.id"
                      :disabled="loading"
                      :title="`编辑「${s.title}」（${s.id}.toml）`"
                      :aria-label="`编辑在线素材 ${s.title}`"
                      @click="startEdit(s)"
                    >
                      <Icon icon="line-md:edit" />
                    </el-button>
                  </div>
                </div>
              </div>
            </div>
          </template>

          <div v-else-if="loading" class="online-empty" role="status">正在读取在线素材…</div>
          <div v-else class="online-empty">
            <p v-if="listMsg" role="status" class="msg" :class="{ bad: listBad, ok: !listBad }">{{ listMsg }}</p>
            <Icon :icon="error ? 'line-md:close-circle' : 'line-md:cloud-alt-download'" class="online-empty-ic" />
            <p class="online-empty-t">{{ error ? "读取在线素材失败" : "还没有在线素材" }}</p>
            <p class="online-empty-s">
              {{ error || "填一个网页地址就能让小屏显示在线面板，V1P / V2 至少填一个。" }}
            </p>
            <el-button v-if="!error" type="primary" @click="startNew">
              <Icon icon="line-md:edit" /><span>新建在线素材</span>
            </el-button>
            <el-button v-else :disabled="loading" @click="reload">
              <Icon icon="line-md:backup-restore" /><span>重新读取</span>
            </el-button>
          </div>
        </div>
      </el-card>

      <!-- 使用说明：默认收起，不压过列表与主操作 -->
      <section class="help-fold" :class="{ open: helpOpen }">
        <button
          type="button"
          class="help-head"
          :aria-expanded="helpOpen"
          aria-controls="online-help-body"
          @click="helpOpen = !helpOpen"
        >
          <Icon icon="line-md:list" class="help-ic" />
          <span class="help-title">使用说明</span>
          <span class="help-sub">在线页面如何被首页使用、缺失尺寸与数据来源</span>
          <span class="chev" aria-hidden="true">›</span>
        </button>
        <div class="help-fold-grid" :aria-hidden="!helpOpen" :inert="!helpOpen">
          <div id="online-help-body" class="help-body">
            <ol class="notes">
              <li>V1P（320×170）和 V2（320×240）各填一个网址，只填一个也可以。</li>
              <li>保存后去「首页」，切到「在线素材」选中就能显示。</li>
              <li>在线网页需要自己读取电脑数据（<code>http://127.0.0.1:8766</code>）。</li>
              <li>只添加你信任的网址，不要填带账号密码的链接。</li>
              <li>如果你手动改了 <code>online/</code> 里的文件，点「刷新」即可更新。</li>
            </ol>
          </div>
        </div>
      </section>
    </template>

    <!-- ============ 编辑态：整页表单，操作区固定在底部 ============ -->
    <el-card v-else shadow="never" class="panel form-card">
      <template #header>
        <div class="panel-head">
          <el-button text class="back-btn" title="返回在线素材列表" :disabled="busy" @click="cancelEdit">
            <Icon icon="line-md:rotate-90" /><span>返回列表</span>
          </el-button>
          <span class="panel-title">
            <Icon :icon="editId ? 'line-md:edit' : 'line-md:cloud-alt-download'" />
            <span>{{ editId ? "编辑在线素材" : "新建在线素材" }}</span>
          </span>
          <el-tag v-if="editId" size="small" effect="plain" type="info">{{ editId }}</el-tag>
        </div>
      </template>

      <div class="form-body">
        <p v-if="formSummary" class="form-alert" role="alert">
          <Icon icon="line-md:close-circle" /><span>{{ formSummary }}</span>
        </p>
        <el-form :model="formModel" label-position="top" class="online-form" @submit.prevent>
          <el-form-item :error="titleError">
            <template #label>
              <span class="flabel">标题<span class="req">*</span><span class="cnt">{{ title.trim().length }}/40</span></span>
            </template>
            <el-input
              ref="titleInput"
              v-model="title"
              aria-label="素材标题"
              autocomplete="off"
              maxlength="40"
              placeholder="例如：天气面板"
              :disabled="busy"
              @input="titleError = ''"
              @blur="checkTitle"
            />
          </el-form-item>

          <el-form-item :error="descError">
            <template #label>
              <span class="flabel">描述<span class="cnt">{{ description.length }}/2000</span></span>
            </template>
            <el-input
              v-model="description"
              type="textarea"
              aria-label="素材描述"
              autocomplete="off"
              :rows="2"
              maxlength="2000"
              placeholder="可留空，仅用于界面展示"
              :disabled="busy"
              @input="descError = ''"
              @blur="checkDescription"
            />
          </el-form-item>

          <div class="url-group">
            <div class="group-head">
              <span class="group-title">页面地址：至少填写一种尺寸</span>
            </div>
            <p class="group-hint">只填一种尺寸也可以保存；留空表示该尺寸没有可用页面。</p>

            <div class="form-grid">
              <el-form-item :error="v1pError">
                <template #label>
                  <span class="flabel">V1P（320×170）</span>
                </template>
                <el-input
                  ref="v1pInput"
                  v-model="v1p"
                  aria-label="V1P 页面地址"
                  autocomplete="off"
                  spellcheck="false"
                  placeholder="https://example.com/panel/v1p/"
                  :disabled="busy"
                  @input="onUrlInput('v1p')"
                  @blur="checkUrl('v1p')"
                />
              </el-form-item>

              <el-form-item :error="v2Error">
                <template #label>
                  <span class="flabel">V2（320×240）</span>
                </template>
                <el-input
                  ref="v2Input"
                  v-model="v2"
                  aria-label="V2 页面地址"
                  autocomplete="off"
                  spellcheck="false"
                  placeholder="https://example.com/panel/v2/"
                  :disabled="busy"
                  @input="onUrlInput('v2')"
                  @blur="checkUrl('v2')"
                />
              </el-form-item>
            </div>

            <p v-if="urlGroupError" class="group-err" role="alert">
              <Icon icon="line-md:close-circle" /><span>{{ urlGroupError }}</span>
            </p>
            <p class="hint">
              公网请用 <code>https://</code>，局域网可用 <code>http://</code>（如 <code>http://192.168.1.10:3002/</code>），不要带账号密码。
            </p>
          </div>
        </el-form>
      </div>

      <div class="form-foot">
        <p v-if="formMsg" role="status" class="msg" :class="{ bad: formBad }">{{ formMsg }}</p>
        <div class="foot-actions">
          <el-button
            v-if="editId"
            type="danger"
            plain
            :loading="deleting"
            :disabled="busy"
            @click="deleteItem"
          >
            {{ confirmDelete ? "确认删除" : "删除" }}
          </el-button>
          <span class="grow"></span>
          <el-button :disabled="busy" @click="cancelEdit">取消</el-button>
          <el-button type="primary" :loading="saving" :disabled="busy" @click="saveForm">保存</el-button>
        </div>
      </div>
    </el-card>
  </div>
</template>

<style scoped>
.online-materials {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: var(--sp-3);
}
.online-materials :deep(.el-button) {
  gap: 5px;
}
.grow {
  flex: 1;
  min-width: 4px;
}
.head-actions {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
}
.count {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 20px;
  height: 18px;
  padding: 0 6px;
  border-radius: 999px;
  background: var(--btn);
  color: var(--sub);
  font-size: 11px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}

/* ---------- 列表（与本地素材 theme-table 风格一致） ---------- */
.online-card {
  flex: 0 1 auto;
  min-height: 200px;
  display: flex;
  flex-direction: column;
  margin: 0;
}
.online-card :deep(.el-card__body) {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  padding-top: 8px;
}
.online-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}
.list-hint {
  flex: none;
  margin: 0 0 6px;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.5;
}
.msg {
  flex: none;
  min-height: 16px;
  margin: 2px 0;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.45;
  overflow-wrap: anywhere;
}
.msg.bad {
  color: var(--danger);
}
.msg.ok {
  color: var(--ok);
}
.online-table {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  border: 1px solid var(--line);
  border-radius: var(--r-ctl);
  overflow: hidden;
}
.online-thead,
.online-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 196px 92px;
  align-items: center;
  gap: var(--sp-3);
  padding: 0 10px;
}
.online-thead {
  flex: none;
  height: 26px;
  border-bottom: 1px solid var(--line);
  background: color-mix(in srgb, var(--btn) 60%, transparent);
  color: var(--sub);
  font-size: 11.5px;
}
.th-act {
  text-align: right;
}
.online-list {
  flex: 1;
  min-height: 0;
  overflow: auto;
}
.online-row {
  min-height: 44px;
  padding-top: 5px;
  padding-bottom: 5px;
  border-bottom: 1px solid var(--line);
  transition: background-color var(--dur-fast) var(--ease-out);
}
.online-row:last-child {
  border-bottom: none;
}
.online-row:hover {
  background: color-mix(in srgb, var(--btn) 55%, transparent);
}
.oi-body {
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 1px;
}
.oi-title {
  color: var(--fg);
  font-size: 13px;
  font-weight: 600;
  line-height: 1.25;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.oi-desc {
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.3;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.oi-tags {
  display: grid;
  grid-template-columns: 92px 100px;
  align-items: center;
  gap: 4px;
  min-width: 0;
}
.size-slot {
  display: flex;
  align-items: center;
  min-width: 0;
}
.oi-tags :deep(.el-tag) {
  flex: none;
}
.oi-acts {
  justify-self: end;
  display: flex;
  align-items: center;
  gap: 2px;
}
.oi-acts :deep(.el-button) {
  margin: 0;
  height: 26px;
  min-width: 26px;
  padding: 0 5px;
}
.act-apply {
  color: var(--accent);
}
.act-edit {
  color: var(--sub);
}
.act-edit:hover {
  color: var(--fg);
}

/* 空态：居中标题 + 一句说明 + 主按钮 */
.online-empty {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 16px 24px;
  text-align: center;
}
.online-empty-ic {
  font-size: 28px;
  color: var(--sub);
}
.online-empty-t {
  margin: 0;
  color: var(--fg);
  font-size: 13px;
  font-weight: 600;
}
.online-empty-s {
  margin: 0 0 4px;
  max-width: 420px;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.55;
}

/* ---------- 使用说明折叠 ---------- */
.help-fold {
  flex: none;
  border: 1px solid var(--line);
  border-radius: var(--r-card);
  background: var(--panel-bg);
  overflow: hidden;
}
.help-head {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  width: 100%;
  min-height: 36px;
  touch-action: manipulation;
  -webkit-tap-highlight-color: transparent;
  padding: 4px 12px;
  border: none;
  background: transparent;
  color: var(--fg);
  text-align: left;
  cursor: pointer;
}
.help-head:hover {
  background: color-mix(in srgb, var(--btn) 55%, transparent);
}
.help-head:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.help-ic {
  flex: none;
  color: var(--sub);
  font-size: 15px;
}
.help-title {
  flex: none;
  color: var(--fg);
  font-size: 12.5px;
  font-weight: 600;
}
.help-sub {
  flex: 1;
  min-width: 0;
  color: var(--sub);
  font-size: 11.5px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.chev {
  flex: none;
  color: var(--sub);
  font-size: 16px;
  line-height: 1;
  transform: rotate(90deg);
  transition: transform var(--dur-mid) var(--ease-out);
}
.help-fold.open .chev {
  transform: rotate(-90deg);
}
.help-fold-grid {
  display: grid;
  grid-template-rows: 0fr;
  opacity: 0;
  transition: grid-template-rows 220ms var(--ease-out), opacity 160ms var(--ease-out);
}
.help-fold.open .help-fold-grid {
  grid-template-rows: 1fr;
  opacity: 1;
}
.help-body {
  overflow: hidden;
  min-height: 0;
  padding: 0 12px 0 39px;
  border-top: 1px dashed transparent;
  transition: padding var(--dur-mid) var(--ease-out), border-color var(--dur-fast) var(--ease-out);
}
.help-fold.open .help-body {
  padding: 2px 12px 10px 39px;
  border-top-color: var(--line);
}
.notes {
  margin: 6px 0 0;
  padding-left: 16px;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.55;
}
.notes li + li {
  margin-top: 2px;
}

/* ---------- 编辑表单 ---------- */
.form-card {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  margin: 0;
}
.form-card :deep(.el-card__body) {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  padding: 0;
}
.back-btn {
  color: var(--sub);
  padding: 0 4px;
}
.back-btn:hover {
  color: var(--fg);
}
.form-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  /* 底部多留出固定操作区的高度：滚到底时最后一段说明不会被「取消 / 保存」压住 */
  padding: 8px 12px 58px;
}
.form-alert {
  display: flex;
  align-items: center;
  gap: 5px;
  margin: 0 0 8px;
  padding: 5px 8px;
  border: 1px solid color-mix(in srgb, var(--danger) 40%, var(--line));
  border-radius: var(--r-ctl);
  background: color-mix(in srgb, var(--danger) 9%, var(--panel));
  color: var(--fg);
  font-size: 11.5px;
  line-height: 1.45;
}
.form-alert svg {
  flex: none;
  color: var(--danger);
}
.online-form :deep(.el-form-item) {
  margin-bottom: 8px;
}
/* EP 默认把错误文字 absolute 定位到输入框下方，会和下一字段标签重叠；
   这里改成参与布局的块级错误行，item 自动长高。 */
.online-form :deep(.el-form-item__error) {
  position: static;
  padding-top: 2px;
  line-height: 1.4;
  font-size: 11px;
}
.online-form :deep(.el-form-item__label) {
  height: auto;
  line-height: 16px;
  padding: 0 0 3px;
  color: var(--sub);
  font-size: 11.5px;
}
.flabel {
  display: flex;
  align-items: center;
  gap: 4px;
  width: 100%;
}
.req {
  color: var(--danger);
}
.cnt {
  margin-left: auto;
  color: var(--sub);
  font-size: 10.5px;
}
.form-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 0 10px;
}
.url-group {
  margin: 2px 0 4px;
  padding: 8px 10px 2px;
  border: 1px solid var(--line);
  border-radius: var(--r-ctl);
  background: color-mix(in srgb, var(--btn) 45%, transparent);
}
.group-head {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  min-width: 0;
}
.group-title {
  color: var(--fg);
  font-size: 12.5px;
  font-weight: 600;
}
.group-req {
  margin-left: auto;
  color: var(--sub);
  font-size: 11px;
  white-space: nowrap;
}
.group-hint {
  margin: 3px 0 4px;
  color: var(--sub);
  font-size: 11.5px;
  line-height: 1.45;
}
.group-err {
  display: flex;
  align-items: center;
  gap: 4px;
  margin: 0 0 6px;
  color: var(--danger);
  font-size: 11.5px;
  line-height: 1.45;
}
.form-foot {
  flex: none;
  padding: 6px 12px 10px;
  border-top: 1px solid var(--line);
  background: var(--panel-bg);
}
.form-foot .msg {
  margin: 0 0 2px;
}
.foot-actions {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
}
.foot-actions :deep(.el-button) {
  margin: 0;
}

/* ---------- 通用内联 ---------- */
code {
  padding: 0 3px;
  border-radius: 4px;
  background: var(--btn);
  color: var(--fg);
  font-family: ui-monospace, "Cascadia Mono", Consolas, monospace;
  font-size: 10.5px;
}

/* 扩展功能警告标志：直接用内置 line-md:alert 图标 */
.adv-flag {
  display: inline-block;
  margin-left: 5px;
  color: var(--warn);
  font-size: 12px;
  vertical-align: -2px;
}
</style>
