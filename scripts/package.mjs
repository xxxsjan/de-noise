import { spawnSync, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const isWindows = process.platform === 'win32';

function parseMode(argv) {
  const idx = argv.indexOf('--mode');
  const mode = idx === -1 ? 'bundle' : argv[idx + 1];
  if (mode !== 'single' && mode !== 'bundle') {
    throw new Error(`invalid --mode: ${mode} (expected "single" or "bundle")`);
  }
  return mode;
}

function run(cmd, args, opts = {}) {
  const result = spawnSync(cmd, args, { cwd: root, stdio: 'inherit', ...opts });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${cmd} failed (exit ${result.status})`);
}

function main() {
  const mode = parseMode(process.argv.slice(2));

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
  const tauriConfPath = path.join(root, 'src-tauri', 'tauri.conf.json');
  const version = JSON.parse(fs.readFileSync(tauriConfPath, 'utf8')).version;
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

try {
  main();
} catch (err) {
  console.error(err instanceof Error ? err.message : String(err));
  process.exitCode = 1;
}
