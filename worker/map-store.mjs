// Content-addressed OpenFront map store (AGPL-3.0; © OpenFront and Contributors).
//
// Each engine bundle carries `maps.json`: { "<map dir>": { "map.bin": "<git blob sha>", ... } }.
// Files are fetched one at a time from the public OpenFront repository when a match first needs
// them, checked against their git blob hash, and shared by every engine version that uses the
// same file. A machine with no clone works: git fetches a single blob into an empty repository.

import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const ENGINE_POOL_DIR = path.resolve(process.env.ENGINE_POOL_DIR || path.join(REPO_ROOT, 'engine-pool'));
export const OPENFRONT_GIT_URL = process.env.OPENFRONT_GIT_URL || 'https://github.com/openfrontio/OpenFrontIO.git';
export const OPENFRONT_RAW_URL = (process.env.OPENFRONT_RAW_URL || 'https://raw.githubusercontent.com/openfrontio/OpenFrontIO').replace(/\/+$/, '');
export const MAP_INDEX_FILENAME = 'maps.json';
export const MAP_FILES = ['map.bin', 'map4x.bin', 'map16x.bin', 'manifest.json'];

const STORE_DIR = path.join(ENGINE_POOL_DIR, 'map-store');
const BARE_REPO_DIR = path.join(ENGINE_POOL_DIR, 'repo.git');
const BLOB_REPO_DIR = path.join(ENGINE_POOL_DIR, 'blobs.git');
const indexCache = new Map();

export function gitBlobSha(buf) {
  return crypto.createHash('sha1').update(`blob ${buf.length}\0`).update(buf).digest('hex');
}

/** Parse `git ls-tree -r <commit> resources/maps` into the per-commit map index. */
export function parseMapIndex(lsTree) {
  const index = {};
  for (const line of String(lsTree).split(/\r?\n/)) {
    const m = /^\d+ blob ([0-9a-f]{40})\tresources\/maps\/([^/]+)\/([^/]+)$/.exec(line);
    if (!m || !MAP_FILES.includes(m[3])) continue;
    (index[m[2]] ??= {})[m[3]] = m[1];
  }
  return index;
}

function loadIndex(engineDir) {
  let index = indexCache.get(engineDir);
  if (index === undefined) {
    const file = path.join(engineDir, MAP_INDEX_FILENAME);
    index = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : null;
    indexCache.set(engineDir, index);
  }
  return index;
}

function ensureBlobRepo() {
  if (fs.existsSync(path.join(BLOB_REPO_DIR, '.ready'))) return;
  const tmp = `${BLOB_REPO_DIR}.${process.pid}.${crypto.randomUUID().slice(0, 8)}.tmp`;
  fs.mkdirSync(ENGINE_POOL_DIR, { recursive: true });
  execFileSync('git', ['init', '-q', '--bare', tmp], { stdio: 'ignore' });
  for (const [k, v] of [
    ['core.repositoryformatversion', '1'],
    ['extensions.partialClone', 'origin'],
    ['remote.origin.url', OPENFRONT_GIT_URL],
    ['remote.origin.promisor', 'true'],
    ['remote.origin.partialclonefilter', 'blob:none']
  ]) {
    execFileSync('git', ['-C', tmp, 'config', k, v], { stdio: 'ignore' });
  }
  fs.writeFileSync(path.join(tmp, '.ready'), '');
  try {
    fs.renameSync(tmp, BLOB_REPO_DIR);
  } catch {
    fs.rmSync(tmp, { recursive: true, force: true }); // another worker created it first
  }
}

function engineCommit(engineDir) {
  try {
    return JSON.parse(fs.readFileSync(path.join(engineDir, '.hvn-engine-bundle.mjs.meta.json'), 'utf8')).commit || '';
  } catch {
    return '';
  }
}

/** Ways to get a blob, cheapest first: the local clone, a plain download, a one-blob git fetch. */
function blobSources(sha, origin) {
  const git = repo =>
    execFileSync('git', ['-C', repo, 'cat-file', 'blob', sha], {
      maxBuffer: 512 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'pipe'],
      timeout: 180_000
    });
  const sources = [];
  if (fs.existsSync(BARE_REPO_DIR)) sources.push(() => git(BARE_REPO_DIR));
  const commit = origin && engineCommit(origin.engineDir);
  if (commit) {
    const url = `${OPENFRONT_RAW_URL}/${commit}/resources/maps/${origin.mapDir}/${origin.name}`;
    sources.push(() =>
      execFileSync('curl', ['-fsSL', '--retry', '2', '--max-time', '120', url], {
        maxBuffer: 512 * 1024 * 1024,
        stdio: ['ignore', 'pipe', 'pipe']
      })
    );
  }
  sources.push(() => {
    ensureBlobRepo();
    return git(BLOB_REPO_DIR);
  });
  return sources;
}

function fetchBlob(sha, origin) {
  const errors = [];
  for (const source of blobSources(sha, origin)) {
    try {
      const buf = source();
      if (gitBlobSha(buf) === sha) return buf;
      errors.push('hash mismatch');
    } catch (err) {
      errors.push(String(err?.stderr || '').trim() || err.message);
    }
  }
  // Network trouble is never the match's fault: the dispatcher returns such matches to the queue.
  throw new Error(`transient: map download failed (${sha.slice(0, 12)}): ${errors.join(' | ').replace(/\s+/g, ' ').slice(0, 200)}`);
}

/** `origin` ({ engineDir, mapDir, name }) allows a plain download when there is no local clone. */
export function readStoredBlob(sha, origin) {
  const file = path.join(STORE_DIR, sha.slice(0, 2), sha);
  try {
    const buf = fs.readFileSync(file);
    if (gitBlobSha(buf) === sha) return buf;
    fs.rmSync(file, { force: true });
  } catch (err) {
    if (err?.code !== 'ENOENT') throw err;
  }
  const buf = fetchBlob(sha, origin);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.${process.pid}.${crypto.randomUUID().slice(0, 8)}.tmp`;
  fs.writeFileSync(tmp, buf);
  try {
    fs.renameSync(tmp, file);
  } catch {
    fs.rmSync(tmp, { force: true }); // Windows: another thread holds the finished file
  }
  return buf;
}

/** Bytes of one map file for an engine directory. */
export function readMapFile(engineDir, mapDir, name) {
  const index = loadIndex(engineDir);
  if (!index) return fs.readFileSync(path.join(engineDir, 'resources', 'maps', mapDir, name));
  const sha = index[mapDir]?.[name];
  if (!sha) throw new Error(`map file ${mapDir}/${name} does not exist in this engine version`);
  return readStoredBlob(sha, { engineDir, mapDir, name });
}
