#!/usr/bin/env node
// Distributed & Multithreaded Streaming Replay Dispatcher (telemetry v3).
// Claims matches from the coordinator (REPLAY_SERVER_URL + REPLAY_WORKER_TOKEN), simulates them and
// submits raw facts. The server derives every rating feature, so there is no direct database mode.
//
// Performance & reliability features:
// - Continuous watermark streaming pipeline (eliminates batch-barrier straggler stalls & cold transitions)
// - Persistent cross-commit worker pool with (worktree, map) cache-affinity work selection
// - Native Node 24+ TypeScript workers (execArgv=[], zero tsx/esbuild per-isolate overhead)
// - V8 resourceLimits per worker isolate (slashes committed virtual memory by >65%)
// - Progress-aware liveness + hard watchdog timeout for 15,000-tick marathon matches
// - Background next-commit bundle pre-warming & local spillover journal (pending-submit.ndjson)
// - Network, key and rate-limit trouble returns matches to the queue and never marks them failed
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

import { bearerHeader, requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } from './auth.mjs';
import { ensureCommitWorktree, getReadyCommitsOnDisk } from './engine-updater.mjs';
import { FACTS_VERSION } from './replay-facts.ts';

const zstdCompressAsync = promisify(zlib.zstdCompress);
const gzipAsync = promisify(zlib.gzip);
const SUBMIT_BATCH = 20;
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

/** Memory this process may use: the container limit when there is one, else the machine's RAM. */
export function memoryLimitMb(readFile = f => fs.readFileSync(f, 'utf8')) {
  let limit = os.totalmem() / 1048576;
  const files = ['/sys/fs/cgroup/memory.max', '/sys/fs/cgroup/memory/memory.limit_in_bytes'];
  try {
    // A systemd service (MemoryMax=) has its limit in its own group, not in the root one.
    const own = /^0::(\/.+)$/m.exec(readFile('/proc/self/cgroup'));
    if (own) files.push(`/sys/fs/cgroup${own[1]}/memory.max`);
  } catch {
    // not Linux
  }
  for (const f of files) {
    try {
      const v = Number(readFile(f).trim());
      if (Number.isFinite(v) && v > 0) limit = Math.min(limit, v / 1048576);
    } catch {
      // not a cgroup host
    }
  }
  return limit;
}

/** One thread per CPU for a machine that does nothing else, if the memory allows it. */
export function dedicatedConcurrency(cpus, limitMb) {
  return Math.max(1, Math.min(64, cpus, Math.floor((limitMb * 0.85 - 500) / 700)));
}

/**
 * Threads an autoscaled worker needs: enough to finish what waits in about ten minutes, up to
 * `max`, and none when nothing waits.
 */
export function autoscaleThreads(waiting, avgSimMs, max, drainMs = 600_000) {
  if (waiting <= 0) return 0;
  return Math.max(1, Math.min(max, Math.ceil((waiting * avgSimMs) / drainMs)));
}

