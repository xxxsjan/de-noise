import { spawnSync, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline/promises';
import { fileURLToPath } from 'node:url';
import {
  applyVersion,
  clearVersionBackup,
  createVersionBackup,
  isValidVersion,
  nextVersion,
  readCurrentVersion,
  readVersionBackup,
  restoreVersionBackup,
} from './version.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const isWindows = process.platform === 'win32';

function parseArgs(argv) {
  const opts = { mode: 'bundle', version: null, bump: true };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--mode') {
      i += 1;
      opts.mode = argv[i];
      if (opts.mode !== 'single' && opts.mode !== 'bundle') {
        throw new Error(`invalid --mode: ${opts.mode} (expected "single" or "bundle")`);
      }
    } else if (arg === '--version') {
      i += 1;
      opts.version = argv[i] ?? '';
      if (!isValidVersion(opts.version)) throw new Error(`invalid --version: ${opts.version}`);
    } else if (arg === '--no-bump') {
      opts.bump = false;
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }
  return opts;
}

function run(cmd, args, opts = {}) {
  const result = spawnSync(cmd, args, { cwd: root, stdio: 'inherit', ...opts });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${cmd} failed (exit ${result.status})`);
}

function ask(question) {
  const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
  return rl.question(question).then(
    (answer) => {
      rl.close();
      return answer.trim();
    },
    () => {
      rl.close();
      return '';
    }
  );
}

async function promptVersion(current) {
  const patch = nextVersion(current, 'patch');
  if (!patch) {
    console.log(`当前版本号：${current}`);
    console.log('当前版本不是 x.y.z，跳过版本号升级');
    return null;
  }
  const answer = await ask(`是否升级版本号 ${current} → ${patch}？[y/N]：`);
  return /^y/i.test(answer) ? patch : null;
}

async function resolveLeftoverBackup() {
  const backup = readVersionBackup(root);
  if (!backup) return;
  console.warn(`检测到上次打包未正常结束：${backup.from} → ${backup.to}（${backup.createdAt}）`);
  let restore = true;
  if (process.stdin.isTTY) {
    const answer = await ask(`版本号回退到 ${backup.from} 吗？[Y/n]：`);
    restore = !/^n/i.test(answer);
  } else {
    console.warn('非交互环境，自动回退');
  }
  if (restore) {
    const restored = restoreVersionBackup(root);
    console.log(`版本号已回退到 ${restored.from}`);
  } else {
    clearVersionBackup(root);
    console.warn('保留当前版本号，备份已清除');
  }
}

function installSignalHandlers() {
  const handler = (signal) => {
    try {
      const backup = restoreVersionBackup(root);
      if (backup) console.error(`\n收到 ${signal}，版本号已回退到 ${backup.from}`);
    } catch {
      // 备份不可读时无法回退，保留现场交给下次启动处理
    }
    process.exit(signal === 'SIGINT' ? 130 : 143);
  };
  process.once('SIGINT', handler);
  process.once('SIGTERM', handler);
}

function packageApp(mode) {
  const tauriArgs = ['exec', 'tauri', 'build', '--no-bundle'];
  if (mode === 'single') {
    tauriArgs.push('--features', 'embed-models');
  }
  // pnpm is a .cmd shim on Windows, so it must go through the shell there.
  run('pnpm', tauriArgs, { shell: isWindows });

  // Resolve the real target dir via cargo metadata so CARGO_TARGET_DIR
  // or .cargo/config.toml target-dir overrides are respected.
  const manifest = path.join(root, 'src-tauri', 'Cargo.toml');
  const metadata = JSON.parse(
    execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1', '--manifest-path', manifest], {
      cwd: root,
      encoding: 'utf8',
    })
  );
  if (!metadata.target_directory) throw new Error('could not resolve cargo target_directory');

  const exe = path.join(metadata.target_directory, 'release', 'de-noise.exe');
  if (!fs.existsSync(exe)) throw new Error(`exe not found: ${exe}`);

  // Version comes from tauri.conf.json, same source the bundler uses.
  const version = readCurrentVersion(root);
  if (!version) throw new Error('version missing in tauri.conf.json');

  // Packaging output stays inside the project (<root>/release/portable) so it
  // is easy to find; only the cargo build cache lives in the shared target dir.
  const portable = path.join(root, 'release', 'portable');

  if (mode === 'single') {
    const dst = path.join(portable, 'single');
    fs.rmSync(dst, { recursive: true, force: true });
    fs.mkdirSync(dst, { recursive: true });
    const name = `de-noise_${version}.exe`;
    fs.copyFileSync(exe, path.join(dst, name));
    console.log(`single exe: ${path.join(dst, name)}`);
    return;
  }

  const bundleDir = path.join(portable, 'bundle');
  fs.rmSync(bundleDir, { recursive: true, force: true });
  const dst = path.join(bundleDir, `de-noise_${version}`);
  fs.mkdirSync(dst, { recursive: true });
  fs.copyFileSync(exe, path.join(dst, 'de-noise.exe'));
  for (const res of ['deepfilter', 'purevox']) {
    fs.cpSync(path.join(root, 'src-tauri', 'resources', res), path.join(dst, res), { recursive: true });
  }

  const zip = path.join(bundleDir, `de-noise_${version}-portable.zip`);
  run(isWindows ? 'tar.exe' : 'tar', ['-a', '-c', '-f', zip, '-C', bundleDir, path.basename(dst)]);
  console.log(`portable dir: ${dst}`);
  console.log(`zip: ${zip}`);
}

async function main() {
  const { mode, version, bump } = parseArgs(process.argv.slice(2));
  installSignalHandlers();
  await resolveLeftoverBackup();

  const current = readCurrentVersion(root);
  let target = version;
  if (!target && bump && process.stdin.isTTY) {
    target = await promptVersion(current);
  } else if (!target && bump) {
    console.log(`当前版本号：${current}`);
    console.log('非交互环境，跳过版本号升级（可用 --version 指定）');
  } else if (!target) {
    console.log(`当前版本号：${current}（--no-bump，跳过升级）`);
  }
  if (target === current) target = null;

  if (target) {
    // 先写盘再打包：失败时由 catch/信号处理回退
    createVersionBackup(root, current, target);
    applyVersion(root, target);
    console.log(`版本号：${current} → ${target}（打包失败会自动回退）`);
  } else {
    console.log(`版本号保持 ${current}`);
  }

  try {
    packageApp(mode);
  } catch (err) {
    if (target && readVersionBackup(root)) {
      restoreVersionBackup(root);
      console.error(`打包失败，版本号已回退到 ${current}`);
    }
    throw err;
  }

  if (target) clearVersionBackup(root);
  console.log(`打包完成，版本号 ${readCurrentVersion(root)} 已生效`);
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exitCode = 1;
});
