#!/usr/bin/env node
// Automated OpenFrontIO bare-repo mirror & commit worktree pool manager (Section 5.1).
// AGPL-3.0; integrates OpenFront engine (© OpenFront and Contributors).

import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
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

function runGit(args, cwd = REPO_ROOT) {
  return execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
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
  const tmp = `${COMMIT_MAP_PATH}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(map, null, 2) + '\n', 'utf8');
  fs.renameSync(tmp, COMMIT_MAP_PATH);
}

export function syncCommitStatusToDb(commitHash, entry) {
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

function resolveSqlitePath() {
  const raw = process.env.DATABASE_URL || path.join(REPO_ROOT, 'data', 'hvn-elo.db');
  return raw.replace(/^sqlite:\/\//, '').replace(/^sqlite:/, '').split('?')[0];
}

export function bootstrapOrFetchMirror() {
  fs.mkdirSync(ENGINE_POOL_DIR, { recursive: true });
  fs.mkdirSync(WORKTREES_DIR, { recursive: true });
  fs.mkdirSync(MAPS_CACHE_DIR, { recursive: true });

  if (!fs.existsSync(BARE_REPO_DIR)) {
    console.log(`[engine-updater] Cloning bare mirror into ${BARE_REPO_DIR}...`);
    runGit(['clone', '--bare', OPENFRONT_GIT_URL, BARE_REPO_DIR]);
  } else {
    console.log('[engine-updater] Fetching latest origin/main & tags...');
    runGit(['--git-dir', BARE_REPO_DIR, 'fetch', 'origin', 'main', '--tags', '--prune']);
  }
}

function acquireLock(shortHash) {
  const lockPath = path.join(ENGINE_POOL_DIR, `${shortHash}.lock`);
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
}

function hashDirectoryTree(dir) {
  if (!fs.existsSync(dir)) return '';
  const hash = crypto.createHash('sha256');
  const walk = cur => {
    for (const ent of fs.readdirSync(cur, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) {
        walk(full);
      } else if (ent.isFile()) {
        hash.update(path.relative(dir, full));
        hash.update(fs.readFileSync(full));
      }
    }
  };
  walk(dir);
  return hash.digest('hex');
}

function linkMapsCache(worktreePath) {
  const mapsDir = path.join(worktreePath, 'resources', 'maps');
  if (!fs.existsSync(mapsDir)) return;
  const hashFile = path.join(MAPS_CACHE_DIR, '.maps-sha256');
  const currentHash = hashDirectoryTree(mapsDir);
  const cachedHash = fs.existsSync(hashFile) ? fs.readFileSync(hashFile, 'utf8').trim() : '';

  if (cachedHash && cachedHash === currentHash) {
    fs.rmSync(mapsDir, { recursive: true, force: true });
    fs.symlinkSync(MAPS_CACHE_DIR, mapsDir, 'dir');
  } else {
    fs.rmSync(MAPS_CACHE_DIR, { recursive: true, force: true });
    fs.cpSync(mapsDir, MAPS_CACHE_DIR, { recursive: true });
    fs.writeFileSync(hashFile, `${currentHash}\n`, 'utf8');
  }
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

export async function ensureCommitWorktree(gitCommit) {
  const fullCommit = String(gitCommit || '').trim();
  if (!fullCommit) {
    throw new Error('gitCommit is required');
  }
  const shortHash = fullCommit.slice(0, 12);
  const commitMap = loadCommitMap();
  const existing = commitMap[fullCommit];
  if (existing && existing.status === 'READY' && existing.worktreePath && fs.existsSync(existing.worktreePath)) {
    existing.lastUsed = new Date().toISOString();
    saveCommitMap(commitMap);
    syncCommitStatusToDb(fullCommit, existing);
    return existing;
  }

  bootstrapOrFetchMirror();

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
    linkMapsCache(worktreePath);

    // Install & build only headless workspaces required by sim-worker.ts
    execFileSync(
      'npm',
      ['ci', '--workspace=@openfront/engine', '--workspace=@openfront/engine-api', '--workspace=@openfront/shared', '--include-workspace-root=false'],
      { cwd: worktreePath, stdio: 'inherit' }
    );
    execFileSync(
      'npm',
      ['run', 'build', '--workspace=@openfront/shared', '--workspace=@openfront/engine-api', '--workspace=@openfront/engine', '--if-present'],
      { cwd: worktreePath, stdio: 'inherit' }
    );

    const entry = {
      status: 'READY',
      worktreePath,
      builtAt: new Date().toISOString(),
      lastUsed: new Date().toISOString()
    };
    const updated = loadCommitMap();
    updated[fullCommit] = entry;
    saveCommitMap(updated);
    syncCommitStatusToDb(fullCommit, entry);
    return entry;
  } catch (err) {
    const entry = {
      status: 'NEEDS_ADAPTER',
      worktreePath,
      error: err.message,
      builtAt: new Date().toISOString(),
      lastUsed: new Date().toISOString()
    };
    const updated = loadCommitMap();
    updated[fullCommit] = entry;
    saveCommitMap(updated);
    syncCommitStatusToDb(fullCommit, entry);
    await sendAdapterAlert(fullCommit, err.message);
    return entry;
  } finally {
    release();
  }
}

export function pruneStaleWorktrees() {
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
      syncCommitStatusToDb(commit, entry);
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
  const commitArg = process.argv[2];
  bootstrapOrFetchMirror();
  if (commitArg) {
    await ensureCommitWorktree(commitArg);
  }
  pruneStaleWorktrees();
}
