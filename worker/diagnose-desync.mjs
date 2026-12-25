#!/usr/bin/env node
// Phase 0 Diagnostic & Benchmark CLI for HvN Elo v2 Replay Worker.
// - Loads .env OpenFront credentials (never prints secrets)
// - Ensures worktree for a target commit (default: 00a2aecfab738eb1268f364dc4221cad49e0e084)
// - Runs sample production matches (verified + known desync IDs) through sim-worker.ts
// - Tests cold vs cached mapFiles, logs exact first desync tick/hash/turn details, and reports ms/match + RSS.

import fs from 'node:fs';
import path from 'node:path';
import { Worker } from 'node:worker_threads';
import { fileURLToPath, pathToFileURL } from 'node:url';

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

const { requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } = await import('./auth.mjs');
const { ensureCommitWorktree } = await import('./engine-updater.mjs');

const AUTH = requireOpenFrontAuth();
const API_BASE = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
const limiter = new SlidingRateLimiter(20);

const DEFAULT_COMMIT = '00a2aecfab738eb1268f364dc4221cad49e0e084';
const DEFAULT_GAMES = [
  'fkAiHPgLSX', // known verified on 00a2aecf
  'fDktQXj4Wg', // known desync on 00a2aecf
  'fd6JQkb9nh', // known desync on 00a2aecf
  'f5FzSQ9gzQ', // known desync on 00a2aecf
  'funDEJSgkR', // known desync on 00a2aecf
  'fYeDdS4hyY', // known desync on 00a2aecf
  'ftXyxh4EXe'  // known desync on 00a2aecf
];

function parseArgs(argv) {
  let commit = DEFAULT_COMMIT;
  let games = [];
  let inspectOnly = false;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--commit' && argv[i + 1]) commit = argv[++i];
    else if (a === '--games' && argv[i + 1]) games = argv[++i].split(',').map(s => s.trim()).filter(Boolean);
    else if (a === '--inspect-only') inspectOnly = true;
  }
  return { commit, games: games.length ? games : DEFAULT_GAMES, inspectOnly };
}

function resolveTsxExecArgv() {
  const candidates = [
    process.env.TSX_LOADER_PATH,
    path.join(__dirname, 'node_modules', 'tsx', 'dist', 'loader.mjs'),
    '/opt/node24/lib/node_modules/tsx/dist/loader.mjs'
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) return ['--import', pathToFileURL(p).href];
  }
  return ['--import', 'tsx'];
}

function runWorkerOnce(worker, task) {
  return new Promise((resolve, reject) => {
    const onMsg = msg => {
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
  const { commit, games, inspectOnly } = parseArgs(process.argv.slice(2));
  console.log(`[diagnose] Ensuring worktree for ${commit}...`);
  const t0 = performance.now();
  const entry = await ensureCommitWorktree(commit, { skipDbSync: true });
  console.log(`[diagnose] Worktree ready in ${Math.round(performance.now() - t0)} ms -> status=${entry?.status} path=${entry?.worktreePath} bundle=${Boolean(entry?.bundlePath)}`);
  if (!entry || entry.status !== 'READY') {
    console.error('[diagnose] Worktree not ready:', entry);
    process.exit(1);
  }
  if (inspectOnly) return;

  const execArgv = resolveTsxExecArgv();
  const tsconfigPath = path.join(entry.worktreePath, 'tsconfig.json');
  const env = fs.existsSync(tsconfigPath)
    ? { ...process.env, TSX_TSCONFIG_PATH: tsconfigPath }
    : process.env;
  const worker = new Worker(path.join(__dirname, 'sim-worker.ts'), { execArgv, env });

  const stats = { verified: 0, desync: 0, unsupported: 0, error: 0, totalMs: 0 };
  try {
    for (const gameId of games) {
      const fetchStart = performance.now();
      const res = await fetchAuthenticated(`${API_BASE}/public/game/${encodeURIComponent(gameId)}`, AUTH, limiter);
      const rawBuf = Buffer.from(await res.arrayBuffer());
      const fetchMs = Math.round(performance.now() - fetchStart);

      // Build dummy playerIdMap from payload itself so sim-worker runs cleanly
      const parsed = JSON.parse(rawBuf.toString('utf8'));
      const info = parsed.info || parsed;
      const playerIdMap = {};
      let pid = 1;
      for (const p of info.players || []) {
        const pub = String(p.publicID || p.persistentID || '').trim();
        if (pub && pub.toUpperCase() !== 'REDACTED') playerIdMap[pub] = pid++;
      }

      const ab = rawBuf.buffer.slice(rawBuf.byteOffset, rawBuf.byteOffset + rawBuf.byteLength);
      const simStart = performance.now();
      const msg = await runWorkerOnce(worker, {
        gameId,
        worktreePath: entry.worktreePath,
        replayBuffer: ab,
        playerIdMap
      });
      const simMs = Math.round(performance.now() - simStart);
      stats.totalMs += simMs;

      const rssMb = Math.round(process.memoryUsage().rss / 1048576);
      if (!msg.ok) {
        stats.error += 1;
        console.log(`[diagnose] ${gameId} | map=${info.config?.gameMap} turns=${info.num_turns} commit=${parsed.gitCommit} | ERROR (${simMs}ms, fetch=${fetchMs}ms, rss=${rssMb}MB): ${msg.error}`);
      } else {
        const r = msg.result;
        if (r.status === 'verified') stats.verified += 1;
        else if (r.status === 'desync') stats.desync += 1;
        else stats.unsupported += 1;
        const extra = r.status === 'desync'
          ? `tick=${r.tick} exp=${r.expectedHash} act=${r.actualHash}`
          : r.status === 'verified'
            ? `features=${r.features?.length ?? 0} spawnEnd=${r.spawnPhaseEnd} garbageTick=${r.garbageTimeTick}`
            : `reason=${r.reason}`;
        console.log(`[diagnose] ${gameId} | map=${info.config?.gameMap} (${info.config?.gameMapSize}) turns=${info.num_turns} commit=${parsed.gitCommit?.slice(0, 12)} | ${r.status.toUpperCase()} (${simMs}ms, fetch=${fetchMs}ms, rss=${rssMb}MB) | ${extra}`);
      }
    }
    const avgMs = games.length ? Math.round(stats.totalMs / games.length) : 0;
    console.log(`[diagnose] SUMMARY: verified=${stats.verified} desync=${stats.desync} unsupported=${stats.unsupported} error=${stats.error} | avgSimMs=${avgMs}ms`);
  } finally {
    await worker.terminate();
  }
}

await main();
