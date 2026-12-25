#!/usr/bin/env node
// Distributed & Multithreaded Streaming Replay Dispatcher (v2.2).
// Supports BOTH:
// - Coordinator HTTP API mode (--server / REPLAY_SERVER_URL + REPLAY_WORKER_TOKEN) for
//   multi-server scaling across the VM, local PC (via SSH tunnel or HTTPS), and extra helper servers.
// - Local SQLite fallback mode (--local-db) when REPLAY_SERVER_URL / REPLAY_WORKER_TOKEN is unset.
//
// Performance & reliability features:
// - Continuous watermark streaming pipeline (eliminates batch-barrier straggler stalls & cold transitions)
// - Persistent cross-commit worker pool with (worktree, map) cache-affinity work selection
// - Native Node 24+ TypeScript workers (execArgv=[], zero tsx/esbuild per-isolate overhead)
// - V8 resourceLimits per worker isolate (slashes committed virtual memory by >65%)
// - Progress-aware liveness + hard watchdog timeout for 15,000-tick marathon matches
// - Background next-commit bundle pre-warming & local spillover journal (pending-submit.ndjson)
// - Dynamic OpenFront rate-budget scaling, cluster 429 cooldown sharing & live TTY scaling
// AGPL-3.0; integrates @openfront/engine (© OpenFront and Contributors).

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import crypto from 'node:crypto';
import { promisify } from 'node:util';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

import { requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } from './auth.mjs';
import { ensureCommitWorktree, getReadyCommitsOnDisk } from './engine-updater.mjs';

const zstdCompressAsync = promisify(zlib.zstdCompress);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

function loadDotEnvIfPresent(filePath) {
  if (!fs.existsSync(filePath)) return;
  for (const rawLine of fs.readFileSync(filePath, 'utf8').split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith('#')) continue;
    const eq = line.indexOf('=');
    if (eq <= 0) continue;
    const k = line.slice(0, eq).trim();
    let v = line.slice(eq + 1).trim();
    if ((v.startsWith('"') && v.endsWith('"')) || (v.startsWith("'") && v.endsWith("'"))) {
      v = v.slice(1, -1);
    }
    if (!(k in process.env)) process.env[k] = v;
  }
}

loadDotEnvIfPresent(path.join(REPO_ROOT, '.env'));

export function computeMemoryAwareConcurrency(explicitVal, { quiet = false, spread = false } = {}) {
  const parsed = Number(explicitVal);
  if (Number.isFinite(parsed) && parsed >= 1) return Math.min(64, Math.floor(parsed));
  const cpus = Math.max(1, os.availableParallelism ? os.availableParallelism() : os.cpus().length);
  const totalMb = os.totalmem() / 1048576;
  const freeMb = os.freemem() / 1048576;
  const targetRamMb = Math.min(totalMb * 0.52, Math.max(freeMb * 0.72, totalMb * 0.34));
  const ramSlots = Math.max(1, Math.floor(targetRamMb / 340));
  const auto = Math.max(1, Math.min(cpus > 1 ? cpus - 1 : 1, ramSlots));
  if (spread) {
    // Spread small per-thread workloads across half the logical cores (2..8) to avoid single-core Turbo Boost hotspots
    const spreadTarget = Math.max(2, Math.min(8, Math.floor(cpus / 2) || 2));
    return Math.max(1, Math.min(spreadTarget, auto));
  }
  if (quiet) {
    return Math.max(1, Math.min(2, Math.floor(cpus / 4) || 1, auto));
  }
  return auto;
}

function parseCliArgs(argv) {
  const totalMb = os.totalmem() / 1048576;
  const opts = {
    serverUrl: process.env.REPLAY_SERVER_URL || '',
    workerToken: process.env.REPLAY_WORKER_TOKEN || '',
    label: process.env.WORKER_LABEL || `${os.hostname().slice(0, 20)}-${process.platform}`,
    mode: process.env.WORKER_MODE || 'backfill',
    transport: process.env.WORKER_TRANSPORT || 'http',
    concurrency: process.env.WORKER_CONCURRENCY || '',
    maxReqPer10s: Number(process.env.WORKER_MAX_REQ_PER_10S || 70),
    ownApiKey: String(process.env.OPENFRONT_SHARED_KEY || 'true').toLowerCase() === 'false',
    localDb: false,
    runOnce: false,
    isLocalVm: String(process.env.WORKER_IS_LOCAL_VM || 'false').toLowerCase() === 'true',
    highPriority: String(process.env.WORKER_HIGH_PRIORITY || 'false').toLowerCase() === 'true',
    quiet: String(process.env.WORKER_QUIET || 'false').toLowerCase() === 'true',
    spread: String(process.env.WORKER_SPREAD || 'false').toLowerCase() === 'true',
    cpuDuty: Number(process.env.WORKER_CPU_DUTY || 0),
    cooldownMs: Number(process.env.WORKER_COOLDOWN_MS || 0),
    saveDesyncSamples: String(process.env.WORKER_SAVE_DESYNC_SAMPLES || 'true').toLowerCase() !== 'false',
    matchTimeoutMs: Number(process.env.WORKER_MATCH_TIMEOUT_MS || 480_000),
    progressStallMs: Number(process.env.WORKER_PROGRESS_STALL_MS || 180_000),
    recycleAfter: Number(process.env.WORKER_RECYCLE_AFTER || 300),
    maxRssMb: Number(process.env.WORKER_MAX_RSS_MB || Math.max(1024, Math.floor(totalMb * 0.55))),
    workerOldGenMb: Number(process.env.WORKER_OLD_GEN_MB || (totalMb < 10_000 ? 640 : 896)),
    maxWorktrees: Number(process.env.WORKER_MAX_WORKTREES || 0),
    pollMs: Math.max(2_500, Number(process.env.WORKER_POLL_MS || 10_000)),
    cfAccessId: process.env.CF_ACCESS_CLIENT_ID || '',
    cfAccessSecret: process.env.CF_ACCESS_CLIENT_SECRET || ''
  };

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--server' && argv[i + 1]) opts.serverUrl = argv[++i];
    else if (a === '--token' && argv[i + 1]) opts.workerToken = argv[++i];
    else if (a === '--label' && argv[i + 1]) opts.label = argv[++i];
    else if (a === '--mode' && argv[i + 1]) opts.mode = argv[++i];
    else if (a === '--transport' && argv[i + 1]) opts.transport = argv[++i];
    else if (a === '--concurrency' && argv[i + 1]) opts.concurrency = argv[++i];
    else if (a === '--max-req-10s' && argv[i + 1]) opts.maxReqPer10s = Number(argv[++i]);
    else if (a === '--own-api-key') opts.ownApiKey = true;
    else if (a === '--local-db') opts.localDb = true;
    else if (a === '--once') opts.runOnce = true;
    else if (a === '--local-vm') opts.isLocalVm = true;
    else if (a === '--high-priority') opts.highPriority = true;
    else if (a === '--quiet') opts.quiet = true;
    else if (a === '--spread') opts.spread = true;
    else if (a === '--cpu-duty' && argv[i + 1]) opts.cpuDuty = Number(argv[++i]);
    else if (a === '--cooldown-ms' && argv[i + 1]) opts.cooldownMs = Number(argv[++i]);
    else if (a === '--no-desync-samples') opts.saveDesyncSamples = false;
    else if (a === '--match-timeout-ms' && argv[i + 1]) opts.matchTimeoutMs = Number(argv[++i]);
    else if (a === '--recycle-after' && argv[i + 1]) opts.recycleAfter = Number(argv[++i]);
    else if (a === '--max-rss-mb' && argv[i + 1]) opts.maxRssMb = Number(argv[++i]);
    else if (a === '--worker-old-gen-mb' && argv[i + 1]) opts.workerOldGenMb = Number(argv[++i]);
    else if (a === '--max-worktrees' && argv[i + 1]) opts.maxWorktrees = Number(argv[++i]);
  }
  return opts;
}

