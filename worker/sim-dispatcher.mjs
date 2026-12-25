#!/usr/bin/env node
// Distributed & Multithreaded Replay Dispatcher (v2.1).
// Supports BOTH:
// - Coordinator HTTP API mode (--server / REPLAY_SERVER_URL + REPLAY_WORKER_TOKEN) for
//   multi-server scaling across the VM, local PC (via SSH tunnel or HTTPS), and extra helper servers.
// - Local SQLite fallback mode (--local-db) when REPLAY_SERVER_URL / REPLAY_WORKER_TOKEN is unset.
//
// Performance & reliability features:
// - Async prefetch pipeline (concurrency * 2 ahead, RAM-bounded) with zero-copy ArrayBuffer transfer
// - Eliminates hot-path disk zstd roundtrips & 129k playerIdMap IPC cloning
// - Background next-commit worktree pre-warming
// - Local spillover journal (pending-submit.ndjson) so completed results survive network/VM restarts
// - Memory-aware concurrency, per-match watchdog timeout, soft worker RSS/count recycling
// - Dynamic OpenFront rate-budget scaling & cluster 429 cooldown sharing
// - Runtime pause/resume/scale controls for interactive tether.mjs sessions
// AGPL-3.0; integrates @openfront/engine (© OpenFront and Contributors).

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import crypto from 'node:crypto';
import { promisify } from 'node:util';
import { Worker } from 'node:worker_threads';
import { fileURLToPath, pathToFileURL } from 'node:url';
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

export function computeMemoryAwareConcurrency(explicitVal) {
  const parsed = Number(explicitVal);
  if (Number.isFinite(parsed) && parsed >= 1) return Math.min(64, Math.floor(parsed));
  const cpus = Math.max(1, os.availableParallelism ? os.availableParallelism() : os.cpus().length);
  const totalMb = os.totalmem() / 1048576;
  const freeMb = os.freemem() / 1048576;
  const targetRamMb = Math.min(totalMb * 0.48, Math.max(freeMb * 0.7, totalMb * 0.3));
  const ramSlots = Math.max(1, Math.floor(targetRamMb / 450));
  return Math.max(1, Math.min(cpus > 1 ? cpus - 1 : 1, ramSlots));
}

function parseCliArgs(argv) {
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
    saveDesyncSamples: String(process.env.WORKER_SAVE_DESYNC_SAMPLES || 'true').toLowerCase() !== 'false',
    matchTimeoutMs: Number(process.env.WORKER_MATCH_TIMEOUT_MS || 300_000),
    recycleAfter: Number(process.env.WORKER_RECYCLE_AFTER || 250),
    maxRssMb: Number(process.env.WORKER_MAX_RSS_MB || Math.max(1024, Math.floor((os.totalmem() / 1048576) * 0.5))),
    maxWorktrees: Number(process.env.WORKER_MAX_WORKTREES || 0),
    pollMs: Math.max(3_000, Number(process.env.WORKER_POLL_MS || 12_000)),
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
    else if (a === '--no-desync-samples') opts.saveDesyncSamples = false;
    else if (a === '--match-timeout-ms' && argv[i + 1]) opts.matchTimeoutMs = Number(argv[++i]);
    else if (a === '--recycle-after' && argv[i + 1]) opts.recycleAfter = Number(argv[++i]);
    else if (a === '--max-rss-mb' && argv[i + 1]) opts.maxRssMb = Number(argv[++i]);
    else if (a === '--max-worktrees' && argv[i + 1]) opts.maxWorktrees = Number(argv[++i]);
  }
  return opts;
}

