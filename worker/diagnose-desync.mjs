#!/usr/bin/env node
// Diagnostic & Local A/B Benchmark CLI for HvN Elo v2 Replay Worker (v2.2).
// - Loads .env OpenFront credentials (never prints secrets)
// - Supports both live OpenFront API game IDs (--games) and offline .json.zst samples (--local-dir)
// - Uses native Node 24+ TypeScript execution (execArgv=[]) and logs ms/match, ticks/sec, and RSS.

import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { Worker } from 'node:worker_threads';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

function loadDotEnv(filePath) {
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

loadDotEnv(path.join(REPO_ROOT, '.env'));

const { ensureCommitWorktree } = await import('./engine-updater.mjs');

const DEFAULT_COMMIT = '00a2aecfab738eb1268f364dc4221cad49e0e084';
const DEFAULT_GAMES = [
  'fkAiHPgLSX',
  'fDktQXj4Wg',
  'fd6JQkb9nh',
  'f5FzSQ9gzQ',
  'funDEJSgkR',
  'fYeDdS4hyY',
  'ftXyxh4EXe'
];

function parseArgs(argv) {
  let commit = DEFAULT_COMMIT;
  let games = [];
  let localDir = '';
  let limit = 0;
  let inspectOnly = false;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--commit' && argv[i + 1]) commit = argv[++i];
    else if (a === '--games' && argv[i + 1]) games = argv[++i].split(',').map(s => s.trim()).filter(Boolean);
    else if (a === '--local-dir' && argv[i + 1]) localDir = path.resolve(argv[++i]);
    else if (a === '--limit' && argv[i + 1]) limit = Number(argv[++i]);
    else if (a === '--inspect-only') inspectOnly = true;
  }
  return { commit, games: games.length ? games : DEFAULT_GAMES, localDir, limit, inspectOnly };
}

function runWorkerOnce(worker, task) {
  return new Promise((resolve, reject) => {
    const onMsg = msg => {
      if (msg && msg.type === 'progress') return;
      cleanup();
      resolve(msg);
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
    worker.postMessage(task, [task.replayBuffer]);
  });
}

async function main() {
  const { commit, games, localDir, limit, inspectOnly } = parseArgs(process.argv.slice(2));
  console.log(`[diagnose] Ensuring engine bundle for ${commit}...`);
  const t0 = performance.now();
  const entry = await ensureCommitWorktree(commit, { skipDbSync: true });
  console.log(
    `[diagnose] Engine ready in ${Math.round(performance.now() - t0)} ms -> status=${entry?.status} path=${entry?.worktreePath} compact=${Boolean(entry?.compact)}`
  );
  if (!entry || entry.status !== 'READY') {
    console.error('[diagnose] Engine not ready:', entry);
    process.exit(1);
  }
  if (inspectOnly) return;

  const worker = new Worker(path.join(__dirname, 'sim-worker.ts'), {
    execArgv: [],
    resourceLimits: { maxOldGenerationSizeMb: 768, maxYoungGenerationSizeMb: 64 }
  });

  const stats = { verified: 0, desync: 0, unsupported: 0, error: 0, totalMs: 0, totalTurns: 0 };
  try {
    let payloads = [];
    if (localDir) {
      let files = fs
        .readdirSync(localDir)
        .filter(f => f.endsWith('.json.zst') || f.endsWith('.json'))
        .sort();
      if (limit > 0) files = files.slice(0, limit);
      payloads = files.map(f => ({
        gameId: f.replace(/\.json(\.zst)?$/, ''),
        load: async () => {
          const buf = fs.readFileSync(path.join(localDir, f));
          return f.endsWith('.zst') ? zlib.zstdDecompressSync(buf) : buf;
        }
      }));
    } else {
      const { requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } = await import('./auth.mjs');
      const auth = requireOpenFrontAuth();
      const apiBase = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
      const limiter = new SlidingRateLimiter(20);
      const list = limit > 0 ? games.slice(0, limit) : games;
      payloads = list.map(gameId => ({
        gameId,
        load: async () => {
          const res = await fetchAuthenticated(`${apiBase}/public/game/${encodeURIComponent(gameId)}`, auth, limiter);
          return Buffer.from(await res.arrayBuffer());
        }
      }));
    }

    for (const item of payloads) {
      const fetchStart = performance.now();
      const rawBuf = await item.load();
      const fetchMs = Math.round(performance.now() - fetchStart);

      const parsed = JSON.parse(rawBuf.toString('utf8'));
      const info = parsed.info || parsed;
      const ab = rawBuf.buffer.slice(rawBuf.byteOffset, rawBuf.byteOffset + rawBuf.byteLength);

      const simStart = performance.now();
      const msg = await runWorkerOnce(worker, {
        gameId: item.gameId,
        worktreePath: entry.worktreePath,
        replayBuffer: ab
      });
      const simMs = Math.round(performance.now() - simStart);
      stats.totalMs += simMs;
      const turns = Number(info.num_turns || parsed.turns?.length || 0);
      stats.totalTurns += turns;

      const rssMb = Math.round(process.memoryUsage().rss / 1048576);
      const tps = simMs > 0 ? Math.round((turns * 1000) / simMs) : 0;
      if (!msg.ok) {
        stats.error += 1;
        console.log(
          `[diagnose] ${item.gameId} | map=${info.config?.gameMap} turns=${turns} | ERROR (${simMs}ms, load=${fetchMs}ms, rss=${rssMb}MB): ${msg.error}`
        );
      } else {
        const r = msg.result;
        if (r.status === 'verified') stats.verified += 1;
        else if (r.status === 'desync') stats.desync += 1;
        else stats.unsupported += 1;
        const extra = r.status === 'desync'
          ? `tick=${r.tick} exp=${r.expectedHash} act=${r.actualHash}`
          : r.status === 'verified'
            ? `features=${r.features?.length ?? 0} spawnEnd=${r.spawnPhaseEnd} garbageTick=${r.garbageTimeTick} (${tps} ticks/s)`
            : `reason=${r.reason}`;
        console.log(
          `[diagnose] ${item.gameId} | map=${info.config?.gameMap} (${info.config?.gameMapSize}) turns=${turns} | ${r.status.toUpperCase()} (${simMs}ms, load=${fetchMs}ms, rss=${rssMb}MB) | ${extra}`
        );
      }
    }
    const count = payloads.length;
    const avgMs = count ? Math.round(stats.totalMs / count) : 0;
    const avgTps = stats.totalMs > 0 ? Math.round((stats.totalTurns * 1000) / stats.totalMs) : 0;
    console.log(
      `[diagnose] SUMMARY: verified=${stats.verified} desync=${stats.desync} unsupported=${stats.unsupported} error=${stats.error} | avgSimMs=${avgMs}ms | avgTicksPerSec=${avgTps}`
    );
  } finally {
    await worker.terminate();
  }
}

await main();
