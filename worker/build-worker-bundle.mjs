#!/usr/bin/env node
// Builds the archive that remote workers download from GET /api/worker/bundle:
// worker code, one prebuilt engine per OpenFront version, cloud-worker.sh and the licence.
// Only the files listed here go in, so credentials and game data cannot end up in it.
//
//   node worker/build-worker-bundle.mjs [--out <file.tar.gz>] [--no-build]
//
// Engines that matches in the database still need are built first (skip with --no-build).
// AGPL-3.0; the engines are OpenFront code (© OpenFront and Contributors).

import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';
import { BUNDLE_FILENAME, prewarmCommitsSequential, readyBundleCommits } from './engine-updater.mjs';
import { MAP_INDEX_FILENAME } from './map-store.mjs';

const WORKER_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(WORKER_DIR, '..');

export const WORKER_FILES = [
  'LICENSE',
  'auth.mjs',
  'cloud-worker.sh',
  'engine-updater.mjs',
  'map-store.mjs',
  'package.json',
  'replay-facts.ts',
  'sim-dispatcher.mjs',
  'sim-worker.ts',
  'tether.mjs'
];
const ENGINE_FILES = [BUNDLE_FILENAME, `${BUNDLE_FILENAME}.meta.json`, MAP_INDEX_FILENAME];

const NOTICE = `HvN Elo replay worker, AGPL-3.0-or-later (see worker/LICENSE).
Source: https://github.com/Whomper-Comper/Helios

engine-pool/bundles/<version>/ holds unmodified OpenFront engine code, bundled into one file.
(c) OpenFront and Contributors, AGPL-3.0. Source: https://github.com/openfrontio/OpenFrontIO,
at the commit named in each .meta.json file.
Unofficial project, not affiliated with OpenFront.
`;

/** Engine versions that matches in the database were played on. */
function neededCommits() {
  const raw = process.env.DATABASE_URL || path.join(REPO_ROOT, 'data', 'hvn-elo.db');
  const file = raw.replace(/^sqlite:\/\//, '').replace(/^sqlite:/, '').split('?')[0];
  if (!fs.existsSync(file)) return [];
  const db = new DatabaseSync(file, { readOnly: true });
  try {
    db.exec('PRAGMA busy_timeout = 5000');
    return db
      .prepare(`SELECT git_commit AS c FROM matches WHERE length(git_commit) = 40 GROUP BY 1 ORDER BY COUNT(*) DESC`)
      .all()
      .map(r => r.c);
  } finally {
    db.close();
  }
}

/** Relative path -> source file for everything in the archive. */
export function bundleContents(engines = readyBundleCommits()) {
  const files = new Map(WORKER_FILES.map(f => [`worker/${f}`, path.join(WORKER_DIR, f)]));
  for (const dir of engines.values()) {
    for (const f of ENGINE_FILES) files.set(`engine-pool/bundles/${path.basename(dir)}/${f}`, path.join(dir, f));
  }
  return files;
}

export function buildBundle(outFile, engines = readyBundleCommits()) {
  const contents = bundleContents(engines);
  const hash = crypto.createHash('sha256').update(NOTICE);
  const read = src => {
    const buf = fs.readFileSync(src);
    // Scripts must keep LF even when packed from a Windows checkout.
    return src.endsWith('.sh') ? Buffer.from(buf.toString('utf8').replaceAll('\r\n', '\n')) : buf;
  };
  for (const [rel, src] of [...contents].sort(([a], [b]) => (a < b ? -1 : 1))) hash.update(`${rel}\0`).update(read(src));
  const inputs = hash.digest('hex');
  const stamp = `${outFile}.inputs`;
  if (fs.existsSync(outFile) && fs.existsSync(stamp) && fs.readFileSync(stamp, 'utf8') === inputs) {
    return { changed: false, engines: engines.size, bytes: fs.statSync(outFile).size };
  }

  fs.mkdirSync(path.dirname(outFile), { recursive: true });
  const stage = fs.mkdtempSync(path.join(os.tmpdir(), 'hvn-worker-bundle-'));
  // Written next to the target, so the final rename is atomic for a server that is reading it.
  const tmp = `${outFile}.${process.pid}.tmp`;
  try {
    for (const [rel, src] of contents) {
      const dst = path.join(stage, rel);
      fs.mkdirSync(path.dirname(dst), { recursive: true });
      fs.writeFileSync(dst, read(src), { mode: rel.endsWith('.sh') ? 0o755 : 0o644 });
    }
    fs.writeFileSync(path.join(stage, 'NOTICE'), NOTICE);
    execFileSync('tar', ['-czf', path.basename(tmp), '-C', stage, 'NOTICE', 'worker', 'engine-pool'], {
      cwd: path.dirname(outFile)
    });
    fs.renameSync(tmp, outFile);
    fs.writeFileSync(stamp, inputs);
  } finally {
    fs.rmSync(stage, { recursive: true, force: true });
    fs.rmSync(tmp, { force: true });
  }
  return { changed: true, engines: engines.size, bytes: fs.statSync(outFile).size };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const outAt = args.indexOf('--out');
  const out = path.resolve(
    (outAt >= 0 && args[outAt + 1]) || process.env.REPLAY_WORKER_BUNDLE_PATH || path.join(REPO_ROOT, 'data', 'worker-bundle.tar.gz')
  );
  if (!args.includes('--no-build')) {
    const ready = readyBundleCommits();
    const missing = neededCommits().filter(c => !ready.has(c));
    for (const r of await prewarmCommitsSequential(missing, { skipDbSync: true, requireCompact: true })) {
      if (r?.status !== 'READY') console.warn(`[worker-bundle] engine not built: ${r?.error || 'locked by another build'}`);
    }
    const built = readyBundleCommits();
    const absent = missing.filter(c => !built.has(c));
    if (absent.length > 0) {
      console.warn(`[worker-bundle] ${absent.length} engine(s) missing; remote workers skip their matches: ${absent.map(c => c.slice(0, 12)).join(' ')}`);
    }
  }
  const engines = readyBundleCommits();
  if (engines.size === 0) {
    console.error('[worker-bundle] no engine is built yet');
    process.exit(1);
  }
  const r = buildBundle(out, engines);
  console.log(`[worker-bundle] ${r.changed ? 'wrote' : 'unchanged'} ${out} (${r.engines} engines, ${(r.bytes / 1e6).toFixed(1)} MB)`);
}
