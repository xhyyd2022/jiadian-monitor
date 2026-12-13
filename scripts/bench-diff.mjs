// npm run bench:diff [-- <trusted-local-commit>]. Compiles both implementations with one rustc.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
const cwd = fileURLToPath(new URL('../', import.meta.url));
const git = (...args) => execFileSync('git', args, {cwd, encoding:'utf8'}).trim();
const base = git('rev-parse', '--verify', '--end-of-options', `${process.argv[2] ?? 'c42b552'}^{commit}`);
const path = git('ls-files', '--full-name', 'src-tauri/src/diff.rs');
const dir = mkdtempSync(join(tmpdir(), 'jiadian-bench-'));
try {
  const baseline = join(dir,'baseline.rs');
  const bin = join(dir, process.platform === 'win32' ? 'bench.exe' : 'bench');
  writeFileSync(baseline, git('show', `${base}:${path}`));
  const main = join(dir, 'main.rs');
  writeFileSync(main, `mod baseline;\n#[path=${JSON.stringify(join(cwd,'src-tauri/src/diff.rs'))}] mod candidate;\ninclude!(${JSON.stringify(join(cwd,'scripts/bench-diff.rs'))});`);
  console.log('baseline:', base, execFileSync('rustc',['-V'],{encoding:'utf8'}).trim());
  execFileSync('rustc',['--edition=2021','-O',main,'-o',bin],{cwd,stdio:'inherit'});
  execFileSync(bin,[],{cwd,stdio:'inherit'});
} finally { rmSync(dir, {recursive:true,force:true}); }
