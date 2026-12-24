#!/usr/bin/env node
// Commit-grouped multithreaded replay dispatcher (Section 3.2 & Section 5.2).
// - Fail-fast OPENFRONT_API_KEY + OPENFRONT_USER_AGENT enforcement
// - 70 req / 10 s authenticated replay fetcher
// - Tier 0 ephemeral Zstd raw queue (data/raw-queue/) deleted immediately after commit
// - Capped 20 desync samples per commit in data/desync-samples/
// - Batched 50-game BEGIN ... COMMIT writes to SQLite player_features
// AGPL-3.0; integrates @openfront/engine (© OpenFront and Contributors).

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { Worker } from 'node:worker_threads';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

import { requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } from './auth.mjs';
import { ensureCommitWorktree } from './engine-updater.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

// Mandatory fail-fast API key & User-Agent gate on boot (Section 0.1)
const AUTH = requireOpenFrontAuth();

const API_BASE = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
const MAX_REQ_PER_10S = Math.min(70, Math.max(1, Number(process.env.WORKER_MAX_REQ_PER_10S || 70)));
const WORKER_CONCURRENCY = Math.max(
  1,
  Number(process.env.WORKER_CONCURRENCY || Math.max(1, os.availableParallelism() - 1))
);
const BATCH_COMMIT_SIZE = 50;
const MAX_DESYNC_SAMPLES_PER_COMMIT = 20;
const POLL_INTERVAL_MS = Math.max(5_000, Number(process.env.WORKER_POLL_MS || 15_000));

const DATA_DIR = path.resolve(process.env.HVN_DATA_DIR || path.join(REPO_ROOT, 'data'));
const RAW_QUEUE_DIR = path.join(DATA_DIR, 'raw-queue');
const DESYNC_SAMPLES_DIR = path.join(DATA_DIR, 'desync-samples');

