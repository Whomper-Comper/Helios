#!/usr/bin/env node
// Automated OpenFrontIO bare-repo mirror, sparse worktree builder & compact bundle cache (v2.2).
// Cross-platform (Linux/Windows/macOS):
// - Blobless partial bare mirror (--filter=blob:none) for fast, low-disk clones
// - Per-tree-SHA map cache (git rev-parse <commit>:resources/maps) extracted directly via git archive
//   (with sparse-checkout cpSync fallback) and shared via directory junctions/symlinks
// - Sparse git worktree checkout (/package*.json, /tsconfig*.json, /packages/) skipping client/server/tests/maps
// - Per-build npm ci --prefer-offline --ignore-scripts + single-file esbuild pre-bundler (.hvn-engine-bundle.mjs)
// - Compact self-contained bundle cache (engine-pool/bundles/<shortHash>/, <2 MB/commit) freeing ~150 MB
//   temporary worktrees + node_modules immediately after bundling so all 25+ commits stay READY forever
// - Stale PID lockfile recovery & multi-commit pre-warm CLI
// AGPL-3.0; integrates OpenFront engine (© OpenFront and Contributors).

import fs from 'node:fs';
import path from 'node:path';
import { execFileSync, spawnSync } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const ENGINE_POOL_DIR = path.resolve(process.env.ENGINE_POOL_DIR || path.join(REPO_ROOT, 'engine-pool'));
const BARE_REPO_DIR = path.join(ENGINE_POOL_DIR, 'repo.git');
const WORKTREES_DIR = path.join(ENGINE_POOL_DIR, 'worktrees');
const BUNDLES_DIR = path.join(ENGINE_POOL_DIR, 'bundles');
const MAPS_CACHE_DIR = path.join(ENGINE_POOL_DIR, 'maps-cache');
const SHARED_DEPS_DIR = path.join(ENGINE_POOL_DIR, 'shared-deps');
const SHARED_DEPS_NODE_MODULES = path.join(SHARED_DEPS_DIR, 'node_modules');
const COMMIT_MAP_PATH = path.join(ENGINE_POOL_DIR, 'commit-map.json');
const OPENFRONT_GIT_URL = process.env.OPENFRONT_GIT_URL || 'https://github.com/openfrontio/OpenFrontIO.git';
const GC_DAYS = Number(process.env.ENGINE_WORKTREE_GC_DAYS || 35);
const ALERT_WEBHOOK_URL = process.env.ALERT_WEBHOOK_URL || '';
const IS_WIN = process.platform === 'win32';
const NPM_BIN = IS_WIN ? 'npm.cmd' : 'npm';
const BUNDLE_FILENAME = '.hvn-engine-bundle.mjs';
const BUNDLE_VERSION = 3;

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
  if (IS_WIN) {
    execFileSync(process.env.ComSpec || 'cmd.exe', ['/d', '/s', '/c', 'npm.cmd', ...args], {
      cwd,
      stdio: 'inherit'
    });
  } else {
    execFileSync(NPM_BIN, args, {
      cwd,
      stdio: 'inherit'
    });
  }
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

export function isCompactBundleReady(dirPath) {
  if (!dirPath || !fs.existsSync(dirPath)) return false;
  const bundleFile = path.join(dirPath, BUNDLE_FILENAME);
  const mapsDir = path.join(dirPath, 'resources', 'maps');
  try {
    return fs.existsSync(bundleFile) && fs.statSync(bundleFile).size > 1024 && fs.existsSync(mapsDir);
  } catch {
    return false;
  }
}

export function isReadyEnginePath(dirPath) {
  return isCompactBundleReady(dirPath) || verifyWorktreeDependencies(dirPath);
}