function resolveTsxExecArgv() {
  const candidates = [
    process.env.TSX_LOADER_PATH,
    path.join(__dirname, 'node_modules', 'tsx', 'dist', 'loader.mjs'),
    '/opt/node24/lib/node_modules/tsx/dist/loader.mjs'
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) {
      return ['--import', pathToFileURL(p).href];
    }
  }
  return ['--import', 'tsx'];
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
      'User-Agent': `HvN-Elo-Worker/2.1 (${this.platform})`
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
// Local SQLite Fallback Backend (uses matches.map + targeted player lookup)
// ---------------------------------------------------------------------------
class LocalSqliteBackend {
  constructor(dbPath, maxReqPer10s) {
    this.dbPath = dbPath;
    this.maxReqPer10s = maxReqPer10s;
    this.db = new DatabaseSync(dbPath);
    this.db.exec('PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;');
  }

  async claim({ preferredCommit, preferredMap, skipCommits, batchSize }) {
    const skipSet = new Set(skipCommits || []);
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

    const chosen = (preferredCommit && commits.find(c => c.git_commit === preferredCommit)) || commits[0];
    const limit = Math.max(4, Math.min(200, Number(batchSize) || 40));
    const prefMap = preferredMap || '';
    const rows = this.db.prepare(
      `SELECT external_id AS gameId, map, started_at AS startedAt
       FROM matches
       WHERE telemetry_status = 'pending' AND git_commit = ?
       ORDER BY CASE WHEN ? != '' AND map = ? THEN 0 ELSE 1 END, map ASC, started_at ASC
       LIMIT ?`
    ).all(chosen.git_commit, prefMap, prefMap, limit);

    const nextCommitHint = chosen.cnt - rows.length < limit * 2
      ? (commits.find(c => c.git_commit !== chosen.git_commit)?.git_commit || null)
      : null;

    return {
      commit: chosen.git_commit,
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

    // Targeted player_id lookup ONLY for public_ids in this batch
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

// ---------------------------------------------------------------------------
// Core Dispatcher Runtime
// ---------------------------------------------------------------------------
export class ReplayDispatcher {
  constructor(opts) {
    this.opts = opts;
    this.auth = requireOpenFrontAuth();
    this.apiBase = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
    this.dataDir = path.resolve(process.env.HVN_DATA_DIR || path.join(REPO_ROOT, 'data'));
    this.desyncDir = path.join(this.dataDir, 'desync-samples');
    this.workerId = `${opts.label.replace(/[^A-Za-z0-9_.-]/g, '_').slice(0, 28)}-${crypto.randomBytes(3).toString('hex')}`;

    this.targetConcurrency = computeMemoryAwareConcurrency(opts.concurrency);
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
    this.execArgv = resolveTsxExecArgv();

    this.paused = false;
    this.stopping = false;
    this.abortCtrl = new AbortController();

    this.activeCommit = null;
    this.activeWorktreePath = null;
    this.activeMap = null;
    this.workers = [];
    this.skipCommits = new Set();
    this.prewarmingCommits = new Set();

    this.inFlightGameIds = new Set();
    this.submitQueue = [];
    this.submitInProgress = false;
    this.desyncCountsByCommit = new Map();

    // Rolling throughput metrics
    this.startedMs = Date.now();
    this.completedTimestamps = [];
    this.totals = { verified: 0, desync: 0, unsupported: 0, failed: 0, pendingTotal: 0 };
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
    return this.paused;
  }

  adjustConcurrency(delta) {
    const maxCpus = Math.max(1, os.availableParallelism ? os.availableParallelism() : os.cpus().length);
    this.targetConcurrency = Math.max(1, Math.min(maxCpus, this.targetConcurrency + delta));
    console.log(`[sim-dispatcher] target concurrency -> ${this.targetConcurrency}`);
    return this.targetConcurrency;
  }

  async requestStop() {
    if (this.stopping) return;
    this.stopping = true;
    this.abortCtrl.abort();
    console.log('[sim-dispatcher] Graceful shutdown requested — flushing results & releasing leases...');
  }

  spawnOneWorker(worktreePath) {
    const tsconfigPath = path.join(worktreePath, 'tsconfig.json');
    const env = fs.existsSync(tsconfigPath)
      ? { ...process.env, TSX_TSCONFIG_PATH: tsconfigPath }
      : process.env;
    const w = new Worker(this.workerScript, { execArgv: this.execArgv, env });
    return { worker: w, worktreePath, jobsRun: 0, dead: false };
  }

  async terminateAllWorkers() {
    const list = this.workers.splice(0, this.workers.length);
    this.activeCommit = null;
    this.activeWorktreePath = null;
    await Promise.all(list.map(slot => slot.worker.terminate().catch(() => {})));
  }

  async ensureWorkerPool(commit, worktreePath) {
    if (this.activeCommit !== commit) {
      await this.terminateAllWorkers();
      this.activeCommit = commit;
      this.activeWorktreePath = worktreePath;
    }
    while (this.workers.length < this.targetConcurrency) {
      this.workers.push(this.spawnOneWorker(worktreePath));
    }
    while (this.workers.length > this.targetConcurrency) {
      const extra = this.workers.pop();
      if (extra) await extra.worker.terminate().catch(() => {});
    }
    return this.workers;
  }

  async replaceWorkerSlot(slot) {
    slot.dead = true;
    await slot.worker.terminate().catch(() => {});
    if (this.stopping || !this.activeWorktreePath) return;
    const fresh = this.spawnOneWorker(this.activeWorktreePath);
    slot.worker = fresh.worker;
    slot.jobsRun = 0;
    slot.dead = false;
  }

  runSlotTask(slot, task) {
    return new Promise((resolve, reject) => {
      let settled = false;
      const timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        cleanup();
        reject(new Error(`match ${task.gameId} exceeded watchdog timeout (${this.opts.matchTimeoutMs}ms)`));
      }, this.opts.matchTimeoutMs);

      const onMsg = msg => {
        if (settled) return;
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
        clearTimeout(timer);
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

  async flushSubmitQueue(forceAll = false) {
    if (this.submitInProgress) return;
    if (!forceAll && this.submitQueue.length === 0) return;
    this.submitInProgress = true;
    try {
      // First drain any previously spilled results from disk
      const spilled = this.spillover.readAll();
      if (spilled.length > 0) {
        const remaining = [];
        for (let i = 0; i < spilled.length; i += 25) {
          const chunk = spilled.slice(i, i + 25);
          try {
            await this.backend.submit(chunk, this.getMatchesPerMin());
          } catch {
            remaining.push(...spilled.slice(i));
            break;
          }
        }
        this.spillover.replaceAll(remaining);
        if (remaining.length > 0) {
          // Coordinator still unreachable; spill live queue too
          if (this.submitQueue.length > 0) {
            this.spillover.append(this.submitQueue.splice(0, this.submitQueue.length));
          }
          return;
        }
      }

      while (this.submitQueue.length > 0) {
        const batch = this.submitQueue.splice(0, 25);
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

  async processClaimedBatch(commit, worktreePath, matches) {
    const slots = await this.ensureWorkerPool(commit, worktreePath);

    // Bounded async prefetch queue: keeps CPU workers 100% saturated without blowing RAM.
    const maxPrefetchItems = Math.max(2, this.targetConcurrency * 2);
    const maxPrefetchBytes = 256 * 1024 * 1024; // 256 MB cap
    const readyQueue = [];
    let queuedBytes = 0;
    let fetchIdx = 0;
    let fetchDone = false;
    let batchAbortedReason = null;
    const waiters = [];
    const batchGameIds = new Set(matches.map(m => m.gameId));
    const handledGameIds = new Set();

    const notifyWaiters = () => {
      while (waiters.length > 0) waiters.shift()();
    };

    const waitForQueue = () => new Promise(resolve => waiters.push(resolve));

    const fetchOne = async item => {
      try {
        const res = await fetchAuthenticated(
          `${this.apiBase}/public/game/${encodeURIComponent(item.gameId)}`,
          this.auth,
          this.limiter,
          { signal: this.abortCtrl.signal }
        );
        const ab = await res.arrayBuffer();
        return { item, ab, error: null };
      } catch (err) {
        return { item, ab: null, error: err };
      }
    };

    // Producer: up to min(6, concurrency * 2) concurrent HTTP fetches
    const fetchConcurrency = Math.min(6, Math.max(2, this.targetConcurrency));
    const producer = Promise.all(
      Array.from({ length: fetchConcurrency }, async () => {
        while (!this.stopping && !batchAbortedReason) {
          while ((readyQueue.length >= maxPrefetchItems || queuedBytes >= maxPrefetchBytes) && !this.stopping && !batchAbortedReason) {
            await waitForQueue();
          }
          if (this.stopping || batchAbortedReason || fetchIdx >= matches.length) break;
          const item = matches[fetchIdx++];
          const fetched = await fetchOne(item);
          if (fetched.ab) queuedBytes += fetched.ab.byteLength;
          readyQueue.push(fetched);
          notifyWaiters();
        }
      })
    ).finally(() => {
      fetchDone = true;
      notifyWaiters();
    });

    // Consumers: one async loop per worker thread slot
    const consumers = slots.map(async slot => {
      while (!this.stopping && !batchAbortedReason) {
        while (readyQueue.length === 0 && !fetchDone && !this.stopping && !batchAbortedReason) {
          await waitForQueue();
        }
        if (this.stopping || batchAbortedReason) break;
        const next = readyQueue.shift();
        if (!next) break;
        if (next.ab) queuedBytes = Math.max(0, queuedBytes - next.ab.byteLength);
        notifyWaiters();

        const { item, ab, error } = next;
        this.activeMap = item.map || this.activeMap;

        if (error || !ab) {
          if (this.stopping || batchAbortedReason) {
            // Re-release on shutdown/abort instead of marking failed
            break;
          }
          this.totals.failed += 1;
          handledGameIds.add(item.gameId);
          this.inFlightGameIds.delete(item.gameId);
          this.submitQueue.push({
            gameId: item.gameId,
            status: 'failed',
            error: `fetch: ${error?.message || 'empty body'}`
          });
        } else {
          const wantDesyncBuffer = this.wantDesyncSample(commit);
          try {
            const result = await this.runSlotTask(slot, {
              gameId: item.gameId,
              worktreePath,
              replayBuffer: ab,
              wantDesyncBuffer
            });
            slot.jobsRun += 1;
            this.completedTimestamps.push(Date.now());
            handledGameIds.add(item.gameId);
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

            // Soft worker recycle on match count or high RSS to keep V8 heap flat
            const rssMb = process.memoryUsage().rss / 1048576;
            if (slot.jobsRun >= this.opts.recycleAfter || (rssMb > this.opts.maxRssMb && slot.jobsRun >= 10)) {
              await this.replaceWorkerSlot(slot);
            }
          } catch (err) {
            if (isWorktreeEnvError(err)) {
              if (!batchAbortedReason) {
                batchAbortedReason = String(err.message || err).slice(0, 220);
                console.error(
                  `[sim-dispatcher] CRITICAL worktree dependency error on commit ${commit.slice(0, 12)}: ${batchAbortedReason} — aborting batch & releasing leases without marking failed`
                );
                notifyWaiters();
              }
              break;
            }
            console.warn(`[sim-dispatcher] match ${item.gameId} worker error: ${err.message}`);
            this.totals.failed += 1;
            handledGameIds.add(item.gameId);
            this.inFlightGameIds.delete(item.gameId);
            this.submitQueue.push({
              gameId: item.gameId,
              status: 'failed',
              error: String(err.message || err).slice(0, 220)
            });
            // Replace hung/crashed worker immediately
            await this.replaceWorkerSlot(slot);
          }
        }

        if (this.submitQueue.length >= 15) {
          void this.flushSubmitQueue(false);
        }
      }
    });

    await Promise.all([producer, ...consumers]);
    await this.flushSubmitQueue(true);

    if (batchAbortedReason) {
      const unhandled = [...batchGameIds].filter(id => !handledGameIds.has(id));
      for (const id of unhandled) this.inFlightGameIds.delete(id);
      if (unhandled.length > 0 && this.useCoordinator) {
        await this.backend.release(unhandled, false).catch(() => {});
      }
      this.skipCommits.add(commit);
      await this.terminateAllWorkers();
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
      `[sim-dispatcher] started label=${this.opts.label} mode=${this.opts.mode} backend=${this.useCoordinator ? this.opts.serverUrl : 'local-sqlite'} concurrency=${this.targetConcurrency} maxReq10s=${this.maxReqCap} maxRssMb=${this.opts.maxRssMb}`
    );

    const hbTimer = setInterval(() => void this.sendHeartbeat(), 45_000);
    const flushTimer = setInterval(() => void this.flushSubmitQueue(false), 15_000);
    const statusTimer = setInterval(() => {
      const s = this.getStatusSnapshot();
      const eta = s.matchesPerMin > 0.1 && s.pendingTotal > 0
        ? ` eta=~${Math.round(s.pendingTotal / s.matchesPerMin)}m`
        : '';
      console.log(
        `[sim-dispatcher] ${s.paused ? 'PAUSED ' : ''}rate=${s.matchesPerMin}/m | ok=${s.verified} desync=${s.desync} fail=${s.failed} | pending=${s.pendingTotal}${eta} | workers=${s.activeWorkers}/${s.concurrency} rss=${s.rssMb}MB api=${s.apiBudgetPer10s}/10s | commit=${s.commit ? s.commit.slice(0, 10) : '-'} map=${s.map || '-'}`
      );
    }, 15_000);

    try {
      // Flush any leftover spillover from a previous crashed run immediately
      await this.flushSubmitQueue(true);

      while (!this.stopping) {
        if (this.paused) {
          await new Promise(r => setTimeout(r, 2_000));
          continue;
        }

        let claim;
        try {
          claim = await this.backend.claim({
            concurrency: this.targetConcurrency,
            preferredCommit: this.activeCommit,
            preferredMap: this.activeMap,
            readyCommits: getReadyCommitsOnDisk(),
            skipCommits: [...this.skipCommits],
            batchSize: Math.max(8, Math.min(120, this.targetConcurrency * 8)),
            matchesPerMin: this.getMatchesPerMin()
          });
        } catch (err) {
          console.warn(`[sim-dispatcher] claim failed: ${err.message}`);
          if (this.opts.runOnce) break;
          await new Promise(r => setTimeout(r, this.opts.pollMs));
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
          if (this.opts.runOnce) break;
          await new Promise(r => setTimeout(r, this.opts.pollMs));
          continue;
        }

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
            for (const m of matches) {
              this.inFlightGameIds.delete(m.gameId);
              this.submitQueue.push({
                gameId: m.gameId,
                status: 'unsupported',
                error: entry?.error || 'engine commit NEEDS_ADAPTER'
              });
            }
            await this.flushSubmitQueue(true);
          } else {
            // Transient network/git failure: release leases cleanly so another node or retry picks them up
            const ids = matches.map(m => m.gameId);
            for (const id of ids) this.inFlightGameIds.delete(id);
            await this.backend.release(ids, false).catch(() => {});
            await new Promise(r => setTimeout(r, this.opts.pollMs));
          }
          if (this.opts.runOnce) break;
          continue;
        }

        await this.backend.reportCommitStatus({
          gitCommit: claim.commit,
          status: 'READY',
          worktreePath: entry.worktreePath,
          permanent: false
        });

        await this.processClaimedBatch(claim.commit, entry.worktreePath, matches);
        if (this.opts.runOnce) break;
      }
    } finally {
      clearInterval(hbTimer);
      clearInterval(flushTimer);
      clearInterval(statusTimer);
      await this.flushSubmitQueue(true);
      if (this.useCoordinator) {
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