function resolveSqlitePath() {
  const raw = process.env.DATABASE_URL || path.join(DATA_DIR, 'hvn-elo.db');
  return raw.replace(/^sqlite:\/\//, '').replace(/^sqlite:/, '').split('?')[0];
}

const limiter = new SlidingRateLimiter(MAX_REQ_PER_10S);

function ensureDirs() {
  fs.mkdirSync(RAW_QUEUE_DIR, { recursive: true });
  fs.mkdirSync(DESYNC_SAMPLES_DIR, { recursive: true });
}

function retainDesyncSample(gitCommit, gameId, compressedBuf) {
  const dir = path.join(DESYNC_SAMPLES_DIR, (gitCommit || 'unknown').slice(0, 12));
  fs.mkdirSync(dir, { recursive: true });
  const existing = fs.readdirSync(dir).filter(f => f.endsWith('.json.zst'));
  if (existing.length >= MAX_DESYNC_SAMPLES_PER_COMMIT) return;
  fs.writeFileSync(path.join(dir, `${gameId}.json.zst`), compressedBuf);
}

function runWorkerTask(worker, task) {
  return new Promise((resolve, reject) => {
    const onMsg = msg => {
      cleanup();
      if (msg.ok) resolve(msg.result);
      else reject(new Error(msg.error || 'worker failed'));
    };
    const onErr = err => {
      cleanup();
      reject(err);
    };
    const cleanup = () => {
      worker.off('message', onMsg);
      worker.off('error', onErr);
    };
    worker.on('message', onMsg);
    worker.on('error', onErr);
    // Zero-copy ArrayBuffer transfer to worker_threads (Section 5.2.4)
    worker.postMessage(task, [task.replayBuffer]);
  });
}

function commitBatchToSqlite(db, batch) {
  if (batch.length === 0) return;

  const updateMatchStmt = db.prepare(
    `UPDATE matches
     SET telemetry_status = ?, spawn_phase_end = ?, garbage_time_tick = ?, schema_ver = 2
     WHERE external_id = ?`
  );
  const insertFeatStmt = db.prepare(
    `INSERT OR REPLACE INTO player_features (
       game_id, player_id, is_afk, survival_secs, early_death_legit,
       troops_gen, troops_sent_net, troops_sent_qual, troops_recv,
       gold_gen, gold_sent_net, gold_sent_qual, gold_recv,
       allied_rail_gold, allied_trade_gold,
       nation_kills_milli, nation_spawnkills_milli, bot_kills,
       nation_troops_killed, tank_score, enemy_assets, naval_denial,
       warships_built, warship_effectiveness,
       net_enemy_nuke_dmg, sams_teammate, units_built, structures_fed_milli,
       peak_tiles, active_ticks, unbordered_cap_ticks, unbordered_regen_waste,
       killed_at, betrayals
     ) VALUES (
       ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
     )`
  );

  db.exec('BEGIN IMMEDIATE');
  try {
    for (const item of batch) {
      updateMatchStmt.run(
        item.status,
        item.spawnPhaseEnd ?? null,
        item.garbageTimeTick ?? null,
        item.gameId
      );
      if (item.status === 'verified' && Array.isArray(item.features)) {
        for (const f of item.features) {
          insertFeatStmt.run(
            f.game_id, f.player_id, f.is_afk, f.survival_secs, f.early_death_legit,
            f.troops_gen, f.troops_sent_net, f.troops_sent_qual, f.troops_recv,
            f.gold_gen, f.gold_sent_net, f.gold_sent_qual, f.gold_recv,
            f.allied_rail_gold, f.allied_trade_gold,
            f.nation_kills_milli, f.nation_spawnkills_milli, f.bot_kills,
            f.nation_troops_killed, f.tank_score, f.enemy_assets, f.naval_denial,
            f.warships_built ?? 0, f.warship_effectiveness ?? 0,
            f.net_enemy_nuke_dmg, f.sams_teammate, f.units_built, f.structures_fed_milli,
            f.peak_tiles, f.active_ticks, f.unbordered_cap_ticks, f.unbordered_regen_waste,
            f.killed_at ?? null, f.betrayals
          );
        }
      }
    }
    db.exec('COMMIT');
  } catch (err) {
    db.exec('ROLLBACK');
    throw err;
  }

  // Delete ephemeral Tier 0 raw-queue files immediately after SQLite commit (Section 3.2.1)
  for (const item of batch) {
    if (item.queuePath && fs.existsSync(item.queuePath)) {
      try {
        fs.unlinkSync(item.queuePath);
      } catch {
        // ignore
      }
    }
  }
}

async function processPendingCycle(db, getWorkersForCommit) {
  const pending = db.prepare(
    `SELECT external_id, git_commit, map_id
     FROM matches
     WHERE telemetry_status = 'pending' AND git_commit IS NOT NULL AND git_commit != ''
     ORDER BY git_commit ASC, map_id ASC, started_at ASC
     LIMIT 200`
  ).all();

  if (pending.length === 0) return 0;

  // Build publicID -> player_id map for fast worker serialization
  const playerIdMap = Object.create(null);
  for (const row of db.prepare('SELECT id, external_id FROM players').all()) {
    playerIdMap[row.external_id] = row.id;
  }

  // Group by (git_commit, map_id) so workers keep engine + decoded maps warm
  const groups = new Map();
  for (const row of pending) {
    const key = `${row.git_commit}::${row.map_id ?? ''}`;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(row);
  }

  let processed = 0;
  const commitBuffer = [];

  for (const rows of groups.values()) {
    const commit = rows[0].git_commit;
    const engineEntry = await ensureCommitWorktree(commit);
    if (!engineEntry || engineEntry.status !== 'READY') {
      for (const r of rows) {
        commitBuffer.push({ gameId: r.external_id, status: 'unsupported' });
      }
      if (commitBuffer.length >= BATCH_COMMIT_SIZE) {
        commitBatchToSqlite(db, commitBuffer.splice(0, commitBuffer.length));
      }
      continue;
    }

    const workers = await getWorkersForCommit(commit, engineEntry.worktreePath);
    let cursor = 0;
    await Promise.all(
      workers.map(async worker => {
        while (cursor < rows.length) {
          const row = rows[cursor++];
          const gameId = row.external_id;
          const queuePath = path.join(RAW_QUEUE_DIR, `${gameId}.json.zst`);
          try {
            let compressed;
            if (fs.existsSync(queuePath)) {
              compressed = fs.readFileSync(queuePath);
            } else {
              const res = await fetchAuthenticated(`${API_BASE}/public/game/${encodeURIComponent(gameId)}`, AUTH, limiter);
              const rawBuf = Buffer.from(await res.arrayBuffer());
              compressed = zlib.zstdCompressSync(rawBuf);
              fs.writeFileSync(queuePath, compressed);
            }

            const decompressed = zlib.zstdDecompressSync(compressed);
            const ab = decompressed.buffer.slice(
              decompressed.byteOffset,
              decompressed.byteOffset + decompressed.byteLength
            );

            const result = await runWorkerTask(worker, {
              gameId,
              worktreePath: engineEntry.worktreePath,
              replayBuffer: ab,
              playerIdMap
            });

            if (result.status === 'desync') {
              retainDesyncSample(commit, gameId, compressed);
              commitBuffer.push({ gameId, status: 'desync', queuePath });
            } else if (result.status === 'verified') {
              commitBuffer.push({
                gameId,
                status: 'verified',
                spawnPhaseEnd: result.spawnPhaseEnd,
                garbageTimeTick: result.garbageTimeTick,
                features: result.features,
                queuePath
              });
            } else {
              commitBuffer.push({ gameId, status: 'unsupported', queuePath });
            }
          } catch (err) {
            console.warn(`[sim-dispatcher] match ${gameId} failed: ${err.message}`);
            commitBuffer.push({ gameId, status: 'failed', queuePath });
          }

          processed += 1;
          if (commitBuffer.length >= BATCH_COMMIT_SIZE) {
            commitBatchToSqlite(db, commitBuffer.splice(0, commitBuffer.length));
          }
        }
      })
    );
  }

  if (commitBuffer.length > 0) {
    commitBatchToSqlite(db, commitBuffer.splice(0, commitBuffer.length));
  }
  return processed;
}

function resolveTsxExecArgv() {
  const candidates = [
    process.env.TSX_LOADER_PATH,
    '/opt/node24/lib/node_modules/tsx/dist/loader.mjs',
    path.join(__dirname, 'node_modules', 'tsx', 'dist', 'loader.mjs')
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) {
      return ['--import', pathToFileURL(p).href];
    }
  }
  return ['--import', 'tsx'];
}

