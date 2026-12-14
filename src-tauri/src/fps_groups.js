// 由 pull_js 注入本地素材。离屏 WebView 一直 hidden，按渲染会话和组的显式可见性暂停。
const groups = new Map();
// 在同一轮合并前过滤无效字段，避免一组的拼写错误使所有组收到 HTTP 400。
const knownFields = new Set(__FPS_FIELDS__);
let suspended = false;
const emit = (fn, data) => {
  try { Promise.resolve(fn(data)).catch(() => {}); } catch (_) { /* 隔离素材回调异常 */ }
};
function subscribe(id, options) {
  if (!id || typeof id !== 'string' || !options) throw new TypeError('Invalid group');
  const keys = [...new Set((options.fps || []).filter(k => knownFields.has(k)))];
  const group = { id, keys, data: options.onData, change: options.onWindow,
    active: true, revision: 0, since: null };
  groups.set(id, group);
  return {
    setVisible(value) {
      if (group.active === !!value) return;
      group.active = !!value;
      group.revision++;
      group.since = null;
    },
    dispose() { if (groups.get(id) === group) groups.delete(id); }
  };
}
const current = (g, rev) => !suspended && g.active && g.revision === rev && groups.get(g.id) === g;
window.jiadianGroups = { subscribe };
window.addEventListener('pagehide', () => {
  suspended = true;
  for (const g of groups.values()) { g.revision++; g.since = null; }
  window.__fps = null;
});
window.addEventListener('pageshow', () => { suspended = false; });
window.dispatchEvent(new CustomEvent('jiadian-groups-ready'));

const fpsUrl = '__BASE__/fps';
function fpsFields() {
  try {
    const r = JSON.parse(document.getElementById('fps-request')?.textContent || 'null');
    if (r?.enabled === false || !Array.isArray(r?.fields)) return [];
    return [...new Set(r.fields.filter(k => knownFields.has(k)))];
  } catch (_) { return []; }
}
// 整页声明与所有可见组共用一次请求。响应只向各自的接收者投影。
const project = (d, keys) => Object.fromEntries(keys.filter(k => Object.hasOwn(d, k)).map(k => [k, d[k]]));
// 以每轮开始时刻为基准；慢请求只保留一个在途任务，不追发错过的轮次。
function scheduleNext(fn, started) {
  const elapsed = performance.now() - started;
  setTimeout(fn, elapsed >= 1000 ? 1000 : Math.ceil(1000 - elapsed));
}
async function groupPush() {
  const started = performance.now();
  try {
    if (suspended) return;
    const cb = window.__setFps;
    const own = typeof cb === 'function' ? fpsFields() : [];
    const signature = JSON.stringify(own);
    if (signature !== JSON.stringify(window.__fpsRequest)) window.__fps = null;
    window.__fpsRequest = own;
    const targets = [...groups.values()].filter(g => g.active && g.keys.length && typeof g.data === 'function')
      .map(g => [g, g.revision]);
    if (!targets.length && !own.length) return;
    const fields = [...new Set([...own, ...targets.flatMap(([g]) => g.keys)])];
    const d = await post(fpsUrl, {fields, panel:panelId});
    if (!d || d.paused || suspended) { window.__fps = null; return; }
    if (own.length && cb === window.__setFps && signature === JSON.stringify(fpsFields())) {
      window.__fps = project(d, own);
      emit(cb, window.__fps);
    }
    for (const [g, rev] of targets) {
      if (current(g, rev)) emit(g.data, project(d, g.keys));
    }
  } finally { scheduleNext(groupPush, started); }
}
async function windowPush() {
  const started = performance.now();
  try {
    const targets = [...groups.values()].filter(g => !suspended && g.active && typeof g.change === 'function')
      .map(g => [g, g.revision]);
    if (!targets.length) return;
    const cursors = targets.map(([g]) => g.since).filter(n => n !== null);
    const since = cursors.length ? Math.min(...cursors) : null;
    const d = await post('__BASE__/fps/window', {since, panel:panelId});
    if (!d) return;
    for (const [g, rev] of targets) {
      if (!current(g, rev)) continue;
      if (d.paused) { g.since = null; continue; }
      if (g.since === null || d.reset || g.since > d.seq) {
        g.since = d.seq;
        emit(g.change, {...d.state, seq:d.seq, initial:true});
        continue;
      }
      for (const e of d.events) {
        if (!current(g, rev)) break;
        if (e.seq <= g.since) continue;
        g.since = e.seq;
        emit(g.change, {...e.state, seq:e.seq, initial:false});
      }
    }
  } finally { scheduleNext(windowPush, started); }
}
setTimeout(groupPush, 100);
setTimeout(windowPush, 175);
