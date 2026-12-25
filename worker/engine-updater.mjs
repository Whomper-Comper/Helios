#!/usr/bin/env node
// Automated OpenFrontIO bare-repo mirror & commit worktree pool manager (Section 5.1).
// Cross-platform (Linux/Windows/macOS):
// - Blobless partial bare mirror (--filter=blob:none) for fast, low-disk clones
// - Per-tree-SHA map cache (git rev-parse <commit>:resources/maps) with junction/symlink sharing
// - Per-worktree npm ci --prefer-offline --ignore-scripts (preserving valid workspace symlinks)
// - Single-file esbuild engine pre-bundler (.hvn-engine-bundle.mjs) with tsx fallback
// - Stale PID lockfile recovery & LRU worktree auto-pruning
// AGPL-3.0; integrates OpenFront engine (© OpenFront and Contributors).

import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const ENGINE_POOL_DIR = path.resolve(process.env.ENGINE_POOL_DIR || path.join(REPO_ROOT, 'engine-pool'));
const BARE_REPO_DIR = path.join(ENGINE_POOL_DIR, 'repo.git');
const WORKTREES_DIR = path.join(ENGINE_POOL_DIR, 'worktrees');
const MAPS_CACHE_DIR = path.join(ENGINE_POOL_DIR, 'maps-cache');
const COMMIT_MAP_PATH = path.join(ENGINE_POOL_DIR, 'commit-map.json');
const OPENFRONT_GIT_URL = process.env.OPENFRONT_GIT_URL || 'https://github.com/openfrontio/OpenFrontIO.git';
const GC_DAYS = Number(process.env.ENGINE_WORKTREE_GC_DAYS || 35);
const ALERT_WEBHOOK_URL = process.env.ALERT_WEBHOOK_URL || '';
const IS_WIN = process.platform === 'win32';
const NPM_BIN = IS_WIN ? 'npm.cmd' : 'npm';
const BUNDLE_FILENAME = '.hvn-engine-bundle.mjs';
const BUNDLE_VERSION = 1;

const REQUIRED_ENGINE_FILES = [
  'packages/engine-api/src/game/GameTypes.ts',
  'packages/engine-api/src/game/GameUpdates.ts',
  'packages/engine-lib/src/game/TerrainMapLoader.ts',
  'packages/engine-lib/src/PseudoRandom.ts',
  'packages/engine-lib/src/Util.ts',
  'packages/engine/src/configuration/EngineConfig.ts',
  'packages/engine/src/execution/ExecutionManager.ts',
  'packages/engine/src/game/GameImpl.ts',
  'packages/engine/src/game/NationCreation.ts',
  'packages/engine/src/GameRunner.ts',
  'packages/shared/src/GameMapLoader.ts',
  'packages/shared/src/SharedUtil.ts'
];

function runGit(args, cwd = REPO_ROOT) {
  return execFileSync('git', args, {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe']
  }).trim();
}

function runNpm(args, cwd) {
  execFileSync(NPM_BIN, args, {
    cwd,
    stdio: 'inherit',
    shell: IS_WIN
  });
}

function hasCommitLocally(commitHash) {
  if (!fs.existsSync(BARE_REPO_DIR)) return false;
  try {
    runGit(['--git-dir', BARE_REPO_DIR, 'cat-file', '-e', `${commitHash}^{commit}`]);
    return true;
  } catch {
    return false;
  }
}

export function loadCommitMap() {
  try {
    return JSON.parse(fs.readFileSync(COMMIT_MAP_PATH, 'utf8'));
  } catch {
    return {};
  }
}

