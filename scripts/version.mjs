import fs from 'node:fs';
import path from 'node:path';

// 版本号来源：打包产物命名读 tauri.conf.json；单文件模式的临时解压目录用
// CARGO_PKG_VERSION（来自 Cargo.toml）；package.json 一并保持同步。
export const VERSION_FILES = [
  'package.json',
  'src-tauri/tauri.conf.json',
  'src-tauri/Cargo.toml',
];

// cargo 构建会自动改写 lock 里的包版本，回退时要一起还原
const LOCK_FILE = 'src-tauri/Cargo.lock';
const BACKUP_DIR = '.tmp-version';
const SEMVER_RE = /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/;

export function isValidVersion(value) {
  return SEMVER_RE.test(value);
}

/** 返回升级后的 x.y.z；当前版本不是纯 x.y.z 时返回 null */
export function nextVersion(current, part) {
  const m = current.match(/^(\d+)\.(\d+)\.(\d+)/);
  if (!m) return null;
  let [major, minor, patch] = [Number(m[1]), Number(m[2]), Number(m[3])];
  if (part === 'major') {
    major += 1;
    minor = 0;
    patch = 0;
  } else if (part === 'minor') {
    minor += 1;
    patch = 0;
  } else {
    patch += 1;
  }
  return `${major}.${minor}.${patch}`;
}

export function readCurrentVersion(root) {
  // 打包器与 package.mjs 都以 tauri.conf.json 为版本来源
  return readVersionFile(root, 'src-tauri/tauri.conf.json');
}

export function readVersionFile(root, rel) {
  const text = fs.readFileSync(path.join(root, rel), 'utf8');
  if (rel.endsWith('.json')) return JSON.parse(text).version;
  const start = text.indexOf('[package]');
  const m = start === -1 ? null : text.slice(start).match(/^version\s*=\s*"([^"]+)"/m);
  if (!m) throw new Error(`${rel}: 找不到 [package] 段的 version`);
  return m[1];
}

export function applyVersion(root, version) {
  for (const rel of VERSION_FILES) {
    const file = path.join(root, rel);
    fs.writeFileSync(file, replaceVersion(rel, fs.readFileSync(file, 'utf8'), version));
  }
}

export function replaceVersion(rel, text, version) {
  if (rel.endsWith('.json')) {
    // 两个 JSON 里第一个 "version" 都是顶层字段，保留原有缩进/冒号间距
    const re = /("version"\s*:\s*")[^"]+(")/;
    if (!re.test(text)) throw new Error(`${rel}: 缺少 version 字段`);
    return text.replace(re, `$1${version}$2`);
  }
  const start = text.indexOf('[package]');
  if (start === -1) throw new Error(`${rel}: 缺少 [package] 段`);
  const head = text.slice(0, start);
  const tail = text.slice(start);
  const re = /^(version\s*=\s*")[^"]+(")/m;
  if (!re.test(tail)) throw new Error(`${rel}: [package] 中缺少 version`);
  return head + tail.replace(re, `$1${version}$2`);
}

const backupFile = (root) => path.join(root, BACKUP_DIR, 'backup.json');

export function readVersionBackup(root) {
  const file = backupFile(root);
  return fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : null;
}

export function createVersionBackup(root, from, to) {
  const files = {};
  for (const rel of [...VERSION_FILES, LOCK_FILE]) {
    const file = path.join(root, rel);
    if (fs.existsSync(file)) files[rel] = fs.readFileSync(file, 'utf8');
  }
  fs.mkdirSync(path.dirname(backupFile(root)), { recursive: true });
  fs.writeFileSync(
    backupFile(root),
    JSON.stringify({ from, to, createdAt: new Date().toISOString(), files }, null, 2)
  );
}

export function restoreVersionBackup(root) {
  const backup = readVersionBackup(root);
  if (!backup) return null;
  for (const [rel, text] of Object.entries(backup.files)) {
    fs.writeFileSync(path.join(root, rel), text);
  }
  clearVersionBackup(root);
  return backup;
}

export function clearVersionBackup(root) {
  fs.rmSync(path.join(root, BACKUP_DIR), { recursive: true, force: true });
}