async function main() {
  ensureDirs();
  const dbPath = resolveSqlitePath();
  const db = new DatabaseSync(dbPath);
  db.exec('PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;');

  const workerScript = path.join(__dirname, 'sim-worker.ts');
  const execArgv = resolveTsxExecArgv();
  let activeCommit = null;
  let activeWorkers = [];

  async function terminateActiveWorkers() {
    if (activeWorkers.length > 0) {
      const toKill = activeWorkers;
      activeWorkers = [];
      activeCommit = null;
      await Promise.all(toKill.map(w => w.terminate()));
    }
  }

  async function getWorkersForCommit(commit, worktreePath) {
    if (activeCommit === commit && activeWorkers.length > 0) {
      return activeWorkers;
    }
    await terminateActiveWorkers();
    const tsconfigPath = path.join(worktreePath, 'tsconfig.json');
    const env = fs.existsSync(tsconfigPath)
      ? { ...process.env, TSX_TSCONFIG_PATH: tsconfigPath }
      : process.env;
    activeWorkers = Array.from(
      { length: WORKER_CONCURRENCY },
      () => new Worker(workerScript, { execArgv, env })
    );
    activeCommit = commit;
    return activeWorkers;
  }

  const runOnce = process.argv.includes('--once');
  console.log(
    `[sim-dispatcher] started (concurrency=${WORKER_CONCURRENCY}, maxReq10s=${MAX_REQ_PER_10S}, db=${dbPath})`
  );

  try {
    do {
      const count = await processPendingCycle(db, getWorkersForCommit);
      if (runOnce) break;
      if (count === 0) {
        await new Promise(r => setTimeout(r, POLL_INTERVAL_MS));
      }
    } while (true);
  } finally {
    await terminateActiveWorkers();
    db.close();
  }
}

await main();