export function saveCommitMap(map) {
  fs.mkdirSync(ENGINE_POOL_DIR, { recursive: true });
  const tmp = `${COMMIT_MAP_PATH}.${process.pid}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(map, null, 2) + '\n', 'utf8');
  fs.renameSync(tmp, COMMIT_MAP_PATH);
}

export function getReadyCommitsOnDisk() {
  const map = loadCommitMap();
  const ready = [];
  for (const [commit, entry] of Object.entries(map)) {
    if (
      entry &&
      entry.status === 'READY' &&
      entry.worktreePath &&
      fs.existsSync(entry.worktreePath) &&
      verifyWorktreeDependencies(entry.worktreePath)
    ) {
      ready.push(commit);
    }
  }
  return ready;
}

function resolveSqlitePath() {
  const raw = process.env.DATABASE_URL || path.join(REPO_ROOT, 'data', 'hvn-elo.db');
  return raw.replace(/^sqlite:\/\//, '').replace(/^sqlite:/, '').split('?')[0];
}

export function syncCommitStatusToDb(commitHash, entry, { skipDbSync = false } = {}) {
  if (skipDbSync) return;
  const dbPath = resolveSqlitePath();
  if (!dbPath || !fs.existsSync(dbPath)) return;
  try {
    const db = new DatabaseSync(dbPath);
    db.exec('PRAGMA busy_timeout = 5000;');
    db.prepare(
      `INSERT INTO engine_commits (git_commit, status, worktree_path, built_at, last_used)
       VALUES (?, ?, ?, ?, ?)
       ON CONFLICT(git_commit) DO UPDATE SET
         status = excluded.status,
         worktree_path = excluded.worktree_path,
         built_at = excluded.built_at,
         last_used = excluded.last_used`
    ).run(
      commitHash,
      entry.status,
      entry.worktreePath ?? null,
      entry.builtAt ?? null,
      entry.lastUsed ?? null
    );
    db.close();
  } catch (err) {
    console.warn(`[engine-updater] sqlite sync skipped: ${err.message}`);
  }
}

export function bootstrapOrFetchMirror({ forceFetch = false } = {}) {
  fs.mkdirSync(ENGINE_POOL_DIR, { recursive: true });
  fs.mkdirSync(WORKTREES_DIR, { recursive: true });
  fs.mkdirSync(MAPS_CACHE_DIR, { recursive: true });

  if (!fs.existsSync(BARE_REPO_DIR)) {
    console.log(`[engine-updater] Cloning blobless bare mirror into ${BARE_REPO_DIR}...`);
    try {
      runGit(['clone', '--bare', '--filter=blob:none', OPENFRONT_GIT_URL, BARE_REPO_DIR]);
    } catch (err) {
      console.warn(`[engine-updater] Partial clone failed (${err.message}); falling back to standard bare clone...`);
      fs.rmSync(BARE_REPO_DIR, { recursive: true, force: true });
      runGit(['clone', '--bare', OPENFRONT_GIT_URL, BARE_REPO_DIR]);
    }
  } else if (forceFetch) {
    console.log('[engine-updater] Fetching latest origin/main & tags...');
    runGit(['--git-dir', BARE_REPO_DIR, 'fetch', 'origin', 'main', '--tags', '--prune']);
  }
}

function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return err?.code === 'EPERM';
  }
}

function acquireLock(shortHash) {
  const lockPath = path.join(ENGINE_POOL_DIR, `${shortHash}.lock`);
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const fd = fs.openSync(lockPath, 'wx');
      fs.writeFileSync(fd, `${process.pid}\n${new Date().toISOString()}\n`);
      fs.closeSync(fd);
      return () => {
        try {
          fs.unlinkSync(lockPath);
        } catch {
          // ignore
        }
      };
    } catch (err) {
      if (err?.code !== 'EEXIST') throw err;
      try {
        const txt = fs.readFileSync(lockPath, 'utf8');
        const pid = Number.parseInt(txt.split(/\r?\n/)[0] || '', 10);
        const stat = fs.statSync(lockPath);
        const ageMs = Date.now() - stat.mtimeMs;
        // Reclaim stale lock if owner PID is dead or lock is older than 30 minutes
        if (!isPidAlive(pid) || ageMs > 30 * 60_000) {
          fs.unlinkSync(lockPath);
          continue;
        }
      } catch {
        // lock disappeared; retry once
        continue;
      }
      throw err;
    }
  }
  throw new Error(`Lock busy for ${shortHash}`);
}

function linkDir(targetDir, linkPath) {
  const type = IS_WIN ? 'junction' : 'dir';
  fs.symlinkSync(targetDir, linkPath, type);
}

function isSymlinkOrJunction(p) {
  try {
    return fs.lstatSync(p).isSymbolicLink();
  } catch {
    return false;
  }
}

function linkMapsCache(worktreePath, commitHash) {
  const mapsDir = path.join(worktreePath, 'resources', 'maps');
  if (!fs.existsSync(mapsDir) || isSymlinkOrJunction(mapsDir)) return;

  let treeSha = '';
  try {
    treeSha = runGit(['--git-dir', BARE_REPO_DIR, 'rev-parse', `${commitHash}:resources/maps`]);
  } catch {
    return;
  }
  if (!treeSha) return;

  const cachedRevDir = path.join(MAPS_CACHE_DIR, treeSha);
  const readyMarker = path.join(cachedRevDir, '.ready');
  if (!fs.existsSync(readyMarker)) {
    const tmpDir = `${cachedRevDir}.${process.pid}.tmp`;
    fs.rmSync(tmpDir, { recursive: true, force: true });
    fs.cpSync(mapsDir, tmpDir, { recursive: true });
    fs.writeFileSync(path.join(tmpDir, '.ready'), `${commitHash}\n`, 'utf8');
    try {
      fs.renameSync(tmpDir, cachedRevDir);
    } catch {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  }

  if (fs.existsSync(readyMarker)) {
    try {
      fs.rmSync(mapsDir, { recursive: true, force: true });
      linkDir(cachedRevDir, mapsDir);
    } catch (err) {
      // Fallback: copy back if symlink/junction somehow fails
      console.warn(`[engine-updater] map cache link failed (${err.message}); copying maps back`);
      fs.cpSync(cachedRevDir, mapsDir, { recursive: true });
    }
  }
}

export function verifyWorktreeDependencies(worktreePath) {
  const wtNodeModules = path.join(worktreePath, 'node_modules');
  if (!fs.existsSync(wtNodeModules) || isSymlinkOrJunction(wtNodeModules)) {
    return false;
  }
  let realWorktree;
  try {
    realWorktree = fs.realpathSync(worktreePath);
  } catch {
    return false;
  }
  const requiredPkgs = [
    path.join(wtNodeModules, '@openfront', 'engine-api', 'package.json'),
    path.join(wtNodeModules, '@openfront', 'engine', 'package.json'),
    path.join(wtNodeModules, '@openfront', 'shared', 'package.json')
  ];
  if (fs.existsSync(path.join(worktreePath, 'packages', 'engine-lib', 'package.json'))) {
    requiredPkgs.push(path.join(wtNodeModules, '@openfront', 'engine-lib', 'package.json'));
  }
  for (const pkgPath of requiredPkgs) {
    if (!fs.existsSync(pkgPath)) return false;
    try {
      const realPkg = fs.realpathSync(pkgPath);
      if (!realPkg.startsWith(realWorktree + path.sep)) return false;
    } catch {
      return false;
    }
  }
  return true;
}

function installDependencies(worktreePath) {
  const wtNodeModules = path.join(worktreePath, 'node_modules');
  // Remove broken symlinked/junctioned node_modules left by older deps-cache versions
  if (isSymlinkOrJunction(wtNodeModules)) {
    fs.rmSync(wtNodeModules, { recursive: true, force: true });
  }

  const workspaceArgs = [
    '--workspace=@openfront/engine',
    '--workspace=@openfront/engine-api',
    '--workspace=@openfront/shared'
  ];
  if (fs.existsSync(path.join(worktreePath, 'packages', 'engine-lib', 'package.json'))) {
    workspaceArgs.push('--workspace=@openfront/engine-lib');
  }
  if (fs.existsSync(path.join(worktreePath, 'packages', 'zbin', 'package.json'))) {
    workspaceArgs.push('--workspace=@openfront/zbin');
  }

  runNpm(
    [
      'ci',
      '--engine-strict=false',
      '--ignore-scripts',
      '--prefer-offline',
      '--no-audit',
      '--no-fund',
      ...workspaceArgs,
      '--include-workspace-root=false'
    ],
    worktreePath
  );

  if (!verifyWorktreeDependencies(worktreePath)) {
    throw new Error(`worktree dependencies verification failed in ${worktreePath} (@openfront/* workspace links invalid)`);
  }
}

async function resolveEsbuild() {
  const candidates = [
    path.join(__dirname, 'node_modules', 'esbuild', 'lib', 'main.js'),
    path.join(__dirname, 'node_modules', 'tsx', 'node_modules', 'esbuild', 'lib', 'main.js'),
    '/opt/node24/lib/node_modules/tsx/node_modules/esbuild/lib/main.js',
    '/opt/node24/lib/node_modules/esbuild/lib/main.js'
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) {
      try {
        return await import(pathToFileURL(p).href);
      } catch {
        // continue
      }
    }
  }
  try {
    return await import('esbuild');
  } catch {
    return null;
  }
}

export async function prebundleEngineWorktree(worktreePath) {
  const outPath = path.join(worktreePath, BUNDLE_FILENAME);
  const metaPath = `${outPath}.meta.json`;
  if (fs.existsSync(outPath) && fs.existsSync(metaPath)) {
    try {
      const meta = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
      if (meta.version === BUNDLE_VERSION) return outPath;
    } catch {
      // rebuild
    }
  }

  const esbuild = await resolveEsbuild();
  if (!esbuild || typeof esbuild.build !== 'function') {
    return null;
  }

  const entrySource = `
export { PlayerInfo, PlayerType, UnitType, GameMapType } from './packages/engine-api/src/game/GameTypes.ts';
export { GameUpdateType } from './packages/engine-api/src/game/GameUpdates.ts';
export { loadTerrainMap } from './packages/engine-lib/src/game/TerrainMapLoader.ts';
export { PseudoRandom } from './packages/engine-lib/src/PseudoRandom.ts';
export { simpleHash } from './packages/engine-lib/src/Util.ts';
export { EngineConfig } from './packages/engine/src/configuration/EngineConfig.ts';
export { Executor } from './packages/engine/src/execution/ExecutionManager.ts';
export { createGame } from './packages/engine/src/game/GameImpl.ts';
export { createNationsForGame } from './packages/engine/src/game/NationCreation.ts';
export { GameRunner } from './packages/engine/src/GameRunner.ts';
export { loadMapFiles } from './packages/shared/src/GameMapLoader.ts';
export { decompressGameRecord, toWireGameStartInfo } from './packages/shared/src/SharedUtil.ts';
`;
  const entryPath = path.join(worktreePath, '.hvn-engine-entry.ts');
  const tsconfigPath = path.join(worktreePath, 'tsconfig.json');
  try {
    fs.writeFileSync(entryPath, entrySource, 'utf8');
    await esbuild.build({
      entryPoints: [entryPath],
      outfile: outPath,
      bundle: true,
      format: 'esm',
      platform: 'node',
      target: 'node24',
      sourcemap: false,
      minify: false,
      tsconfig: fs.existsSync(tsconfigPath) ? tsconfigPath : undefined,
      logLevel: 'silent'
    });
    fs.writeFileSync(
      metaPath,
      JSON.stringify({ version: BUNDLE_VERSION, builtAt: new Date().toISOString() }) + '\n',
      'utf8'
    );
    return outPath;
  } catch (err) {
    console.warn(`[engine-updater] esbuild pre-bundle skipped for ${path.basename(worktreePath)}: ${err.message}`);
    try {
      fs.rmSync(outPath, { force: true });
    } catch {
      // ignore
    }
    return null;
  } finally {
    try {
      fs.rmSync(entryPath, { force: true });
    } catch {
      // ignore
    }
  }
}

function classifyBuildError(worktreePath, errMsg) {
  const missingFiles = REQUIRED_ENGINE_FILES.filter(rel => !fs.existsSync(path.join(worktreePath, rel)));
  if (missingFiles.length > 0) {
    return {
      status: 'NEEDS_ADAPTER',
      permanent: true,
      reason: `missing expected engine files: ${missingFiles.slice(0, 3).join(', ')}`
    };
  }
  const lower = String(errMsg || '').toLowerCase();
  if (
    lower.includes('eai_again') ||
    lower.includes('enotfound') ||
    lower.includes('etimedout') ||
    lower.includes('econnreset') ||
    lower.includes('could not resolve host') ||
    lower.includes('unable to access') ||
    lower.includes('tls') ||
    lower.includes('socket hang up')
  ) {
    return {
      status: 'TRANSIENT_ERROR',
      permanent: false,
      reason: String(errMsg || 'network/transient build failure')
    };
  }
  return {
    status: 'NEEDS_ADAPTER',
    permanent: true,
    reason: String(errMsg || 'worktree build failed')
  };
}

async function sendAdapterAlert(commitHash, errMsg) {
  if (!ALERT_WEBHOOK_URL) return;
  let diffSummary = '';
  try {
    diffSummary = runGit([
      '--git-dir',
      BARE_REPO_DIR,
      'log',
      '-n',
      '5',
      '--stat',
      commitHash,
      '--',
      'packages/engine/src'
    ]).slice(0, 1500);
  } catch {
    diffSummary = '(git diff unavailable)';
  }
  try {
    await fetch(ALERT_WEBHOOK_URL, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        content: `[hvn-elo-worker] Commit ${commitHash} marked NEEDS_ADAPTER: ${errMsg}\n\`\`\`\n${diffSummary}\n\`\`\``
      })
    });
  } catch (e) {
    console.warn(`[engine-updater] webhook alert failed: ${e.message}`);
  }
}

export async function ensureCommitWorktree(gitCommit, opts = {}) {
  const { skipDbSync = false, maxWorktrees = 0, prebundle = true } = opts;
  const fullCommit = String(gitCommit || '').trim();
  if (!fullCommit) {
    throw new Error('gitCommit is required');
  }
  const shortHash = fullCommit.slice(0, 12);
  const commitMap = loadCommitMap();
  const existing = commitMap[fullCommit];
  if (
    existing &&
    existing.status === 'READY' &&
    existing.worktreePath &&
    fs.existsSync(existing.worktreePath) &&
    verifyWorktreeDependencies(existing.worktreePath)
  ) {
    if (prebundle && !fs.existsSync(path.join(existing.worktreePath, BUNDLE_FILENAME))) {
      const bundlePath = await prebundleEngineWorktree(existing.worktreePath);
      if (bundlePath) existing.bundlePath = bundlePath;
    }
    existing.lastUsed = new Date().toISOString();
    saveCommitMap(commitMap);
    syncCommitStatusToDb(fullCommit, existing, { skipDbSync });
    return existing;
  }

  bootstrapOrFetchMirror({ forceFetch: false });
  if (!hasCommitLocally(fullCommit)) {
    try {
      bootstrapOrFetchMirror({ forceFetch: true });
    } catch (err) {
      return {
        status: 'TRANSIENT_ERROR',
        permanent: false,
        error: `git fetch failed: ${err.message}`
      };
    }
    if (!hasCommitLocally(fullCommit)) {
      try {
        runGit(['--git-dir', BARE_REPO_DIR, 'fetch', 'origin', fullCommit]);
      } catch {
        // handled below
      }
    }
  }

  let release;
  try {
    release = acquireLock(shortHash);
  } catch {
    console.log(`[engine-updater] Lock busy for ${shortHash}; skipping concurrent build.`);
    return loadCommitMap()[fullCommit] || null;
  }

  const worktreePath = path.join(WORKTREES_DIR, shortHash);
  try {
    if (!fs.existsSync(worktreePath)) {
      runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'add', '--detach', worktreePath, fullCommit]);
    }
    const missing = REQUIRED_ENGINE_FILES.filter(rel => !fs.existsSync(path.join(worktreePath, rel)));
    if (missing.length > 0) {
      throw new Error(`missing expected engine files: ${missing.slice(0, 3).join(', ')}`);
    }

    linkMapsCache(worktreePath, fullCommit);
    installDependencies(worktreePath);
    try {
      fs.rmSync(path.join(worktreePath, BUNDLE_FILENAME), { force: true });
      fs.rmSync(path.join(worktreePath, `${BUNDLE_FILENAME}.meta.json`), { force: true });
    } catch {
      // ignore
    }
    const bundlePath = prebundle ? await prebundleEngineWorktree(worktreePath) : null;

    const entry = {
      status: 'READY',
      worktreePath,
      bundlePath: bundlePath || null,
      builtAt: new Date().toISOString(),
      lastUsed: new Date().toISOString()
    };
    const updated = loadCommitMap();
    updated[fullCommit] = entry;
    saveCommitMap(updated);
    syncCommitStatusToDb(fullCommit, entry, { skipDbSync });

    if (maxWorktrees > 0) {
      pruneExcessWorktrees(maxWorktrees, new Set([fullCommit]), { skipDbSync });
    }
    return entry;
  } catch (err) {
    const classified = classifyBuildError(worktreePath, err.message);
    if (!classified.permanent) {
      return {
        status: 'TRANSIENT_ERROR',
        permanent: false,
        worktreePath,
        error: classified.reason
      };
    }
    const entry = {
      status: 'NEEDS_ADAPTER',
      permanent: true,
      worktreePath,
      error: classified.reason,
      builtAt: new Date().toISOString(),
      lastUsed: new Date().toISOString()
    };
    const updated = loadCommitMap();
    updated[fullCommit] = entry;
    saveCommitMap(updated);
    syncCommitStatusToDb(fullCommit, entry, { skipDbSync });
    await sendAdapterAlert(fullCommit, classified.reason);
    return entry;
  } finally {
    release();
  }
}

export function pruneExcessWorktrees(maxKeep, protectedCommits = new Set(), { skipDbSync = false } = {}) {
  if (!Number.isInteger(maxKeep) || maxKeep <= 0 || !fs.existsSync(BARE_REPO_DIR)) return 0;
  const commitMap = loadCommitMap();
  const live = Object.entries(commitMap)
    .filter(([commit, e]) => e && e.status === 'READY' && e.worktreePath && fs.existsSync(e.worktreePath) && !protectedCommits.has(commit))
    .sort((a, b) => Date.parse(a[1].lastUsed || a[1].builtAt || '0') - Date.parse(b[1].lastUsed || b[1].builtAt || '0'));

  const totalReady = live.length + [...protectedCommits].filter(c => commitMap[c]?.status === 'READY').length;
  let toRemove = totalReady - maxKeep;
  if (toRemove <= 0) return 0;

  let pruned = 0;
  for (const [commit, entry] of live) {
    if (toRemove <= 0) break;
    console.log(`[engine-updater] LRU-pruning worktree ${entry.worktreePath} (${commit.slice(0, 12)})...`);
    try {
      runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'remove', '--force', entry.worktreePath]);
    } catch {
      fs.rmSync(entry.worktreePath, { recursive: true, force: true });
    }
    entry.status = 'PRUNED';
    syncCommitStatusToDb(commit, entry, { skipDbSync });
    pruned += 1;
    toRemove -= 1;
  }
  if (pruned > 0) {
    saveCommitMap(commitMap);
    try {
      runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'prune']);
    } catch {
      // ignore
    }
  }
  return pruned;
}

export function pruneStaleWorktrees({ skipDbSync = false } = {}) {
  if (!fs.existsSync(BARE_REPO_DIR)) return;
  const commitMap = loadCommitMap();
  const cutoffMs = Date.now() - GC_DAYS * 86_400_000;
  let changed = false;

  for (const [commit, entry] of Object.entries(commitMap)) {
    const lastMs = Date.parse(entry.lastUsed || entry.builtAt || '');
    if (!Number.isNaN(lastMs) && lastMs < cutoffMs && entry.worktreePath && fs.existsSync(entry.worktreePath)) {
      console.log(`[engine-updater] Pruning stale worktree ${entry.worktreePath} (${commit})...`);
      try {
        runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'remove', '--force', entry.worktreePath]);
      } catch {
        fs.rmSync(entry.worktreePath, { recursive: true, force: true });
      }
      entry.status = 'PRUNED';
      changed = true;
      syncCommitStatusToDb(commit, entry, { skipDbSync });
    }
  }
  if (changed) {
    saveCommitMap(commitMap);
  }
  try {
    runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'prune']);
  } catch {
    // ignore
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const commitArg = process.argv.slice(2).find(a => !a.startsWith('--'));
  const skipDbSync = process.argv.includes('--no-db-sync');
  bootstrapOrFetchMirror({ forceFetch: true });
  if (commitArg) {
    await ensureCommitWorktree(commitArg, { skipDbSync });
  }
  pruneStaleWorktrees({ skipDbSync });
}