export function getReadyCommitsOnDisk() {
  const map = loadCommitMap();
  const ready = [];
  for (const [commit, entry] of Object.entries(map)) {
    if (
      entry &&
      entry.status === 'READY' &&
      entry.worktreePath &&
      isReadyEnginePath(entry.worktreePath)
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
  fs.mkdirSync(BUNDLES_DIR, { recursive: true });
  fs.mkdirSync(MAPS_CACHE_DIR, { recursive: true });
  fs.mkdirSync(SHARED_DEPS_DIR, { recursive: true });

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

function extractMapsFromBareRepo(commitHash, destDir) {
  const tarArchive = path.join(ENGINE_POOL_DIR, `.maps-${commitHash.slice(0, 12)}-${process.pid}.tar`);
  try {
    execFileSync(
      'git',
      ['--git-dir', BARE_REPO_DIR, 'archive', '--format=tar', '-o', tarArchive, `${commitHash}:resources/maps`],
      { stdio: ['ignore', 'ignore', 'pipe'] }
    );
    fs.mkdirSync(destDir, { recursive: true });
    const untar = spawnSync('tar', ['-xf', tarArchive, '-C', destDir], { stdio: 'ignore' });
    return untar.status === 0;
  } catch {
    return false;
  } finally {
    try {
      fs.rmSync(tarArchive, { force: true });
    } catch {
      // ignore
    }
  }
}

function ensureMapsCacheForCommit(commitHash, fallbackWorktreePath = '') {
  let treeSha = '';
  try {
    treeSha = runGit(['--git-dir', BARE_REPO_DIR, 'rev-parse', `${commitHash}:resources/maps`]);
  } catch {
    return null;
  }
  if (!treeSha) return null;

  const cachedRevDir = path.join(MAPS_CACHE_DIR, treeSha);
  const readyMarker = path.join(cachedRevDir, '.ready');
  if (fs.existsSync(readyMarker)) {
    return cachedRevDir;
  }

  const tmpDir = `${cachedRevDir}.${process.pid}.tmp`;
  fs.rmSync(tmpDir, { recursive: true, force: true });

  let populated = extractMapsFromBareRepo(commitHash, tmpDir);
  if (!populated && fallbackWorktreePath) {
    const wtMaps = path.join(fallbackWorktreePath, 'resources', 'maps');
    if (!fs.existsSync(wtMaps)) {
      try {
        runGit(['-C', fallbackWorktreePath, 'sparse-checkout', 'add', '/resources/maps']);
      } catch {
        // ignore
      }
    }
    if (fs.existsSync(wtMaps) && !isSymlinkOrJunction(wtMaps)) {
      fs.cpSync(wtMaps, tmpDir, { recursive: true });
      populated = true;
    }
  }

  if (!populated) {
    fs.rmSync(tmpDir, { recursive: true, force: true });
    return null;
  }

  fs.writeFileSync(path.join(tmpDir, '.ready'), `${commitHash}\n`, 'utf8');
  try {
    fs.renameSync(tmpDir, cachedRevDir);
  } catch {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
  return fs.existsSync(readyMarker) ? cachedRevDir : null;
}

function linkMapsDirIntoTarget(targetRootDir, cachedRevDir) {
  if (!cachedRevDir || !fs.existsSync(cachedRevDir)) return;
  const resourcesDir = path.join(targetRootDir, 'resources');
  const mapsDir = path.join(resourcesDir, 'maps');
  fs.mkdirSync(resourcesDir, { recursive: true });
  if (fs.existsSync(mapsDir) || isSymlinkOrJunction(mapsDir)) {
    fs.rmSync(mapsDir, { recursive: true, force: true });
  }
  try {
    linkDir(cachedRevDir, mapsDir);
  } catch (err) {
    console.warn(`[engine-updater] map cache link failed (${err.message}); copying maps into ${mapsDir}`);
    fs.cpSync(cachedRevDir, mapsDir, { recursive: true });
  }
}

export function verifyWorktreeDependencies(worktreePath) {
  if (!worktreePath) return false;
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

function resolveTsOrJsFile(base) {
  try {
    if (fs.existsSync(base) && fs.statSync(base).isFile()) return base;
  } catch {
    // ignore
  }
  const exts = ['.ts', '.js', '.mjs', '.cjs', '.json'];
  for (const ext of exts) {
    const cand = base + ext;
    if (fs.existsSync(cand)) return cand;
  }
  for (const idx of ['index.ts', 'index.js', 'index.mjs']) {
    const cand = path.join(base, idx);
    if (fs.existsSync(cand)) return cand;
  }
  return null;
}

function parseMajorVersion(spec) {
  const m = String(spec || '').match(/(\d+)/);
  return m ? Number(m[1]) : null;
}

function readJsonSafe(p) {
  try {
    return JSON.parse(fs.readFileSync(p, 'utf8'));
  } catch {
    return null;
  }
}

/**
 * Checks whether `engine-pool/shared-deps/node_modules` already holds compatible major versions
 * of the external runtime dependencies (`zod`, `nanoid`, etc.) needed by `@openfront/engine*`
 * and `@openfront/shared`, enabling zero-`npm ci` esbuild bundling (~300 ms per commit).
 */
export function hasCompatibleSharedDeps(worktreePath, sharedNodeModules = SHARED_DEPS_NODE_MODULES) {
  if (!fs.existsSync(sharedNodeModules)) return false;
  const required = new Map();
  for (const pkgName of ['engine', 'engine-api', 'engine-lib', 'shared', 'zbin']) {
    const pkg = readJsonSafe(path.join(worktreePath, 'packages', pkgName, 'package.json'));
    if (!pkg?.dependencies) continue;
    for (const [dep, spec] of Object.entries(pkg.dependencies)) {
      if (dep.startsWith('@openfront/')) continue;
      // Only check deps actually reachable from our bundle entry points (skip jose unless present)
      if (dep === 'jose') continue;
      required.set(dep, parseMajorVersion(spec));
    }
  }
  if (required.size === 0) return true;
  for (const [dep, wantedMajor] of required.entries()) {
    const installed = readJsonSafe(path.join(sharedNodeModules, dep, 'package.json'));
    if (!installed?.version) return false;
    const gotMajor = parseMajorVersion(installed.version);
    if (wantedMajor !== null && gotMajor !== null && wantedMajor !== gotMajor) {
      return false;
    }
  }
  return true;
}

/**
 * Caches non-workspace external packages (e.g. `zod`, `nanoid`) from a freshly `npm ci`'d
 * worktree into `engine-pool/shared-deps/node_modules` so future commits skip `npm ci`.
 */
function syncSharedDepsFromWorktree(worktreePath) {
  const srcNm = path.join(worktreePath, 'node_modules');
  if (!fs.existsSync(srcNm)) return;
  const tmpDir = path.join(SHARED_DEPS_DIR, `.nm-${process.pid}.tmp`);
  try {
    fs.rmSync(tmpDir, { recursive: true, force: true });
    fs.mkdirSync(tmpDir, { recursive: true });
    for (const entry of fs.readdirSync(srcNm)) {
      if (entry === '@openfront' || entry === '.bin' || entry.startsWith('.')) continue;
      const srcPath = path.join(srcNm, entry);
      if (isSymlinkOrJunction(srcPath)) continue;
      fs.cpSync(srcPath, path.join(tmpDir, entry), { recursive: true, dereference: true });
    }
    fs.rmSync(SHARED_DEPS_NODE_MODULES, { recursive: true, force: true, maxRetries: 3, retryDelay: 150 });
    fs.renameSync(tmpDir, SHARED_DEPS_NODE_MODULES);
  } catch (err) {
    console.warn(`[engine-updater] shared-deps cache sync skipped: ${err.message}`);
    try {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    } catch {
      // ignore
    }
  }
}

/**
 * Direct `@openfront/*` workspace resolver plugin for esbuild (inspired by Napoleon's
 * zero-`npm` bundler): maps `@openfront/<pkg>/*` straight to `packages/<pkg>/src/...`
 * so commits bundle in <500 ms without running `npm ci`.
 */
export function createOpenFrontDirectResolverPlugin(worktreePath) {
  return {
    name: 'openfront-direct-resolver',
    setup(build) {
      build.onResolve({ filter: /^@openfront\// }, args => {
        const rest = args.path.slice('@openfront/'.length);
        const slash = rest.indexOf('/');
        const pkg = slash === -1 ? rest : rest.slice(0, slash);
        const subpath = slash === -1 ? 'index' : rest.slice(slash + 1);
        const base = path.join(worktreePath, 'packages', pkg, 'src', subpath);
        const resolved = resolveTsOrJsFile(base);
        if (resolved) return { path: resolved };
        return null;
      });
    }
  };
}

export async function prebundleEngineWorktree(worktreePath, outDir = worktreePath, opts = {}) {
  const { directResolve = true, nodePaths = [] } = opts;
  fs.mkdirSync(outDir, { recursive: true });
  const outPath = path.join(outDir, BUNDLE_FILENAME);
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
  const tmpOutPath = `${outPath}.${process.pid}.tmp.mjs`;
  const effectiveNodePaths = [
    path.join(worktreePath, 'node_modules'),
    ...nodePaths,
    SHARED_DEPS_NODE_MODULES
  ].filter(p => p && fs.existsSync(p));
  try {
    fs.writeFileSync(entryPath, entrySource, 'utf8');
    await esbuild.build({
      entryPoints: [entryPath],
      outfile: tmpOutPath,
      bundle: true,
      format: 'esm',
      platform: 'node',
      target: 'node24',
      sourcemap: false,
      minify: false,
      treeShaking: true,
      nodePaths: effectiveNodePaths,
      plugins: directResolve ? [createOpenFrontDirectResolverPlugin(worktreePath)] : [],
      tsconfig: fs.existsSync(tsconfigPath) ? tsconfigPath : undefined,
      logLevel: 'silent'
    });
    fs.renameSync(tmpOutPath, outPath);
    fs.writeFileSync(
      metaPath,
      JSON.stringify({ version: BUNDLE_VERSION, builtAt: new Date().toISOString() }) + '\n',
      'utf8'
    );
    return outPath;
  } catch (err) {
    console.warn(`[engine-updater] esbuild pre-bundle skipped for ${path.basename(worktreePath)}: ${err.message}`);
    try {
      fs.rmSync(tmpOutPath, { force: true });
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

function hasAllRequiredEngineFiles(worktreePath) {
  return REQUIRED_ENGINE_FILES.every(rel => fs.existsSync(path.join(worktreePath, rel)));
}

function createSparseWorktree(worktreePath, fullCommit) {
  if (fs.existsSync(worktreePath)) {
    if (hasAllRequiredEngineFiles(worktreePath)) return;
    console.warn(`[engine-updater] Removing incomplete existing worktree ${worktreePath} before re-checkout`);
    removeWorktreeCleanly(worktreePath);
  }
  try {
    runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'add', '--no-checkout', '--detach', worktreePath, fullCommit]);
    runGit(['-C', worktreePath, 'sparse-checkout', 'init', '--cone']);
    runGit(['-C', worktreePath, 'sparse-checkout', 'set', 'packages', 'resources/lang']);
    runGit(['-C', worktreePath, 'checkout', '-f', fullCommit]);
    if (hasAllRequiredEngineFiles(worktreePath)) {
      return;
    }
    console.warn(`[engine-updater] sparse-checkout missed expected engine files for ${fullCommit.slice(0, 12)}; retrying full worktree checkout`);
  } catch (err) {
    console.warn(`[engine-updater] sparse-checkout fallback (${err.message}); using standard git worktree add`);
  }
  removeWorktreeCleanly(worktreePath);
  runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'add', '--detach', worktreePath, fullCommit]);
}

function removeWorktreeCleanly(worktreePath) {
  if (!worktreePath || !fs.existsSync(worktreePath)) return;
  try {
    runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'remove', '--force', worktreePath]);
  } catch {
    // fallback below
  }
  if (fs.existsSync(worktreePath)) {
    try {
      fs.rmSync(worktreePath, { recursive: true, force: true, maxRetries: 5, retryDelay: 250 });
    } catch {
      // ignore transient Windows file handle lock; next prune cleans up
    }
  }
  try {
    runGit(['--git-dir', BARE_REPO_DIR, 'worktree', 'prune']);
  } catch {
    // ignore
  }
}

export function classifyBuildError(worktreePath, errMsg, { verifiedCleanCheckout = false } = {}) {
  const lower = String(errMsg || '').toLowerCase();
  if (
    lower.includes('eai_again') ||
    lower.includes('enotfound') ||
    lower.includes('etimedout') ||
    lower.includes('econnreset') ||
    lower.includes('ebusy') ||
    lower.includes('eperm') ||
    lower.includes('index.lock') ||
    lower.includes('cannot lock ref') ||
    lower.includes('already checked out') ||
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
  if (worktreePath && fs.existsSync(worktreePath)) {
    const missingFiles = REQUIRED_ENGINE_FILES.filter(rel => !fs.existsSync(path.join(worktreePath, rel)));
    if (missingFiles.length > 0) {
      const hasRootPackageJson = fs.existsSync(path.join(worktreePath, 'package.json'));
      if (!verifiedCleanCheckout || !hasRootPackageJson) {
        return {
          status: 'TRANSIENT_ERROR',
          permanent: false,
          reason: `incomplete checkout (transient): ${missingFiles.slice(0, 3).join(', ')}`
        };
      }
      return {
        status: 'NEEDS_ADAPTER',
        permanent: true,
        reason: `missing expected engine files: ${missingFiles.slice(0, 3).join(', ')}`
      };
    }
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
  const { skipDbSync = false, maxWorktrees = 0, prebundle = true, compactBundle = true } = opts;
  const fullCommit = String(gitCommit || '').trim();
  if (!fullCommit) {
    throw new Error('gitCommit is required');
  }
  const shortHash = fullCommit.slice(0, 12);
  const commitMap = loadCommitMap();
  const existing = commitMap[fullCommit];

  // Fast path 1: already a compact self-contained bundle or a valid full worktree
  if (existing && existing.status === 'READY' && existing.worktreePath) {
    if (isCompactBundleReady(existing.worktreePath)) {
      existing.lastUsed = new Date().toISOString();
      saveCommitMap(commitMap);
      syncCommitStatusToDb(fullCommit, existing, { skipDbSync });
      return existing;
    }
    if (fs.existsSync(existing.worktreePath) && verifyWorktreeDependencies(existing.worktreePath)) {
      if (prebundle && !fs.existsSync(path.join(existing.worktreePath, BUNDLE_FILENAME))) {
        const bundlePath = await prebundleEngineWorktree(existing.worktreePath);
        if (bundlePath) existing.bundlePath = bundlePath;
      }
      existing.lastUsed = new Date().toISOString();
      saveCommitMap(commitMap);
      syncCommitStatusToDb(fullCommit, existing, { skipDbSync });
      return existing;
    }
  }

  // Fast path 2: compact bundle directory already exists on disk from an earlier build
  const compactDir = path.join(BUNDLES_DIR, shortHash);
  if (compactBundle && prebundle && isCompactBundleReady(compactDir)) {
    const entry = {
      status: 'READY',
      worktreePath: compactDir,
      bundlePath: path.join(compactDir, BUNDLE_FILENAME),
      compact: true,
      builtAt: existing?.builtAt || new Date().toISOString(),
      lastUsed: new Date().toISOString()
    };
    commitMap[fullCommit] = entry;
    saveCommitMap(commitMap);
    syncCommitStatusToDb(fullCommit, entry, { skipDbSync });
    return entry;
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

  const useTempBuildWt = Boolean(compactBundle && prebundle);
  const buildWorktreePath = useTempBuildWt
    ? path.join(WORKTREES_DIR, `${shortHash}-build`)
    : path.join(WORKTREES_DIR, shortHash);

  let verifiedCleanCheckout = false;
  try {
    if (useTempBuildWt && fs.existsSync(buildWorktreePath)) {
      removeWorktreeCleanly(buildWorktreePath);
    }
    createSparseWorktree(buildWorktreePath, fullCommit);
    try {
      const checkedOutHead = runGit(['-C', buildWorktreePath, 'rev-parse', 'HEAD']);
      verifiedCleanCheckout = checkedOutHead === fullCommit && fs.existsSync(path.join(buildWorktreePath, 'package.json'));
    } catch {
      verifiedCleanCheckout = false;
    }

    const missing = REQUIRED_ENGINE_FILES.filter(rel => !fs.existsSync(path.join(buildWorktreePath, rel)));
    if (missing.length > 0) {
      throw new Error(`missing expected engine files: ${missing.slice(0, 3).join(', ')}`);
    }

    const cachedMapsDir = ensureMapsCacheForCommit(fullCommit, buildWorktreePath);
    if (!cachedMapsDir) {
      throw new Error(`failed to populate maps-cache for commit ${shortHash}`);
    }

    let finalEngineDir = buildWorktreePath;
    let bundlePath = null;
    let isCompact = false;

    // Fast path (Napoleon-style zero-npm direct esbuild): if compatible external deps (`zod`,
    // `nanoid`) are already cached in `engine-pool/shared-deps/node_modules`, bundle straight
    // from `packages/<pkg>/src/` in <0.5s without running `npm ci`!
    if (prebundle && compactBundle && hasCompatibleSharedDeps(buildWorktreePath)) {
      fs.mkdirSync(compactDir, { recursive: true });
      const fastBundle = await prebundleEngineWorktree(buildWorktreePath, compactDir, {
        directResolve: true,
        nodePaths: [SHARED_DEPS_NODE_MODULES]
      });
      if (fastBundle) {
        bundlePath = fastBundle;
        linkMapsDirIntoTarget(compactDir, cachedMapsDir);
        const srcTsconfig = path.join(buildWorktreePath, 'tsconfig.json');
        if (fs.existsSync(srcTsconfig)) {
          fs.copyFileSync(srcTsconfig, path.join(compactDir, 'tsconfig.json'));
        }
        if (isCompactBundleReady(compactDir)) {
          finalEngineDir = compactDir;
          isCompact = true;
          removeWorktreeCleanly(buildWorktreePath);
        }
      }
    }

    if (!isCompact) {
      installDependencies(buildWorktreePath);
      syncSharedDepsFromWorktree(buildWorktreePath);

      if (prebundle) {
        if (compactBundle) {
          fs.mkdirSync(compactDir, { recursive: true });
          bundlePath = await prebundleEngineWorktree(buildWorktreePath, compactDir, { directResolve: true });
          if (bundlePath) {
            linkMapsDirIntoTarget(compactDir, cachedMapsDir);
            const srcTsconfig = path.join(buildWorktreePath, 'tsconfig.json');
            if (fs.existsSync(srcTsconfig)) {
              fs.copyFileSync(srcTsconfig, path.join(compactDir, 'tsconfig.json'));
            }
            if (isCompactBundleReady(compactDir)) {
              finalEngineDir = compactDir;
              isCompact = true;
              // Free the temporary ~150 MB git worktree + node_modules immediately!
              removeWorktreeCleanly(buildWorktreePath);
            }
          }
        }

        if (!isCompact) {
          linkMapsDirIntoTarget(buildWorktreePath, cachedMapsDir);
          bundlePath = await prebundleEngineWorktree(buildWorktreePath, buildWorktreePath, { directResolve: true });
          finalEngineDir = buildWorktreePath;
        }
      } else {
        linkMapsDirIntoTarget(buildWorktreePath, cachedMapsDir);
      }
    }

    const entry = {
      status: 'READY',
      worktreePath: finalEngineDir,
      bundlePath: bundlePath || null,
      compact: isCompact,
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
    const classified = classifyBuildError(buildWorktreePath, err.message, { verifiedCleanCheckout });
    if (useTempBuildWt) {
      removeWorktreeCleanly(buildWorktreePath);
    }
    if (!classified.permanent) {
      return {
        status: 'TRANSIENT_ERROR',
        permanent: false,
        worktreePath: buildWorktreePath,
        error: classified.reason
      };
    }
    const entry = {
      status: 'NEEDS_ADAPTER',
      permanent: true,
      worktreePath: null,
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

export async function prewarmCommitsSequential(commits, opts = {}) {
  const results = [];
  for (const commit of commits || []) {
    if (!commit) continue;
    try {
      results.push(await ensureCommitWorktree(commit, opts));
    } catch (err) {
      results.push({ commit, status: 'ERROR', error: err.message });
    }
  }
  return results;
}

/**
 * Prunes ONLY heavy full git worktrees (never tiny <2 MB compact bundles in `engine-pool/bundles/`).
 */
export function pruneExcessWorktrees(maxKeep, protectedCommits = new Set(), { skipDbSync = false } = {}) {
  if (!Number.isInteger(maxKeep) || maxKeep <= 0 || !fs.existsSync(BARE_REPO_DIR)) return 0;
  const commitMap = loadCommitMap();
  const liveHeavy = Object.entries(commitMap)
    .filter(
      ([commit, e]) =>
        e &&
        e.status === 'READY' &&
        !e.compact &&
        e.worktreePath &&
        !e.worktreePath.startsWith(BUNDLES_DIR) &&
        fs.existsSync(e.worktreePath) &&
        !protectedCommits.has(commit)
    )
    .sort((a, b) => Date.parse(a[1].lastUsed || a[1].builtAt || '0') - Date.parse(b[1].lastUsed || b[1].builtAt || '0'));

  const protectedHeavy = [...protectedCommits].filter(c => {
    const e = commitMap[c];
    return e?.status === 'READY' && !e.compact && e.worktreePath && !e.worktreePath.startsWith(BUNDLES_DIR);
  }).length;
  const totalHeavy = liveHeavy.length + protectedHeavy;
  let toRemove = totalHeavy - maxKeep;
  if (toRemove <= 0) return 0;

  let pruned = 0;
  for (const [commit, entry] of liveHeavy) {
    if (toRemove <= 0) break;
    console.log(`[engine-updater] LRU-pruning full worktree ${entry.worktreePath} (${commit.slice(0, 12)})...`);
    removeWorktreeCleanly(entry.worktreePath);
    entry.status = 'PRUNED';
    syncCommitStatusToDb(commit, entry, { skipDbSync });
    pruned += 1;
    toRemove -= 1;
  }
  if (pruned > 0) {
    saveCommitMap(commitMap);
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
    if (
      !Number.isNaN(lastMs) &&
      lastMs < cutoffMs &&
      entry.worktreePath &&
      !entry.compact &&
      !entry.worktreePath.startsWith(BUNDLES_DIR) &&
      fs.existsSync(entry.worktreePath)
    ) {
      console.log(`[engine-updater] Pruning stale worktree ${entry.worktreePath} (${commit})...`);
      removeWorktreeCleanly(entry.worktreePath);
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
  const commitArgs = process.argv.slice(2).filter(a => !a.startsWith('--'));
  const skipDbSync = process.argv.includes('--no-db-sync');
  bootstrapOrFetchMirror({ forceFetch: true });
  if (commitArgs.length > 0) {
    await prewarmCommitsSequential(commitArgs, { skipDbSync });
  }
  pruneStaleWorktrees({ skipDbSync });
}
