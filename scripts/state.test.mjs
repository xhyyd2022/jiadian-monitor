import { test } from 'node:test';
import assert from 'node:assert/strict';
import { useSettings } from '../src/composables/useSettings.ts';
import { useOnline } from '../src/composables/useOnline.ts';
import { fetchLhwsState, restartLhwsState, lhwsState } from '../src/composables/useLhwsState.ts';

const api = {};
globalThis.window = { __TAURI_INTERNALS__: { invoke: async (cmd, args) => api[cmd](args) } };
const tick = () => new Promise(resolve => setImmediate(resolve));
const fail = () => { throw new Error('拒绝访问'); };
const defaults = { theme:'dark', devtools:false, silentStart:false, closeToTray:true,
  logging:true, logLevel:'info', highFps:false, fpsEnabled:false, fpsAdmin:false, hybridCompat:false, unitMode:'auto',
  unitCapacity:'', unitRate:'', unitTemp:'', unitDuration:'' };

test('设置读取残缺不回写，失败后可重新读取', async () => {
  const s = useSettings();
  api.settings_get = () => ({});
  await s.loadSettings();
  assert.equal(s.settingsReady.value, false);
  assert.match(s.settingsError.value, /不完整/);
  api.settings_get = () => defaults;
  await s.loadSettings();
  assert.equal(s.settingsReady.value, true);
});

test('保存失败回滚，重试重新提交失败值，保留后续独立修改', async () => {
  const s = useSettings();
  api.settings_get = () => defaults;
  await s.loadSettings();
  const writes = [];
  api.settings_set = ({ patch }) => { writes.push({...patch}); if (writes.length === 1) fail(); return patch; };
  s.highFps.value = true;
  s.logging.value = false;
  await tick();
  assert.equal(s.highFps.value, false);
  assert.equal(writes[1].highFps, false);
  assert.match(s.settingsError.value, /拒绝访问/);
  s.retrySave(); s.retrySave();
  await tick();
  assert.equal(writes.length, 3);
  assert.equal(writes[2].highFps, true);
  assert.equal(writes[2].logging, false);
  assert.equal(s.settingsError.value, '');
});

test('FPS 扩展开关不改变面板高刷，管理员设置失败单独回滚', async () => {
  const s = useSettings();
  api.settings_get = () => defaults;
  await s.loadSettings();
  const previousHighFps = s.highFps.value;
  api.settings_set = ({patch}) => patch.fpsAdmin ? fail() : patch;
  s.fpsEnabled.value = true;
  await tick();
  s.fpsAdmin.value = true;
  await tick();
  assert.equal(s.fpsAdmin.value, false);
  assert.equal(s.fpsEnabled.value, true);
  assert.equal(s.highFps.value, previousHighFps);
  assert.match(s.settingsError.value, /拒绝访问/);
});

test('自启动读取失败与写入失败可区分，写入失败恢复开关', async () => {
  const s = useSettings();
  api.autostart_get = fail;
  await s.loadAutostart();
  assert.equal(s.startupKnown.value, false);
  api.autostart_get = () => false;
  await s.loadAutostart();
  api.autostart_set = fail;
  s.autostart.value = true;
  await s.toggleAutostart();
  assert.equal(s.autostart.value, false);
  assert.match(s.startupError.value, /修改自启动失败/);
  assert.equal(s.startupBusy.value, false);
});

test('成功落盘后重扫失败，保留保存回执、删除结果和异常提示', async () => {
  const o = useOnline();
  api.online_list = () => null;
  api.online_save = ({urlV2}) => ({id:'demo', url_v2:urlV2, advanced:{enabled:true}});
  assert.equal(await o.save({id:null,title:'demo',urlV2:'https://example.org'}), 'demo');
  assert.equal(o.sources.value[0].url_v2, 'https://example.org');
  assert.equal(o.sources.value[0].advanced.enabled, true);
  assert.match(o.error.value, /格式异常/);
  api.online_delete = fail;
  await assert.rejects(o.remove('demo'), /拒绝访问/);
  assert.equal(o.sources.value.length, 1);
  api.online_delete = () => {};
  await o.remove('demo');
  assert.equal(o.sources.value.length, 0);
});

test('较早的检测迟到不能覆盖重启回执，异常格式不污染共享状态', async () => {
  const late = Promise.withResolvers();
  let calls = 0;
  api.lhws_state = () => { calls++; return late.promise; };
  const pending = Promise.all([fetchLhwsState(), fetchLhwsState()]);
  assert.equal(calls, 1);
  api.lhws_restart = () => ({installed:true,running:true,status:'running',statusText:'运行中'});
  await restartLhwsState();
  late.resolve({installed:false,running:false,status:'notInstalled',statusText:'未安装'});
  await pending;
  api.lhws_state = () => ({});
  await assert.rejects(fetchLhwsState(), /格式异常/);
  assert.equal(lhwsState.value.status, 'running');
});