function resolveSqlitePath(dataDir) {
  const raw = process.env.DATABASE_URL || path.join(dataDir, 'hvn-elo.db');
  return raw.replace(/^sqlite:\/\//, '').replace(/^sqlite:/, '').split('?')[0];
}

// ---------------------------------------------------------------------------
// Local Result Spillover Journal (zero lost CPU work on network/VM restarts)
// ---------------------------------------------------------------------------
export class SpilloverJournal {
  constructor(filePath) {
    this.filePath = filePath;
  }

  append(results) {
    if (!results || results.length === 0) return;
    fs.mkdirSync(path.dirname(this.filePath), { recursive: true });
    const lines = results.map(r => JSON.stringify(r)).join('\n') + '\n';
    fs.appendFileSync(this.filePath, lines, 'utf8');
  }

  readAll() {
    if (!fs.existsSync(this.filePath)) return [];
    const raw = fs.readFileSync(this.filePath, 'utf8');
    const out = [];
    for (const line of raw.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      try {
        out.push(JSON.parse(trimmed));
      } catch {
        // skip corrupted partial line
      }
    }
    return out;
  }

  replaceAll(remaining) {
    if (!remaining || remaining.length === 0) {
      try {
        fs.unlinkSync(this.filePath);
      } catch {
        // ignore
      }
      return;
    }
    fs.mkdirSync(path.dirname(this.filePath), { recursive: true });
    const tmp = `${this.filePath}.${process.pid}.tmp`;
    fs.writeFileSync(tmp, remaining.map(r => JSON.stringify(r)).join('\n') + '\n', 'utf8');
    fs.renameSync(tmp, this.filePath);
  }
}

// ---------------------------------------------------------------------------
// Coordinator HTTP Backend (/api/worker/*)
// ---------------------------------------------------------------------------
class CoordinatorBackend {
  constructor({ serverUrl, token, cfAccessId, cfAccessSecret, workerId, label, platform, transport, mode, sharedApiKey, maxReqPer10s, isLocalVm }) {
    this.baseUrl = serverUrl.replace(/\/+$/, '');
    this.token = token;
    this.cfAccessId = cfAccessId;
    this.cfAccessSecret = cfAccessSecret;
    this.workerId = workerId;
    this.label = label;
    this.platform = platform;
    this.transport = transport;
    this.mode = mode;
    this.sharedApiKey = sharedApiKey;
    this.maxReqPer10s = maxReqPer10s;
    this.isLocalVm = isLocalVm;
  }

  async postJson(endpoint, body, { retries = 4, timeoutMs = 20_000 } = {}) {
    const url = `${this.baseUrl}${endpoint}`;
    const headers = {
      'Content-Type': 'application/json',
      Accept: 'application/json',
      Authorization: `Bearer ${this.token}`,
      'User-Agent': `HvN-Elo-Worker/2.2 (${this.platform})`
    };
    if (this.cfAccessId && this.cfAccessSecret) {
      headers['CF-Access-Client-Id'] = this.cfAccessId;
      headers['CF-Access-Client-Secret'] = this.cfAccessSecret;
    }

    let lastErr;
    for (let attempt = 1; attempt <= retries; attempt++) {
      try {
        const res = await fetch(url, {
          method: 'POST',
          headers,
          body: JSON.stringify(body),
          signal: AbortSignal.timeout(timeoutMs)
        });
        if (res.ok) {
          return await res.json();
        }
        const text = await res.text().catch(() => '');
        if (res.status === 401 || res.status === 403 || res.status === 503) {
          throw new Error(`Coordinator ${endpoint} HTTP ${res.status}: ${text.slice(0, 200)}`);
        }
        lastErr = new Error(`Coordinator ${endpoint} HTTP ${res.status}: ${text.slice(0, 200)}`);
      } catch (err) {
        lastErr = err;
        if (String(err.message).includes('HTTP 401') || String(err.message).includes('HTTP 503')) {
          throw err;
        }
      }
      if (attempt < retries) {
        await new Promise(r => setTimeout(r, Math.min(15_000, 750 * (2 ** (attempt - 1)))));
      }
    }
    throw lastErr;
  }

  async claim({ concurrency, preferredCommit, preferredMap, readyCommits, skipCommits, batchSize, matchesPerMin }) {
    return this.postJson('/api/worker/claim', {
      workerId: this.workerId,
      label: this.label,
      platform: this.platform,
      transport: this.transport,
      mode: this.mode,
      concurrency,
      sharedApiKey: this.sharedApiKey,
      maxReqPer10s: this.maxReqPer10s,
      preferredCommit: preferredCommit || null,
      preferredMap: preferredMap || null,
      readyCommits,
      skipCommits,
      batchSize,
      matchesPerMin
    });
  }

  async heartbeat({ concurrency, status, currentCommit, currentMap, activeGameIds, matchesPerMin, rateLimitCooldownMs }) {
    return this.postJson('/api/worker/heartbeat', {
      workerId: this.workerId,
      label: this.label,
      concurrency,
      status,
      currentCommit: currentCommit || null,
      currentMap: currentMap || null,
      activeGameIds,
      matchesPerMin,
      rateLimitCooldownMs: rateLimitCooldownMs || null,
      sharedApiKey: this.sharedApiKey,
      maxReqPer10s: this.maxReqPer10s
    }, { retries: 2, timeoutMs: 10_000 });
  }

  async submit(results, matchesPerMin) {
    return this.postJson('/api/worker/submit', {
      workerId: this.workerId,
      matchesPerMin,
      results
    }, { retries: 5, timeoutMs: 30_000 });
  }

  async release(gameIds, markOffline = false) {
    return this.postJson('/api/worker/release', {
      workerId: this.workerId,
      gameIds,
      markOffline
    }, { retries: 2, timeoutMs: 8_000 });
  }

  async reportCommitStatus({ gitCommit, status, worktreePath, error, permanent }) {
    try {
      await this.postJson('/api/worker/commit-status', {
        workerId: this.workerId,
        gitCommit,
        status,
        isLocalVm: this.isLocalVm,
        worktreePath: this.isLocalVm ? worktreePath : null,
        error: error || null,
        permanent: Boolean(permanent)
      }, { retries: 2, timeoutMs: 8_000 });
    } catch {
      // non-fatal
    }
  }

  close() {}
}

// ---------------------------------------------------------------------------
// Local SQLite Fallback Backend (supports overlapping pipelined claims)
// ---------------------------------------------------------------------------
class LocalSqliteBackend {
  constructor(dbPath, maxReqPer10s) {
    this.dbPath = dbPath;
    this.maxReqPer10s = maxReqPer10s;
    this.db = new DatabaseSync(dbPath);
    this.db.exec('PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;');
  }

  async claim({ preferredCommit, preferredMap, skipCommits, excludeGameIds, batchSize }) {
    const skipSet = new Set(skipCommits || []);
    const excludeSet = new Set(excludeGameIds || []);
    const commits = this.db.prepare(
      `SELECT git_commit, COUNT(*) AS cnt, MAX(started_at) AS latest
       FROM matches
       WHERE telemetry_status = 'pending' AND git_commit IS NOT NULL AND git_commit != ''
       GROUP BY git_commit
       ORDER BY latest DESC, cnt DESC`
    ).all().filter(r => !skipSet.has(r.git_commit));

    const pendingTotal = Number(
      this.db.prepare("SELECT COUNT(*) AS c FROM matches WHERE telemetry_status = 'pending'").get()?.c || 0
    );

    if (commits.length === 0) {
      return {
        commit: null,
        nextCommitHint: null,
        matches: [],
        openfrontReqPer10s: this.maxReqPer10s,
        cooldownMs: 0,
        pendingTotal
      };
    }

    const limit = Math.max(4, Math.min(200, Number(batchSize) || 40));
    const prefMap = preferredMap || '';
    const orderedCommits = preferredCommit
      ? [
          ...commits.filter(c => c.git_commit === preferredCommit),
          ...commits.filter(c => c.git_commit !== preferredCommit)
        ]
      : commits;

    let chosen = orderedCommits[0];
    let rows = [];
    for (const cand of orderedCommits) {
      const fetchLimit = limit + excludeSet.size;
      const candidates = this.db.prepare(
        `SELECT external_id AS gameId, map, started_at AS startedAt
         FROM matches
         WHERE telemetry_status = 'pending' AND git_commit = ?
         ORDER BY CASE WHEN ? != '' AND map = ? THEN 0 ELSE 1 END, map ASC, started_at ASC
         LIMIT ?`
      ).all(cand.git_commit, prefMap, prefMap, fetchLimit);
      const filtered = candidates.filter(r => !excludeSet.has(r.gameId)).slice(0, limit);
      if (filtered.length > 0) {
        chosen = cand;
        rows = filtered;
        break;
      }
    }

    const nextCommitHint = chosen.cnt - rows.length < limit * 2
      ? (commits.find(c => c.git_commit !== chosen.git_commit)?.git_commit || null)
      : null;

    return {
      commit: rows.length > 0 ? chosen.git_commit : null,
      nextCommitHint,
      matches: rows,
      openfrontReqPer10s: this.maxReqPer10s,
      cooldownMs: 0,
      pendingTotal
    };
  }

  async heartbeat() {
    return { ok: true, openfrontReqPer10s: this.maxReqPer10s, cooldownMs: 0 };
  }

  async submit(results) {
    if (!results || results.length === 0) return { accepted: 0, skipped: 0, featureRows: 0 };

    const distinctPubs = new Set();
    for (const item of results) {
      if (item.status === 'verified' && Array.isArray(item.features)) {
        for (const f of item.features) {
          if (f.public_id) distinctPubs.add(f.public_id);
        }
      }
    }
    const pubToId = new Map();
    const pubArr = [...distinctPubs];
    for (let i = 0; i < pubArr.length; i += 400) {
      const chunk = pubArr.slice(i, i + 400);
      const placeholders = chunk.map(() => '?').join(', ');
      const rows = this.db
        .prepare(`SELECT id, external_id FROM players WHERE external_id IN (${placeholders})`)
        .all(...chunk);
      for (const r of rows) pubToId.set(r.external_id, r.id);
    }

    const updateMatchStmt = this.db.prepare(
      `UPDATE matches
       SET telemetry_status = ?, spawn_phase_end = COALESCE(?, spawn_phase_end),
           garbage_time_tick = COALESCE(?, garbage_time_tick), schema_ver = 2
       WHERE external_id = ? AND telemetry_status IN ('pending', 'failed')`
    );
    const insertFeatStmt = this.db.prepare(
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

    let accepted = 0;
    let skipped = 0;
    let featureRows = 0;
    this.db.exec('BEGIN IMMEDIATE');
    try {
      for (const item of results) {
        const res = updateMatchStmt.run(
          item.status,
          item.spawnPhaseEnd ?? null,
          item.garbageTimeTick ?? null,
          item.gameId
        );
        if (Number(res.changes || 0) === 0) {
          skipped += 1;
          continue;
        }
        accepted += 1;
        if (item.status === 'verified' && Array.isArray(item.features)) {
          for (const f of item.features) {
            const pid = typeof f.player_id === 'number' ? f.player_id : pubToId.get(f.public_id);
            if (typeof pid !== 'number') continue;
            insertFeatStmt.run(
              item.gameId, pid, f.is_afk, f.survival_secs, f.early_death_legit,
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
            featureRows += 1;
          }
        }
      }
      this.db.exec('COMMIT');
    } catch (err) {
      this.db.exec('ROLLBACK');
      throw err;
    }
    return { accepted, skipped, featureRows };
  }

  async release() {
    return { released: 0 };
  }

  async reportCommitStatus() {}

  close() {
    this.db.close();
  }
}

function isWorktreeEnvError(err) {
  const msg = String(err?.message || err || '');
  return (
    msg.includes('Cannot find package') ||
    msg.includes('Cannot find module') ||
    msg.includes('ERR_MODULE_NOT_FOUND') ||
    msg.includes('ERR_PACKAGE_PATH_NOT_EXPORTED')
  );
}

const HEAVY_MAP_NAMES = new Set([
  'world',
  'world 4000',
  'giant world map',
  'giant world',
  'baikal nuke wars',
  'europe',
  'europe classic',
  'asia',
  'africa',
  'north america',
  'south america',
  'united states',
  'mare nostrum',
  'france',
  'earth',
  'oceania'
]);

export function isHeavyMap(mapName) {
  if (!mapName) return false;
  return HEAVY_MAP_NAMES.has(String(mapName).trim().toLowerCase());
}

/**
 * Selects the best prefetched match for a worker slot to maximize in-worker L1/NavMesh/Bundle cache hits
 * while respecting optional heavy-map concurrency throttling (inspired by Napoleon's RAM-aware scheduler):
 *   1. When `preferNonHeavy` is true, prefers non-heavy maps first (exact affinity -> worktree -> FIFO)
 *   2. Exact (worktreePath, map) match
 *   3. Same worktreePath match
 *   4. FIFO oldest item (never leaves a slot idle if only heavy maps remain)
 */
export function takeNextReadyForSlot(
  readyQueue,
  preferredWorktreePath,
  preferredMap,
  { preferNonHeavy = false } = {}
) {
  if (readyQueue.length === 0) return null;

  const pickWithFilter = predicate => {
    if (preferredWorktreePath && preferredMap) {
      const exactIdx = readyQueue.findIndex(
        entry =>
          predicate(entry) &&
          entry.worktreePath === preferredWorktreePath &&
          entry.item?.map === preferredMap
      );
      if (exactIdx >= 0) return readyQueue.splice(exactIdx, 1)[0];
    }
    if (preferredWorktreePath) {
      const wtIdx = readyQueue.findIndex(
        entry => predicate(entry) && entry.worktreePath === preferredWorktreePath
      );
      if (wtIdx >= 0) return readyQueue.splice(wtIdx, 1)[0];
    }
    const anyIdx = readyQueue.findIndex(predicate);
    if (anyIdx >= 0) return readyQueue.splice(anyIdx, 1)[0];
    return null;
  };

  if (preferNonHeavy) {
    const light = pickWithFilter(entry => !isHeavyMap(entry.item?.map));
    if (light) return light;
  }

  return pickWithFilter(() => true);
}

// ---------------------------------------------------------------------------
// Core Streaming Dispatcher Runtime
// ---------------------------------------------------------------------------
export class ReplayDispatcher {
  constructor(opts) {
    this.opts = opts;
    this.auth = requireOpenFrontAuth();
    this.apiBase = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
    this.dataDir = path.resolve(process.env.HVN_DATA_DIR || path.join(REPO_ROOT, 'data'));
    this.desyncDir = path.join(this.dataDir, 'desync-samples');
    this.workerId = `${opts.label.replace(/[^A-Za-z0-9_.-]/g, '_').slice(0, 28)}-${crypto.randomBytes(3).toString('hex')}`;

    this.quiet = Boolean(opts.quiet);
    this.spread = Boolean(opts.spread);
    const rawDuty = Number(opts.cpuDuty);
    this.cpuDuty =
      Number.isFinite(rawDuty) && rawDuty > 0
        ? Math.max(10, Math.min(100, Math.round(rawDuty)))
        : this.spread
          ? 28
          : this.quiet
            ? 55
            : 100;
    const rawCooldown = Number(opts.cooldownMs);
    this.cooldownMs =
      Number.isFinite(rawCooldown) && rawCooldown > 0
        ? Math.min(10_000, Math.round(rawCooldown))
        : this.spread
          ? 300
          : this.quiet
            ? 250
            : 0;
    if (this.quiet || this.spread) {
      this.opts.highPriority = false;
    }

    this.targetConcurrency = computeMemoryAwareConcurrency(opts.concurrency, {
      quiet: this.quiet,
      spread: this.spread
    });
    this.maxReqCap = Math.min(opts.ownApiKey ? 180 : 120, Math.max(4, Number(opts.maxReqPer10s) || 70));
    this.pendingCooldownReportMs = 0;

    this.limiter = new SlidingRateLimiter(this.maxReqCap, {
      onRateLimited: ms => {
        if (!this.opts.ownApiKey) {
          this.pendingCooldownReportMs = Math.max(this.pendingCooldownReportMs, ms);
        }
      }
    });

    this.useCoordinator = Boolean(!opts.localDb && opts.serverUrl && opts.workerToken);
    this.backend = this.useCoordinator
      ? new CoordinatorBackend({
          serverUrl: opts.serverUrl,
          token: opts.workerToken,
          cfAccessId: opts.cfAccessId,
          cfAccessSecret: opts.cfAccessSecret,
          workerId: this.workerId,
          label: opts.label,
          platform: `${process.platform}-${process.arch}`,
          transport: opts.transport,
          mode: opts.mode,
          sharedApiKey: !opts.ownApiKey,
          maxReqPer10s: this.maxReqCap,
          isLocalVm: opts.isLocalVm
        })
      : new LocalSqliteBackend(resolveSqlitePath(this.dataDir), this.maxReqCap);

    this.spillover = new SpilloverJournal(path.join(this.dataDir, 'pending-submit.ndjson'));
    this.workerScript = path.join(__dirname, 'sim-worker.ts');

    this.paused = false;
    this.stopping = false;
    this.abortCtrl = new AbortController();

    this.activeCommit = null;
    this.activeMap = null;
    this.workers = [];
    this.nextSlotId = 1;
    this.skipCommits = new Set();
    this.prewarmingCommits = new Set();
    this.reportedReadyCommits = new Set();

    // Streaming pipeline queues
    this.fetchQueue = [];
    this.readyQueue = [];
    this.queuedBytes = 0;
    this.activeSimCount = 0;
    this.activeHeavySimCount = 0;
    this.activeFetchCount = 0;
    this.claimerExhausted = false;
    this.pipelineWaiters = [];

    const totalMb = os.totalmem() / 1048576;
    this.maxPrefetchBytes = (totalMb < 12_000 ? 128 : 256) * 1024 * 1024;

    this.inFlightGameIds = new Set();
    this.submitQueue = [];
    this.submitInProgress = false;
    this.desyncCountsByCommit = new Map();

    // Rolling throughput metrics
    this.startedMs = Date.now();
    this.completedTimestamps = [];
    this.totals = { verified: 0, desync: 0, unsupported: 0, failed: 0, pendingTotal: 0 };
  }

  notifyPipeline() {
    while (this.pipelineWaiters.length > 0) {
      const wake = this.pipelineWaiters.shift();
      if (wake) wake();
    }
  }

  waitForPipeline(timeoutMs = 0) {
    return new Promise(resolve => {
      let timer = null;
      const done = () => {
        if (timer) clearTimeout(timer);
        resolve();
      };
      this.pipelineWaiters.push(done);
      if (timeoutMs > 0) {
        timer = setTimeout(() => {
          const idx = this.pipelineWaiters.indexOf(done);
          if (idx >= 0) this.pipelineWaiters.splice(idx, 1);
          resolve();
        }, timeoutMs);
      }
    });
  }

  getMatchesPerMin() {
    const now = Date.now();
    const cutoff = now - 300_000; // 5-min rolling window
    while (this.completedTimestamps.length > 0 && this.completedTimestamps[0] < cutoff) {
      this.completedTimestamps.shift();
    }
    if (this.completedTimestamps.length === 0) return 0;
    const spanMs = Math.max(15_000, now - Math.min(this.completedTimestamps[0], now - 15_000));
    return (this.completedTimestamps.length * 60_000) / spanMs;
  }

  getStatusSnapshot() {
    return {
      workerId: this.workerId,
      label: this.opts.label,
      mode: this.opts.mode,
      backend: this.useCoordinator ? this.opts.serverUrl : 'local-sqlite',
      paused: this.paused,
      concurrency: this.targetConcurrency,
      activeWorkers: this.workers.length,
      busyWorkers: this.activeSimCount,
      prefetched: this.readyQueue.length,
      queuedFetch: this.fetchQueue.length,
      inFlight: this.inFlightGameIds.size,
      commit: this.activeCommit,
      map: this.activeMap,
      matchesPerMin: Number(this.getMatchesPerMin().toFixed(2)),
      apiBudgetPer10s: this.limiter.getMaxReq(),
      rssMb: Math.round(process.memoryUsage().rss / 1048576),
      pendingSubmit: this.submitQueue.length,
      ...this.totals
    };
  }

  togglePause() {
    this.paused = !this.paused;
    console.log(`[sim-dispatcher] ${this.paused ? 'PAUSED claiming new matches (draining active)' : 'RESUMED claiming matches'}`);
    this.notifyPipeline();
    return this.paused;
  }

  adjustConcurrency(delta) {
    const maxCpus = Math.max(1, os.availableParallelism ? os.availableParallelism() : os.cpus().length);
    this.targetConcurrency = Math.max(1, Math.min(maxCpus, this.targetConcurrency + delta));
    console.log(`[sim-dispatcher] target concurrency -> ${this.targetConcurrency}`);
    this.syncWorkerSlots();
    this.notifyPipeline();
    return this.targetConcurrency;
  }

  async requestStop() {
    if (this.stopping) return;
    this.stopping = true;
    this.abortCtrl.abort();
    this.notifyPipeline();
    console.log('[sim-dispatcher] Graceful shutdown requested — flushing results & releasing leases...');
  }

  spawnWorkerThread() {
    return new Worker(this.workerScript, {
      execArgv: [],
      resourceLimits: {
        maxOldGenerationSizeMb: Math.max(384, this.opts.workerOldGenMb || 640),
        maxYoungGenerationSizeMb: 64
      }
    });
  }

  createWorkerSlot() {
    const slot = {
      id: this.nextSlotId++,
      worker: this.spawnWorkerThread(),
      jobsRun: 0,
      busy: false,
      retiring: false,
      lastWorktreePath: null,
      lastMap: null,
      loopPromise: null
    };
    slot.loopPromise = this.runWorkerSlotLoop(slot);
    return slot;
  }

  syncWorkerSlots() {
    if (this.stopping) return;
    const activeSlots = this.workers.filter(s => !s.retiring);
    let toAdd = this.targetConcurrency - activeSlots.length;
    while (toAdd > 0) {
      this.workers.push(this.createWorkerSlot());
      toAdd--;
    }
    if (activeSlots.length > this.targetConcurrency) {
      let toRetire = activeSlots.length - this.targetConcurrency;
      for (let i = activeSlots.length - 1; i >= 0 && toRetire > 0; i--) {
        activeSlots[i].retiring = true;
        toRetire--;
      }
    }
  }

  async terminateAllWorkers() {
    const list = this.workers.splice(0, this.workers.length);
    for (const slot of list) slot.retiring = true;
    this.notifyPipeline();
    await Promise.all(list.map(slot => slot.worker.terminate().catch(() => {})));
  }

  async replaceWorkerThread(slot) {
    await slot.worker.terminate().catch(() => {});
    if (this.stopping || slot.retiring) return;
    slot.worker = this.spawnWorkerThread();
    slot.jobsRun = 0;
    slot.lastWorktreePath = null;
    slot.lastMap = null;
  }

  runSlotTask(slot, task) {
    return new Promise((resolve, reject) => {
      let settled = false;
      const hardTimeoutMs = Math.max(60_000, this.opts.matchTimeoutMs || 480_000);
      const stallTimeoutMs = Math.min(hardTimeoutMs, Math.max(45_000, this.opts.progressStallMs || 180_000));

      const hardTimer = setTimeout(() => {
        if (settled) return;
        settled = true;
        cleanup();
        reject(new Error(`match ${task.gameId} exceeded hard watchdog timeout (${hardTimeoutMs}ms)`));
      }, hardTimeoutMs);

      let stallTimer = null;
      const armStallTimer = () => {
        if (stallTimer) clearTimeout(stallTimer);
        stallTimer = setTimeout(() => {
          if (settled) return;
          settled = true;
          cleanup();
          reject(new Error(`match ${task.gameId} stalled without tick progress for ${stallTimeoutMs}ms`));
        }, stallTimeoutMs);
      };
      armStallTimer();

      const onMsg = msg => {
        if (settled || !msg) return;
        if (msg.type === 'progress') {
          armStallTimer();
          return;
        }
        settled = true;
        cleanup();
        if (msg.ok) resolve(msg.result);
        else reject(new Error(msg.error || 'worker failed'));
      };
      const onErr = err => {
        if (settled) return;
        settled = true;
        cleanup();
        reject(err);
      };
      const onExit = code => {
        if (settled) return;
        settled = true;
        cleanup();
        reject(new Error(`worker exited unexpectedly (code=${code})`));
      };
      const cleanup = () => {
        clearTimeout(hardTimer);
        if (stallTimer) clearTimeout(stallTimer);
        slot.worker.off('message', onMsg);
        slot.worker.off('error', onErr);
        slot.worker.off('exit', onExit);
      };
      slot.worker.on('message', onMsg);
      slot.worker.on('error', onErr);
      slot.worker.on('exit', onExit);
      slot.worker.postMessage(task, [task.replayBuffer]);
    });
  }

  wantDesyncSample(commit) {
    if (!this.opts.saveDesyncSamples) return false;
    const key = (commit || 'unknown').slice(0, 12);
    let count = this.desyncCountsByCommit.get(key);
    if (count === undefined) {
      const dir = path.join(this.desyncDir, key);
      count = fs.existsSync(dir) ? fs.readdirSync(dir).filter(f => f.endsWith('.json.zst')).length : 0;
      this.desyncCountsByCommit.set(key, count);
    }
    return count < 20;
  }

  async saveDesyncSampleAsync(commit, gameId, arrayBuffer) {
    if (!arrayBuffer || !this.wantDesyncSample(commit)) return;
    const key = (commit || 'unknown').slice(0, 12);
    const dir = path.join(this.desyncDir, key);
    fs.mkdirSync(dir, { recursive: true });
    const count = this.desyncCountsByCommit.get(key) || 0;
    if (count >= 20) return;
    this.desyncCountsByCommit.set(key, count + 1);
    try {
      const compressed = await zstdCompressAsync(Buffer.from(arrayBuffer));
      await fs.promises.writeFile(path.join(dir, `${gameId}.json.zst`), compressed);
    } catch {
      // ignore non-critical sample write error
    }
  }

  prewarmCommitInBackground(commit) {
    if (!commit || this.prewarmingCommits.has(commit) || this.skipCommits.has(commit)) return;
    if (getReadyCommitsOnDisk().includes(commit)) return;
    this.prewarmingCommits.add(commit);
    ensureCommitWorktree(commit, {
      skipDbSync: this.useCoordinator,
      maxWorktrees: this.opts.maxWorktrees
    })
      .then(entry => {
        if (entry) {
          this.backend.reportCommitStatus({
            gitCommit: commit,
            status: entry.status === 'READY' ? 'READY' : entry.status === 'NEEDS_ADAPTER' ? 'NEEDS_ADAPTER' : 'PENDING',
            worktreePath: entry.worktreePath,
            error: entry.error,
            permanent: Boolean(entry.permanent)
          });
        }
      })
      .catch(() => {})
      .finally(() => {
        this.prewarmingCommits.delete(commit);
      });
  }

  async abortCommitMatches(commit, reason) {
    this.skipCommits.add(commit);
    console.error(
      `[sim-dispatcher] CRITICAL worktree dependency error on commit ${commit.slice(0, 12)}: ${reason} — purging queued items & releasing leases`
    );
    const toRelease = [];

    for (let i = this.fetchQueue.length - 1; i >= 0; i--) {
      if (this.fetchQueue[i].commit === commit) {
        const [removed] = this.fetchQueue.splice(i, 1);
        this.inFlightGameIds.delete(removed.gameId);
        toRelease.push(removed.gameId);
      }
    }
    for (let i = this.readyQueue.length - 1; i >= 0; i--) {
      if (this.readyQueue[i].commit === commit) {
        const [removed] = this.readyQueue.splice(i, 1);
        if (removed.ab) this.queuedBytes = Math.max(0, this.queuedBytes - removed.ab.byteLength);
        this.inFlightGameIds.delete(removed.item.gameId);
        toRelease.push(removed.item.gameId);
      }
    }

    this.notifyPipeline();
    if (toRelease.length > 0 && this.useCoordinator) {
      await this.backend.release(toRelease, false).catch(() => {});
    }
  }

  async flushSubmitQueue(forceAll = false) {
    if (this.submitInProgress) return;
    if (!forceAll && this.submitQueue.length === 0) return;
    this.submitInProgress = true;
    try {
      const spilled = this.spillover.readAll();
      if (spilled.length > 0) {
        const remaining = [];
        for (let i = 0; i < spilled.length; i += 40) {
          const chunk = spilled.slice(i, i + 40);
          try {
            await this.backend.submit(chunk, this.getMatchesPerMin());
          } catch {
            remaining.push(...spilled.slice(i));
            break;
          }
        }
        this.spillover.replaceAll(remaining);
        if (remaining.length > 0) {
          if (this.submitQueue.length > 0) {
            this.spillover.append(this.submitQueue.splice(0, this.submitQueue.length));
          }
          return;
        }
      }

      while (this.submitQueue.length > 0) {
        const batch = this.submitQueue.splice(0, 40);
        try {
          await this.backend.submit(batch, this.getMatchesPerMin());
        } catch (err) {
          console.warn(`[sim-dispatcher] submit failed (${err.message}) — spilling ${batch.length} result(s) to pending-submit.ndjson`);
          this.spillover.append(batch);
          if (this.submitQueue.length > 0) {
            this.spillover.append(this.submitQueue.splice(0, this.submitQueue.length));
          }
          break;
        }
      }
    } finally {
      this.submitInProgress = false;
    }
  }

  async sendHeartbeat() {
    if (!this.useCoordinator) return;
    try {
      const cooldownToReport = this.pendingCooldownReportMs;
      this.pendingCooldownReportMs = 0;
      const resp = await this.backend.heartbeat({
        concurrency: this.targetConcurrency,
        status: this.paused ? 'paused' : 'active',
        currentCommit: this.activeCommit,
        currentMap: this.activeMap,
        activeGameIds: [...this.inFlightGameIds],
        matchesPerMin: this.getMatchesPerMin(),
        rateLimitCooldownMs: cooldownToReport || null
      });
      if (resp?.openfrontReqPer10s) {
        this.limiter.setMaxReq(Math.min(this.maxReqCap, resp.openfrontReqPer10s));
      }
      if (resp?.cooldownMs > 0 && !this.opts.ownApiKey) {
        this.limiter.applyClusterCooldown(resp.cooldownMs);
      }
      if (typeof resp?.pendingTotal === 'number') {
        this.totals.pendingTotal = resp.pendingTotal;
      }
    } catch (err) {
      console.warn(`[sim-dispatcher] heartbeat warning: ${err.message}`);
    }
  }

  async runClaimerLoop() {
    let claimedOnce = false;
    while (!this.stopping) {
      if (this.paused) {
        await this.waitForPipeline(2_000);
        continue;
      }
      if (this.opts.runOnce && claimedOnce) {
        this.claimerExhausted = true;
        this.notifyPipeline();
        return;
      }

      const lowWatermark = Math.max(4, this.targetConcurrency * 2);
      const buffered = this.fetchQueue.length + this.readyQueue.length + this.activeFetchCount;
      if (buffered >= lowWatermark) {
        await this.waitForPipeline(1_500);
        continue;
      }

      const claimBatchSize = Math.max(8, Math.min(96, this.targetConcurrency * 6));
      let claim;
      try {
        claim = await this.backend.claim({
          concurrency: this.targetConcurrency,
          preferredCommit: this.activeCommit,
          preferredMap: this.activeMap,
          readyCommits: getReadyCommitsOnDisk(),
          skipCommits: [...this.skipCommits],
          excludeGameIds: [...this.inFlightGameIds],
          batchSize: claimBatchSize,
          matchesPerMin: this.getMatchesPerMin()
        });
      } catch (err) {
        console.warn(`[sim-dispatcher] claim failed: ${err.message}`);
        if (this.opts.runOnce) {
          this.claimerExhausted = true;
          this.notifyPipeline();
          return;
        }
        await this.waitForPipeline(this.opts.pollMs);
        continue;
      }

      if (claim?.openfrontReqPer10s) {
        this.limiter.setMaxReq(Math.min(this.maxReqCap, claim.openfrontReqPer10s));
      }
      if (claim?.cooldownMs > 0 && !this.opts.ownApiKey) {
        this.limiter.applyClusterCooldown(claim.cooldownMs);
      }
      if (typeof claim?.pendingTotal === 'number') {
        this.totals.pendingTotal = claim.pendingTotal;
      }

      const matches = Array.isArray(claim?.matches) ? claim.matches : [];
      if (!claim?.commit || matches.length === 0) {
        if (this.opts.runOnce) {
          this.claimerExhausted = true;
          this.notifyPipeline();
          return;
        }
        await this.waitForPipeline(this.opts.pollMs);
        continue;
      }

      claimedOnce = true;
      for (const m of matches) this.inFlightGameIds.add(m.gameId);

      if (claim.nextCommitHint) {
        this.prewarmCommitInBackground(claim.nextCommitHint);
      }

      const entry = await ensureCommitWorktree(claim.commit, {
        skipDbSync: this.useCoordinator,
        maxWorktrees: this.opts.maxWorktrees
      });

      if (!entry || entry.status !== 'READY') {
        const isPermanent = Boolean(entry?.permanent);
        await this.backend.reportCommitStatus({
          gitCommit: claim.commit,
          status: isPermanent ? 'NEEDS_ADAPTER' : 'PENDING',
          worktreePath: entry?.worktreePath,
          error: entry?.error,
          permanent: isPermanent
        });
        if (isPermanent) {
          this.skipCommits.add(claim.commit);
          console.warn(
            `[sim-dispatcher] commit ${claim.commit.slice(0, 12)} failed locally (${entry?.error || 'NEEDS_ADAPTER'}); skipping on this worker and releasing ${matches.length} lease(s) back to pending`
          );
        }
        // Always release leased matches back to 'pending' on commit-build errors so a local
        // checkout/env failure on one worker never permanently poisons valid matches as 'unsupported'
        // when other workers already have the commit READY.
        const ids = matches.map(m => m.gameId);
        for (const id of ids) this.inFlightGameIds.delete(id);
        await this.backend.release(ids, false).catch(() => {});
        if (!isPermanent) {
          await this.waitForPipeline(this.opts.pollMs);
        }
        continue;
      }

      if (!this.reportedReadyCommits.has(claim.commit)) {
        this.reportedReadyCommits.add(claim.commit);
        void this.backend.reportCommitStatus({
          gitCommit: claim.commit,
          status: 'READY',
          worktreePath: entry.worktreePath,
          permanent: false
        });
      }

      this.activeCommit = claim.commit;
      for (const m of matches) {
        this.fetchQueue.push({
          ...m,
          commit: claim.commit,
          worktreePath: entry.worktreePath
        });
      }
      this.notifyPipeline();
    }
    this.claimerExhausted = true;
    this.notifyPipeline();
  }

  async runFetcherLoop() {
    while (!this.stopping) {
      const maxPrefetchItems = Math.max(3, this.targetConcurrency * 2);
      if (
        this.fetchQueue.length === 0 ||
        this.readyQueue.length >= maxPrefetchItems ||
        this.queuedBytes >= this.maxPrefetchBytes
      ) {
        if (this.claimerExhausted && this.fetchQueue.length === 0) return;
        await this.waitForPipeline(1_000);
        continue;
      }

      const item = this.fetchQueue.shift();
      if (!item) continue;
      this.activeFetchCount++;
      this.notifyPipeline();

      let ab = null;
      let error = null;
      try {
        const res = await fetchAuthenticated(
          `${this.apiBase}/public/game/${encodeURIComponent(item.gameId)}`,
          this.auth,
          this.limiter,
          { signal: this.abortCtrl.signal }
        );
        ab = await res.arrayBuffer();
      } catch (err) {
        error = err;
      } finally {
        this.activeFetchCount--;
      }

      if (this.stopping) break;
      if (this.skipCommits.has(item.commit)) {
        this.inFlightGameIds.delete(item.gameId);
        if (this.useCoordinator) {
          void this.backend.release([item.gameId], false).catch(() => {});
        }
        this.notifyPipeline();
        continue;
      }

      if (ab) this.queuedBytes += ab.byteLength;
      this.readyQueue.push({
        item,
        commit: item.commit,
        worktreePath: item.worktreePath,
        ab,
        error
      });
      this.notifyPipeline();
    }
  }

  async runWorkerSlotLoop(slot) {
    try {
      while (!this.stopping && !slot.retiring) {
        const maxHeavy =
          this.targetConcurrency >= 3
            ? Math.max(1, Math.floor(this.targetConcurrency * 0.6))
            : this.targetConcurrency;
        const next = takeNextReadyForSlot(this.readyQueue, slot.lastWorktreePath, slot.lastMap, {
          preferNonHeavy: this.activeHeavySimCount >= maxHeavy
        });
        if (!next) {
          if (
            this.claimerExhausted &&
            this.fetchQueue.length === 0 &&
            this.activeFetchCount === 0 &&
            this.readyQueue.length === 0
          ) {
            break;
          }
          await this.waitForPipeline(1_000);
          continue;
        }

        if (next.ab) {
          this.queuedBytes = Math.max(0, this.queuedBytes - next.ab.byteLength);
        }
        this.notifyPipeline();

        const { item, commit, worktreePath, ab, error } = next;
        this.activeCommit = commit;
        this.activeMap = item.map || this.activeMap;

        if (error || !ab) {
          if (this.stopping) break;
          this.totals.failed += 1;
          this.inFlightGameIds.delete(item.gameId);
          this.submitQueue.push({
            gameId: item.gameId,
            status: 'failed',
            error: `fetch: ${error?.message || 'empty body'}`
          });
        } else {
          const heavy = isHeavyMap(item.map);
          slot.busy = true;
          this.activeSimCount++;
          if (heavy) this.activeHeavySimCount++;
          const wantDesyncBuffer = this.wantDesyncSample(commit);
          try {
            const result = await this.runSlotTask(slot, {
              gameId: item.gameId,
              worktreePath,
              replayBuffer: ab,
              wantDesyncBuffer,
              cpuDuty: this.cpuDuty,
              dutyStaggerMs: this.cpuDuty < 100 ? ((slot.id * 19) % 100) : 0
            });
            slot.jobsRun += 1;
            slot.lastWorktreePath = worktreePath;
            slot.lastMap = item.map || null;
            this.completedTimestamps.push(Date.now());
            this.inFlightGameIds.delete(item.gameId);

            if (result.status === 'verified') {
              this.totals.verified += 1;
              this.submitQueue.push({
                gameId: item.gameId,
                status: 'verified',
                spawnPhaseEnd: result.spawnPhaseEnd,
                garbageTimeTick: result.garbageTimeTick,
                features: result.features
              });
            } else if (result.status === 'desync') {
              this.totals.desync += 1;
              if (result.replayBuffer) {
                void this.saveDesyncSampleAsync(commit, item.gameId, result.replayBuffer);
              }
              this.submitQueue.push({
                gameId: item.gameId,
                status: 'desync',
                error: `desync@tick=${result.tick} exp=${result.expectedHash} act=${result.actualHash}`
              });
            } else {
              this.totals.unsupported += 1;
              this.submitQueue.push({
                gameId: item.gameId,
                status: 'unsupported',
                error: result.reason || 'unsupported replay payload'
              });
            }

            const rssMb = process.memoryUsage().rss / 1048576;
            if (slot.jobsRun >= this.opts.recycleAfter || (rssMb > this.opts.maxRssMb && slot.jobsRun >= 12)) {
              await this.replaceWorkerThread(slot);
            } else if (this.cooldownMs > 0 && !this.stopping) {
              await new Promise(r => setTimeout(r, this.cooldownMs));
            }
          } catch (err) {
            if (isWorktreeEnvError(err)) {
              this.inFlightGameIds.delete(item.gameId);
              if (this.useCoordinator) {
                await this.backend.release([item.gameId], false).catch(() => {});
              }
              await this.abortCommitMatches(commit, String(err.message || err).slice(0, 220));
              await this.replaceWorkerThread(slot);
            } else if (this.stopping) {
              break;
            } else {
              console.warn(`[sim-dispatcher] match ${item.gameId} worker error: ${err.message}`);
              this.totals.failed += 1;
              this.inFlightGameIds.delete(item.gameId);
              this.submitQueue.push({
                gameId: item.gameId,
                status: 'failed',
                error: String(err.message || err).slice(0, 220)
              });
              await this.replaceWorkerThread(slot);
            }
          } finally {
            slot.busy = false;
            this.activeSimCount = Math.max(0, this.activeSimCount - 1);
            if (heavy) this.activeHeavySimCount = Math.max(0, this.activeHeavySimCount - 1);
            this.notifyPipeline();
          }
        }

        if (this.submitQueue.length >= 15) {
          void this.flushSubmitQueue(false);
        }
      }
    } finally {
      await slot.worker.terminate().catch(() => {});
      const idx = this.workers.indexOf(slot);
      if (idx >= 0) this.workers.splice(idx, 1);
    }
  }

  async waitForAllSlots() {
    while (this.workers.length > 0) {
      const current = [...this.workers];
      await Promise.all(current.map(s => s.loopPromise));
    }
  }

  async run() {
    fs.mkdirSync(this.dataDir, { recursive: true });
    if (this.opts.saveDesyncSamples) fs.mkdirSync(this.desyncDir, { recursive: true });

    if (!this.opts.highPriority && typeof os.setPriority === 'function') {
      try {
        os.setPriority(os.constants.priority.PRIORITY_BELOW_NORMAL);
      } catch {
        // ignore if unsupported
      }
    }

    console.log(
      `[sim-dispatcher] started label=${this.opts.label} mode=${this.opts.mode} backend=${this.useCoordinator ? this.opts.serverUrl : 'local-sqlite'} concurrency=${this.targetConcurrency} cpuDuty=${this.cpuDuty}% cooldownMs=${this.cooldownMs} maxReq10s=${this.maxReqCap} maxRssMb=${this.opts.maxRssMb} oldGenMb=${this.opts.workerOldGenMb}`
    );

    const hbTimer = setInterval(() => void this.sendHeartbeat(), 45_000);
    const flushTimer = setInterval(() => void this.flushSubmitQueue(false), 10_000);
    const statusTimer = setInterval(() => {
      const s = this.getStatusSnapshot();
      const eta = s.matchesPerMin > 0.1 && s.pendingTotal > 0
        ? ` eta=~${Math.round(s.pendingTotal / s.matchesPerMin)}m`
        : '';
      console.log(
        `[sim-dispatcher] ${s.paused ? 'PAUSED ' : ''}rate=${s.matchesPerMin}/m | ok=${s.verified} desync=${s.desync} fail=${s.failed} | pending=${s.pendingTotal}${eta} | workers=${s.busyWorkers}/${s.activeWorkers}(target=${s.concurrency}) buf=${s.prefetched}+${s.queuedFetch} rss=${s.rssMb}MB api=${s.apiBudgetPer10s}/10s | commit=${s.commit ? s.commit.slice(0, 10) : '-'} map=${s.map || '-'}`
      );
    }, 15_000);

    try {
      await this.flushSubmitQueue(true);

      this.syncWorkerSlots();
      const fetchPoolSize = 6;
      const claimer = this.runClaimerLoop();
      const fetchers = Array.from({ length: fetchPoolSize }, () => this.runFetcherLoop());

      await Promise.all([claimer, ...fetchers, this.waitForAllSlots()]);
    } finally {
      clearInterval(hbTimer);
      clearInterval(flushTimer);
      clearInterval(statusTimer);
      await this.flushSubmitQueue(true);
      if (this.useCoordinator && this.inFlightGameIds.size > 0) {
        await this.backend.release([...this.inFlightGameIds], true).catch(() => {});
      }
      await this.terminateAllWorkers();
      this.backend.close();
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const opts = parseCliArgs(process.argv.slice(2));
  const dispatcher = new ReplayDispatcher(opts);
  const onSignal = () => {
    void dispatcher.requestStop();
  };
  process.on('SIGINT', onSignal);
  process.on('SIGTERM', onSignal);
  await dispatcher.run();
}
