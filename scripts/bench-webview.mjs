// node scripts/bench-webview.mjs [auto off ...] (Windows desktop)
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
const cwd = fileURLToPath(new URL('../src-tauri/', import.meta.url));
const tmp = join(cwd, 'target', 'ui-test-temp');
mkdirSync(tmp, { recursive: true });
const modes = process.argv.slice(2);
const args = ['test', '--locked', '--offline', '--lib', '--features', 'webview-bench'];
for (const p of ['png','fdeflate','flate2','miniz_oxide','base64','jiadian-monitor','serde_json','tungstenite']) {
  args.push('--config', `profile.test.package.${p}.opt-level=3`);
}
args.push('--', '--ignored', '--nocapture', 'pipeline::gpu_tests::webview_ab');
for (const mode of modes.length ? modes : ['auto', 'off', 'off', 'auto']) {
  if (!['auto','off'].includes(mode)) throw Error('expected auto or off');
  const profile = mkdtempSync(join(tmp, 'webview-ab-'));
  try {
    writeFileSync(join(profile, 'jiadian-bench.marker'), '');
    const env = { ...process.env, TEMP: tmp, TMP: tmp, WEBVIEW2_USER_DATA_FOLDER: profile, JD_BENCH_GPU: mode };
    delete env.JIADIAN_CDP_PORT;
    delete env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS;
    const r = spawnSync('cargo', args, {cwd, env, stdio:'inherit', timeout:300000});
    if (r.status !== 0) throw r.error ?? Error(`cargo exit ${r.status}`);
  } finally {
    try { rmSync(profile,{recursive:true,force:true,maxRetries:10,retryDelay:150}); }
    catch { console.warn('Profile still in use:',profile); }
  }
}