export function computeMemoryAwareConcurrency(explicitVal, { quiet = false, spread = false, dedicated = false } = {}) {
  const parsed = Number(explicitVal);
  if (Number.isFinite(parsed) && parsed >= 1) return Math.min(64, Math.floor(parsed));
  const cpus = Math.max(1, os.availableParallelism ? os.availableParallelism() : os.cpus().length);
  if (dedicated) return dedicatedConcurrency(cpus, memoryLimitMb());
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
  const totalMb = memoryLimitMb();
  const opts = {
    serverUrl: process.env.REPLAY_SERVER_URL || '',
    workerToken: process.env.REPLAY_WORKER_TOKEN || '',
    label: process.env.WORKER_LABEL || `${os.hostname().slice(0, 20)}-${process.platform}`,
    mode: process.env.WORKER_MODE || 'backfill',
    transport: process.env.WORKER_TRANSPORT || 'http',
    concurrency: process.env.WORKER_CONCURRENCY || '',
    maxReqPer10s: Number(process.env.WORKER_MAX_REQ_PER_10S || 70),
    ownApiKey: String(process.env.OPENFRONT_SHARED_KEY || 'true').toLowerCase() === 'false',
    prebuiltOnly: String(process.env.WORKER_PREBUILT_ONLY || 'false').toLowerCase() === 'true',
    dedicated: String(process.env.WORKER_DEDICATED || 'false').toLowerCase() === 'true',
    autoscale: String(process.env.WORKER_AUTOSCALE || 'false').toLowerCase() === 'true',
    restAfterMs: Math.max(0, Number(process.env.WORKER_REST_AFTER_SECS || 120)) * 1000,
    restPollMs: Math.max(5, Number(process.env.WORKER_REST_POLL_SECS || 30)) * 1000,
    maxRuntimeSecs: Number(process.env.WORKER_MAX_RUNTIME_SECS || 0),
    runOnce: false,
    isLocalVm: String(process.env.WORKER_IS_LOCAL_VM || 'false').toLowerCase() === 'true',
    highPriority: String(process.env.WORKER_HIGH_PRIORITY || 'false').toLowerCase() === 'true',
    quiet: String(process.env.WORKER_QUIET || 'false').toLowerCase() === 'true',
    spread: String(process.env.WORKER_SPREAD || 'false').toLowerCase() === 'true',
    cpuDuty: Number(process.env.WORKER_CPU_DUTY || 0),
    cooldownMs: Number(process.env.WORKER_COOLDOWN_MS || 0),
    saveDesyncSamples: String(process.env.WORKER_SAVE_DESYNC_SAMPLES || 'true').toLowerCase() !== 'false',
    matchTimeoutMs: Number(process.env.WORKER_MATCH_TIMEOUT_MS || 1_800_000),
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
    else if (a === '--prebuilt-only') opts.prebuiltOnly = true;
    else if (a === '--dedicated') opts.dedicated = true;
    else if (a === '--autoscale') opts.autoscale = true;
    else if (a === '--max-runtime-secs' && argv[i + 1]) opts.maxRuntimeSecs = Number(argv[++i]);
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
  constructor({ serverUrl, token, cfAccessId, cfAccessSecret, workerId, label, platform, transport, mode, sharedApiKey, maxReqPer10s, isLocalVm, prebuiltOnly }) {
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
    this.prebuiltOnly = Boolean(prebuiltOnly);
  }

  async postJson(endpoint, body, { retries = 4, timeoutMs = 20_000, compress = false } = {}) {
    const url = `${this.baseUrl}${endpoint}`;
    const headers = {
      'Content-Type': 'application/json',
      Accept: 'application/json',
      ...bearerHeader(this.token),
      'User-Agent': `HvN-Elo-Worker/3.0 (${this.platform})`
    };
    if (this.cfAccessId && this.cfAccessSecret) {
      headers['CF-Access-Client-Id'] = this.cfAccessId;
      headers['CF-Access-Client-Secret'] = this.cfAccessSecret;
    }

    let payload = JSON.stringify(body);
    if (compress) {
      payload = await gzipAsync(payload);
      headers['Content-Encoding'] = 'gzip';
    }

    let lastErr;
    for (let attempt = 1; attempt <= retries; attempt++) {
      try {
        const res = await fetch(url, {
          method: 'POST',
          headers,
          body: payload,
          signal: AbortSignal.timeout(timeoutMs)
        });
        if (res.ok) {
          return await res.json();
        }
        const text = await res.text().catch(() => '');
        lastErr = Object.assign(
          new Error(`Coordinator ${endpoint} HTTP ${res.status}: ${text.slice(0, 200)}`),
          { status: res.status }
        );
      } catch (err) {
        lastErr = err;
      }
      // Only a timeout, a rate limit or a server error can go away by asking again.
      const st = lastErr.status;
      if (st && st < 500 && st !== 408 && st !== 429) break;
      if (attempt < retries) {
        await new Promise(r => setTimeout(r, Math.min(15_000, 750 * (2 ** (attempt - 1)))));
      }
    }
    throw lastErr;
  }

  async claim({ concurrency, preferredCommit, preferredMap, readyCommits, skipCommits, batchSize, matchesPerMin }) {
    return this.postJson('/api/worker/claim', {
      workerId: this.workerId,
      telemetryVersion: FACTS_VERSION,
      onlyReadyCommits: this.prebuiltOnly,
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
      telemetryVersion: FACTS_VERSION,
      matchesPerMin,
      results
    }, { retries: 5, timeoutMs: 60_000, compress: true });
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

}

/** What to do about a failed replay download. Only a missing replay says anything about the match. */
export function classifyFetchError(err) {
  const status = Number(err?.status) || 0;
  if (status === 404 || status === 410) return 'missing';
  if (status === 401) return 'key';
  return 'transient';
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

    this.dedicated = Boolean(opts.dedicated);
    this.quiet = Boolean(opts.quiet) && !this.dedicated;
    this.spread = Boolean(opts.spread) && !this.dedicated;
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
    } else if (this.dedicated) {
      this.opts.highPriority = true;
    }

    this.targetConcurrency = computeMemoryAwareConcurrency(opts.concurrency, {
      quiet: this.quiet,
      spread: this.spread,
      dedicated: this.dedicated
    });
    // Autoscaling moves targetConcurrency between 0 (resting) and this many threads.
    this.maxThreads = this.targetConcurrency;
    this.avgSimMs = 60_000;
    this.idleSince = Date.now();
    if (opts.autoscale) this.targetConcurrency = 0;
    this.maxReqCap = Math.min(opts.ownApiKey ? 180 : 120, Math.max(4, Number(opts.maxReqPer10s) || 70));
    this.pendingCooldownReportMs = 0;

    this.limiter = new SlidingRateLimiter(this.maxReqCap, {
      onRateLimited: ms => {
        if (!this.opts.ownApiKey) {
          this.pendingCooldownReportMs = Math.max(this.pendingCooldownReportMs, ms);
        }
      }
    });

    if (!opts.serverUrl || !opts.workerToken) {
      throw new Error('REPLAY_SERVER_URL and REPLAY_WORKER_TOKEN are required');
    }
    this.backend = new CoordinatorBackend({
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
      isLocalVm: opts.isLocalVm,
      prebuiltOnly: opts.prebuiltOnly
    });

    // Circuit breaker for downloads. API replays and map files can fail independently.
    this.trouble = { api: { streak: 0, trips: 0 }, map: { streak: 0, trips: 0 } };
    this.keyStreak = 0;
    this.breakerUntil = 0;

    this.spillover = new SpilloverJournal(path.join(this.dataDir, 'pending-submit.ndjson'));
    this.workerScript = path.join(__dirname, 'sim-worker.ts');

    this.paused = false;
    this.stopping = false;
    this.draining = false;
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
      backend: this.opts.serverUrl,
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
    if (this.opts.autoscale) {
      this.maxThreads = Math.max(1, Math.min(maxCpus, this.maxThreads + delta));
      console.log(`[sim-dispatcher] autoscaling up to ${this.maxThreads} thread(s)`);
      this.autoscale();
      return this.maxThreads;
    }
    this.targetConcurrency = Math.max(1, Math.min(maxCpus, this.targetConcurrency + delta));
    console.log(`[sim-dispatcher] target concurrency -> ${this.targetConcurrency}`);
    this.syncWorkerSlots();
    this.notifyPipeline();
    return this.targetConcurrency;
  }

  /** Match the threads to the work. Threads that are not needed end and free their memory. */
  autoscale() {
    if (!this.opts.autoscale || this.stopping || this.draining) return;
    // Only matches this worker could claim count: others may wait for an engine it cannot run.
    const own = this.inFlightGameIds.size;
    const waiting = own > 0 ? Math.max(own, this.totals.pendingTotal) : 0;
    let want = autoscaleThreads(waiting, this.avgSimMs, this.maxThreads);
    // Grow at any time, shrink only to rest: restarting threads halfway costs more than it saves.
    if (want > 0) want = Math.max(want, Math.min(this.targetConcurrency, this.maxThreads));
    if (want > 0) this.idleSince = Date.now();
    else if (Date.now() - this.idleSince < this.opts.restAfterMs) return;
    if (want === this.targetConcurrency) return;
    this.targetConcurrency = want;
    console.log(
      want > 0
        ? `[sim-dispatcher] autoscale: ${waiting} waiting -> ${want} thread(s)`
        : '[sim-dispatcher] autoscale: nothing to do, resting'
    );
    this.syncWorkerSlots();
    this.notifyPipeline();
  }

  /** Finish the running matches, take no new ones, and give everything else back. */
  startDraining() {
    if (this.draining || this.stopping) return;
    this.draining = true;
    const ids = [...this.fetchQueue, ...this.readyQueue.map(r => r.item)].map(m => m.gameId);
    this.fetchQueue.length = 0;
    this.readyQueue.length = 0;
    this.queuedBytes = 0;
    void this.releaseMatches(ids);
    this.notifyPipeline();
    console.log('[sim-dispatcher] draining: finishing running matches...');
  }

  async requestStop() {
    if (this.stopping) return;
    this.stopping = true;
    this.abortCtrl.abort();
    this.notifyPipeline();
    console.log('[sim-dispatcher] Graceful shutdown requested — flushing results & releasing leases...');
  }

  /** Stop for a reason that waiting cannot fix. Leases are released on the way out. */
  fatalStop(reason, exitCode) {
    if (this.stopping) return;
    console.error(`[sim-dispatcher] STOPPED: ${reason}`);
    process.exitCode = exitCode;
    void this.requestStop();
  }

  async releaseMatches(ids) {
    for (const id of ids) this.inFlightGameIds.delete(id);
    if (ids.length > 0) await this.backend.release(ids, false).catch(() => {});
  }

  noteDownloadOk(source) {
    this.trouble[source] = { streak: 0, trips: 0 };
    if (source === 'api') this.keyStreak = 0;
  }

  /** Downloads that fail for reasons outside the match: back off, then give up on this machine. */
  noteDownloadTrouble(source, err, kind = 'transient') {
    if (kind === 'key' && ++this.keyStreak >= 3) {
      this.fatalStop('OpenFront rejected the API key (HTTP 401). Check OPENFRONT_API_KEY.', 3);
      return;
    }
    const t = this.trouble[source];
    t.streak += 1;
    if (t.streak < 5 || Date.now() < this.breakerUntil) return;
    t.streak = 0;
    t.trips += 1;
    if (t.trips >= 8) {
      this.fatalStop(`downloads keep failing: ${err.message}`, 4);
      return;
    }
    const waitMs = Math.min(300_000, this.breakerBaseMs * 2 ** (t.trips - 1));
    this.breakerUntil = Date.now() + waitMs;
    console.warn(`[sim-dispatcher] downloads failing (${err.message}); pausing ${Math.round(waitMs / 1000)}s and returning queued matches`);
    const queued = this.fetchQueue.splice(0, this.fetchQueue.length).map(m => m.gameId);
    void this.releaseMatches(queued);
  }
  breakerBaseMs = 15_000;
  fetchAttempts = 5;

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
      const hardTimeoutMs = Math.max(60_000, this.opts.matchTimeoutMs || 1_800_000);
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
      skipDbSync: true,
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
    if (toRelease.length > 0) {
      await this.backend.release(toRelease, false).catch(() => {});
    }
  }

  /** Submit one batch. Throws only when trying again later can help. */
  async submitBatch(batch) {
    try {
      await this.backend.submit(batch, this.getMatchesPerMin());
    } catch (err) {
      if (err.status === 426) {
        this.fatalStop('this worker is outdated. Update it and start it again.', 5);
        await this.releaseMatches(batch.map(b => b.gameId));
        return;
      }
      if (err.status === 400 || err.status === 413 || err.status === 422) {
        if (batch.length > 1) {
          const mid = batch.length >> 1;
          await this.submitBatch(batch.slice(0, mid));
          await this.submitBatch(batch.slice(mid));
          return;
        }
        console.warn(`[sim-dispatcher] server refused the result of ${batch[0].gameId}: ${err.message}`);
        await this.releaseMatches([batch[0].gameId]);
        return;
      }
      throw err;
    }
  }

  async flushSubmitQueue() {
    if (this.submitInProgress) return;
    this.submitInProgress = true;
    try {
      // Results an older version spilled have no facts: the server would refuse them.
      const spilled = this.spillover.readAll().filter(r => r.status !== 'verified' || r.facts);
      const pending = [...spilled, ...this.submitQueue.splice(0, this.submitQueue.length)];
      if (pending.length === 0) {
        this.spillover.replaceAll([]);
        return;
      }
      for (let i = 0; i < pending.length; i += SUBMIT_BATCH) {
        try {
          await this.submitBatch(pending.slice(i, i + SUBMIT_BATCH));
        } catch (err) {
          const rest = pending.slice(i);
          console.warn(`[sim-dispatcher] submit failed (${err.message}); keeping ${rest.length} result(s) in pending-submit.ndjson`);
          this.spillover.replaceAll(rest);
          return;
        }
      }
      this.spillover.replaceAll([]);
    } finally {
      this.submitInProgress = false;
    }
  }

  async sendHeartbeat() {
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
    while (!this.stopping && !this.draining) {
      this.autoscale();
      if (this.paused || Date.now() < this.breakerUntil) {
        const left = this.paused ? 2_000 : this.breakerUntil - Date.now();
        await this.waitForPipeline(Math.max(5, Math.min(2_000, left)));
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
        if (err.status === 426) {
          this.fatalStop('this worker is outdated. Update it and start it again.', 5);
          return;
        }
        if (err.status === 401) {
          this.fatalStop('the server rejected the worker token. Check REPLAY_WORKER_TOKEN.', 3);
          return;
        }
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
        const resting = this.opts.autoscale && this.targetConcurrency === 0;
        await this.waitForPipeline(resting ? this.opts.restPollMs : this.opts.pollMs);
        continue;
      }

      if (this.draining) {
        await this.releaseMatches(matches.map(m => m.gameId));
        break;
      }
      claimedOnce = true;
      for (const m of matches) this.inFlightGameIds.add(m.gameId);

      if (claim.nextCommitHint && !this.opts.prebuiltOnly) {
        this.prewarmCommitInBackground(claim.nextCommitHint);
      }

      const entry = await ensureCommitWorktree(claim.commit, {
        skipDbSync: true,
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
    while (!this.stopping && !this.draining) {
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
          { signal: this.abortCtrl.signal, maxAttempts: this.fetchAttempts }
        );
        ab = await res.arrayBuffer();
        if (ab.byteLength === 0) throw new Error('empty replay body');
        this.noteDownloadOk('api');
      } catch (err) {
        ab = null;
        error = err;
      } finally {
        this.activeFetchCount--;
      }

      if (this.stopping) break;
      if (this.draining || this.skipCommits.has(item.commit)) {
        void this.releaseMatches([item.gameId]);
        this.notifyPipeline();
        continue;
      }
      if (error) {
        const kind = classifyFetchError(error);
        if (kind === 'missing') {
          this.totals.failed += 1;
          this.inFlightGameIds.delete(item.gameId);
          this.submitQueue.push({ gameId: item.gameId, status: 'failed', error: `fetch: ${error.message}` });
        } else {
          void this.releaseMatches([item.gameId]);
          this.noteDownloadTrouble('api', error, kind);
        }
        this.notifyPipeline();
        continue;
      }

      this.queuedBytes += ab.byteLength;
      this.readyQueue.push({
        item,
        commit: item.commit,
        worktreePath: item.worktreePath,
        ab
      });
      this.notifyPipeline();
    }
  }

  async runWorkerSlotLoop(slot) {
    try {
      while (!this.stopping && !this.draining && !slot.retiring) {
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

        const { item, commit, worktreePath, ab } = next;
        this.activeCommit = commit;
        this.activeMap = item.map || this.activeMap;

        const heavy = isHeavyMap(item.map);
        slot.busy = true;
        this.activeSimCount++;
        if (heavy) this.activeHeavySimCount++;
        const wantDesyncBuffer = this.wantDesyncSample(commit);
        const simStart = Date.now();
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
          this.avgSimMs += (Date.now() - simStart - this.avgSimMs) / 10;
          this.noteDownloadOk('map');
          slot.lastWorktreePath = worktreePath;
          slot.lastMap = item.map || null;
          this.completedTimestamps.push(Date.now());
          this.inFlightGameIds.delete(item.gameId);

          if (result.status === 'verified') {
            this.totals.verified += 1;
            this.submitQueue.push({
              gameId: item.gameId,
              status: 'verified',
              facts: result.facts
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
          } else if (result.status === 'failed') {
            this.totals.failed += 1;
            console.warn(`[sim-dispatcher] match ${item.gameId} rejected by its own checks: ${result.reason}`);
            this.submitQueue.push({ gameId: item.gameId, status: 'failed', error: result.reason });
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
          if (String(err.message).includes('transient:')) {
            await this.releaseMatches([item.gameId]);
            this.noteDownloadTrouble('map', err);
          } else if (isWorktreeEnvError(err)) {
            await this.releaseMatches([item.gameId]);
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

        if (this.submitQueue.length >= SUBMIT_BATCH) {
          void this.flushSubmitQueue();
        }
      }
    } finally {
      await slot.worker.terminate().catch(() => {});
      const idx = this.workers.indexOf(slot);
      if (idx >= 0) this.workers.splice(idx, 1);
    }
  }

  async waitForAllSlots() {
    // A resting worker has no threads, but its claimer still looks for new matches.
    while (this.workers.length > 0 || (this.opts.autoscale && !this.claimerExhausted)) {
      if (this.workers.length === 0) await this.waitForPipeline(1_000);
      else await Promise.all(this.workers.map(s => s.loopPromise));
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
      `[sim-dispatcher] started label=${this.opts.label} mode=${this.opts.mode} backend=${this.opts.serverUrl} concurrency=${this.opts.autoscale ? `0-${this.maxThreads} (autoscale)` : this.targetConcurrency} cpuDuty=${this.cpuDuty}% cooldownMs=${this.cooldownMs} maxReq10s=${this.maxReqCap} maxRssMb=${this.opts.maxRssMb} oldGenMb=${this.opts.workerOldGenMb}`
    );

    const hbTimer = setInterval(() => void this.sendHeartbeat(), 45_000);
    const flushTimer = setInterval(() => void this.flushSubmitQueue(), 10_000);
    // Bounded runs (cloud sessions): drain before the deadline so little work is thrown away.
    const limitMs = (Number(this.opts.maxRuntimeSecs) || 0) * 1000;
    const drainMs = Math.min(100_000, limitMs * 0.25);
    const runTimers = limitMs > 0
      ? [setTimeout(() => this.startDraining(), limitMs - drainMs), setTimeout(() => void this.requestStop(), limitMs)]
      : [];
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
      await this.flushSubmitQueue();

      this.syncWorkerSlots();
      const fetchPoolSize = 6;
      const claimer = this.runClaimerLoop();
      const fetchers = Array.from({ length: fetchPoolSize }, () => this.runFetcherLoop());

      await Promise.all([claimer, ...fetchers, this.waitForAllSlots()]);
    } finally {
      clearInterval(hbTimer);
      clearInterval(flushTimer);
      clearInterval(statusTimer);
      runTimers.forEach(clearTimeout);
      await this.flushSubmitQueue();
      await this.backend.release([...this.inFlightGameIds], true).catch(() => {});
      await this.terminateAllWorkers();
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
