#!/usr/bin/env node
// Multi-server Replay Tether Launcher for HvN Elo v2.
// Connects your local PC (via auto-reconnecting SSH tunnel or HTTPS) or any additional
// Linux/Windows/macOS helper server to the production Replay Coordinator (/api/worker/*).
//
// Usage:
//   node worker/tether.mjs --ssh                          # Auto SSH tunnel using .env DEPLOY_* + REPLAY_WORKER_TOKEN
//   node worker/tether.mjs --server https://helios.numb.dev --token <tok> --label box-1 --concurrency 8
//   node worker/tether.mjs --ssh --requeue-desync         # One-shot authenticated requeue of desynced matches
//
// Interactive TTY controls while running:
//   [p] Pause / resume claiming new matches    [+] / [-] Scale concurrency up/down live
//   [s] Print detailed status snapshot         [q] Graceful drain & instant lease release
//
// AGPL-3.0; integrates @openfront/engine (© OpenFront and Contributors).

import fs from 'node:fs';
import os from 'node:os';
import net from 'node:net';
import path from 'node:path';
import crypto from 'node:crypto';
import { execFileSync, spawn } from 'node:child_process';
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

const { ReplayDispatcher, computeMemoryAwareConcurrency } = await import('./sim-dispatcher.mjs');
const { bearerHeader } = await import('./auth.mjs');

function parseArgs(argv) {
  const args = {
    ssh: false,
    serverUrl: process.env.REPLAY_SERVER_URL || '',
    workerToken: process.env.REPLAY_WORKER_TOKEN || '',
    sshHost: process.env.DEPLOY_HOST || '',
    sshUser: process.env.DEPLOY_USER || 'opc',
    sshPort: Number(process.env.DEPLOY_PORT || 22),
    sshKeyPath: process.env.DEPLOY_SSH_KEY_PATH || '',
    sshKeyInline: process.env.DEPLOY_SSH_KEY || '',
    sshRemotePort: Number(process.env.SSH_REMOTE_PORT || 8080),
    localPort: Number(process.env.TETHER_LOCAL_PORT || 0),
    label: process.env.WORKER_LABEL || `${os.hostname().slice(0, 20)}-${process.platform}`,
    mode: process.env.WORKER_MODE || 'backfill',
    concurrency: process.env.WORKER_CONCURRENCY || '',
    maxReqPer10s: Number(process.env.WORKER_MAX_REQ_PER_10S || 70),
    ownApiKey: String(process.env.OPENFRONT_SHARED_KEY || 'true').toLowerCase() === 'false',
    highPriority: String(process.env.WORKER_HIGH_PRIORITY || 'false').toLowerCase() === 'true',
    quiet: String(process.env.WORKER_QUIET || 'false').toLowerCase() === 'true',
    spread: String(process.env.WORKER_SPREAD || 'false').toLowerCase() === 'true',
    cpuDuty: Number(process.env.WORKER_CPU_DUTY || 0),
    cooldownMs: Number(process.env.WORKER_COOLDOWN_MS || 0),
    saveDesyncSamples: String(process.env.WORKER_SAVE_DESYNC_SAMPLES || 'true').toLowerCase() !== 'false',
    matchTimeoutMs: Number(process.env.WORKER_MATCH_TIMEOUT_MS || 1_800_000),
    progressStallMs: Number(process.env.WORKER_PROGRESS_STALL_MS || 180_000),
    recycleAfter: Number(process.env.WORKER_RECYCLE_AFTER || 300),
    maxRssMb: Number(process.env.WORKER_MAX_RSS_MB || Math.max(1024, Math.floor((os.totalmem() / 1048576) * 0.55))),
    workerOldGenMb: Number(process.env.WORKER_OLD_GEN_MB || ((os.totalmem() / 1048576) < 10_000 ? 640 : 896)),
    maxWorktrees: Number(process.env.WORKER_MAX_WORKTREES || 4),
    pollMs: Math.max(2_500, Number(process.env.WORKER_POLL_MS || 10_000)),
    check: false,
    prebuiltOnly: String(process.env.WORKER_PREBUILT_ONLY || 'false').toLowerCase() === 'true',
    dedicated: String(process.env.WORKER_DEDICATED || 'false').toLowerCase() === 'true',
    maxRuntimeSecs: Number(process.env.WORKER_MAX_RUNTIME_SECS || 0),
    runOnce: false,
    requeueStatuses: [],
    requeueCommit: '',
    requeueLimit: 0,
    cfAccessId: process.env.CF_ACCESS_CLIENT_ID || '',
    cfAccessSecret: process.env.CF_ACCESS_CLIENT_SECRET || ''
  };

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--ssh') args.ssh = true;
    else if (a === '--server' && argv[i + 1]) args.serverUrl = argv[++i];
    else if (a === '--token' && argv[i + 1]) args.workerToken = argv[++i];
    else if (a === '--ssh-host' && argv[i + 1]) args.sshHost = argv[++i];
    else if (a === '--ssh-user' && argv[i + 1]) args.sshUser = argv[++i];
    else if (a === '--ssh-port' && argv[i + 1]) args.sshPort = Number(argv[++i]);
    else if (a === '--ssh-key' && argv[i + 1]) args.sshKeyPath = argv[++i];
    else if (a === '--remote-port' && argv[i + 1]) args.sshRemotePort = Number(argv[++i]);
    else if (a === '--local-port' && argv[i + 1]) args.localPort = Number(argv[++i]);
    else if (a === '--label' && argv[i + 1]) args.label = argv[++i];
    else if (a === '--mode' && argv[i + 1]) args.mode = argv[++i];
    else if (a === '--concurrency' && argv[i + 1]) args.concurrency = argv[++i];
    else if (a === '--max-req-10s' && argv[i + 1]) args.maxReqPer10s = Number(argv[++i]);
    else if (a === '--own-api-key') args.ownApiKey = true;
    else if (a === '--high-priority') args.highPriority = true;
    else if (a === '--quiet') args.quiet = true;
    else if (a === '--spread') args.spread = true;
    else if (a === '--dedicated') args.dedicated = true;
    else if (a === '--prebuilt-only') args.prebuiltOnly = true;
    else if (a === '--check') args.check = true;
    else if (a === '--max-runtime-secs' && argv[i + 1]) args.maxRuntimeSecs = Number(argv[++i]);
    else if (a === '--cpu-duty' && argv[i + 1]) args.cpuDuty = Number(argv[++i]);
    else if (a === '--cooldown-ms' && argv[i + 1]) args.cooldownMs = Number(argv[++i]);
    else if (a === '--no-desync-samples') args.saveDesyncSamples = false;
    else if (a === '--match-timeout-ms' && argv[i + 1]) args.matchTimeoutMs = Number(argv[++i]);
    else if (a === '--recycle-after' && argv[i + 1]) args.recycleAfter = Number(argv[++i]);
    else if (a === '--max-rss-mb' && argv[i + 1]) args.maxRssMb = Number(argv[++i]);
    else if (a === '--max-worktrees' && argv[i + 1]) args.maxWorktrees = Number(argv[++i]);
    else if (a === '--once') args.runOnce = true;
    else if (a === '--requeue-desync') args.requeueStatuses.push('desync');
    else if (a === '--requeue-failed') args.requeueStatuses.push('failed');
    else if (a === '--requeue-unsupported') args.requeueStatuses.push('unsupported');
    else if (a === '--commit' && argv[i + 1]) args.requeueCommit = argv[++i];
    else if (a === '--limit' && argv[i + 1]) args.requeueLimit = Number(argv[++i]);
    else if (a === '--help' || a === '-h') {
      printUsage();
      process.exit(0);
    }
  }
  return args;
}

function printUsage() {
  console.log(`HvN Elo v2 Distributed Replay Tether

Usage:
  node worker/tether.mjs --ssh [options]                   Auto-managed SSH tunnel to VM port 8080
  node worker/tether.mjs --server <URL> --token <TOK>      Direct HTTPS/HTTP coordinator mode

Options:
  --label <name>           Worker label displayed on /replay (default: hostname-platform)
  --mode <backfill|live-edge> Scheduling mode (default: backfill)
  --concurrency <N>        Worker thread count (default: memory-aware auto=${computeMemoryAwareConcurrency('')})
  --max-req-10s <N>        Local OpenFront API cap/10s (default: 70; coordinator may scale down on shared key)
  --own-api-key            This server uses its own dedicated OpenFront API key
  --high-priority          Run at normal OS priority (default: below-normal on interactive hosts)
  --quiet                  Low-thread quiet preset (1–2 threads, cpu-duty=55%, cooldown=250ms)
  --spread                 Multi-core cool preset: spreads small staggered workloads across many cores (28% duty)
  --dedicated              Use every CPU at full speed, limited by container memory (servers, cloud VMs)
  --check                  Test the server, OpenFront API, engine and map access, then exit
  --prebuilt-only          Only take matches whose engine is already built on this machine
  --max-runtime-secs <N>   Finish running matches and exit before N seconds
  --cpu-duty <10..100>     Target per-thread active CPU % via micro-yields (reduces turbo-boost heat/fans)
  --cooldown-ms <ms>       Pause between matches per worker slot (default: 0, or 250 in --quiet mode)
  --max-rss-mb <MB>        Soft RSS recycle threshold (default: 50% of system RAM)
  --max-worktrees <N>      Max OpenFront commit worktrees kept on disk (default: 4)
  --requeue-desync         One-shot: reset 'desync' matches back to 'pending' and exit
  --requeue-failed         One-shot: reset 'failed' matches back to 'pending' and exit
  --commit <hash>          Optional commit filter for --requeue-*
  --once                   Process one claimed batch and exit
`);
}

function findFreeLoopbackPort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 18080;
      srv.close(() => resolve(port));
    });
  });
}

function stageInlineKeyIfNeeded(keyPath, inlineKey) {
  if (keyPath && fs.existsSync(keyPath)) {
    return { path: keyPath, cleanup: () => {} };
  }
  if (!inlineKey || !inlineKey.trim()) {
    return { path: '', cleanup: () => {} };
  }
  const tmpPath = path.join(os.tmpdir(), `hvn-tether-key-${process.pid}-${crypto.randomBytes(4).toString('hex')}`);
  const normalized = inlineKey.replace(/\\n/g, '\n').trim() + '\n';
  fs.writeFileSync(tmpPath, normalized, { mode: 0o600 });
  return {
    path: tmpPath,
    cleanup: () => {
      try {
        fs.unlinkSync(tmpPath);
      } catch {
        // ignore
      }
    }
  };
}

async function waitForHealth(baseUrl, timeoutMs = 20_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${baseUrl}/api/health`, { signal: AbortSignal.timeout(2_500) });
      if (res.ok) return true;
    } catch {
      // retry
    }
    await new Promise(r => setTimeout(r, 400));
  }
  return false;
}

class ManagedSshTunnel {
  constructor({ host, user, port, keyPath, remotePort, localPort }) {
    this.host = host;
    this.user = user;
    this.port = port;
    this.keyPath = keyPath;
    this.remotePort = remotePort;
    this.localPort = localPort;
    this.child = null;
    this.watchTimer = null;
    this.consecutiveHealthFails = 0;
    this.stopped = false;
    this.backoffMs = 1_000;
  }

  get baseUrl() {
    return `http://127.0.0.1:${this.localPort}`;
  }

  probeRemoteActivePort() {
    const probeArgs = [
      '-p', String(this.port),
      '-o', 'BatchMode=yes',
      '-o', 'StrictHostKeyChecking=accept-new',
      '-o', 'ConnectTimeout=10'
    ];
    if (this.keyPath) {
      probeArgs.push('-i', this.keyPath);
    }
    probeArgs.push(`${this.user}@${this.host}`, 'cat /etc/hvn-elo/active-backend.env 2>/dev/null || true');
    try {
      const out = execFileSync('ssh', probeArgs, {
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'],
        timeout: 12_000
      });
      const m = out.match(/:(\d{2,5})\b/);
      if (m) {
        const detected = Number(m[1]);
        if (Number.isInteger(detected) && detected > 0 && detected < 65536) {
          if (detected !== this.remotePort) {
            console.log(`[tether-ssh] Auto-detected active blue/green backend port ${detected} (was ${this.remotePort})`);
            this.remotePort = detected;
          }
        }
      }
    } catch {
      // keep configured remotePort fallback
    }
  }

  spawnChild() {
    const sshArgs = [
      '-N',
      '-L', `127.0.0.1:${this.localPort}:127.0.0.1:${this.remotePort}`,
      '-p', String(this.port),
      '-o', 'ServerAliveInterval=15',
      '-o', 'ServerAliveCountMax=3',
      '-o', 'ExitOnForwardFailure=yes',
      '-o', 'BatchMode=yes',
      '-o', 'StrictHostKeyChecking=accept-new',
      '-o', 'ConnectTimeout=15'
    ];
    if (this.keyPath) {
      sshArgs.push('-i', this.keyPath);
    }
    sshArgs.push(`${this.user}@${this.host}`);

    const child = spawn('ssh', sshArgs, { stdio: ['ignore', 'ignore', 'pipe'] });
    this.child = child;
    child.stderr?.on('data', chunk => {
      const msg = chunk.toString('utf8').trim();
      if (msg && !msg.includes('connect_to 127.0.0.1')) console.warn(`[tether-ssh] ${msg}`);
    });
    child.on('exit', (code, sig) => {
      if (this.child === child) this.child = null;
      if (this.stopped) return;
      const delay = this.backoffMs;
      this.backoffMs = Math.min(30_000, this.backoffMs * 2);
      console.warn(`[tether-ssh] tunnel exited (code=${code}, sig=${sig}) — reconnecting in ${Math.round(delay / 1000)}s...`);
      setTimeout(() => {
        if (!this.stopped) {
          this.probeRemoteActivePort();
          this.spawnChild();
        }
      }, delay);
    });
  }

  async checkSlotHealthOnce() {
    if (this.stopped) return;
    try {
      const res = await fetch(`${this.baseUrl}/api/health`, { signal: AbortSignal.timeout(3_000) });
      if (res.ok) {
        this.consecutiveHealthFails = 0;
        return;
      }
    } catch {
      // fall through
    }
    this.consecutiveHealthFails++;
    if (this.consecutiveHealthFails >= 2) {
      this.consecutiveHealthFails = 0;
      const prevPort = this.remotePort;
      this.probeRemoteActivePort();
      if (this.remotePort !== prevPort && this.child && !this.child.killed) {
        console.log(`[tether-ssh] Switching SSH port forward ${prevPort} -> ${this.remotePort} after blue/green cutover...`);
        try {
          this.child.kill('SIGTERM');
        } catch {
          // exit handler respawns on new remotePort
        }
      }
    }
  }

  async start() {
    this.probeRemoteActivePort();
    console.log(`[tether-ssh] Opening SSH tunnel 127.0.0.1:${this.localPort} -> ${this.user}@${this.host}:127.0.0.1:${this.remotePort}...`);
    this.spawnChild();
    const ok = await waitForHealth(this.baseUrl, 25_000);
    if (!ok) {
      this.stop();
      throw new Error(`SSH tunnel failed healthcheck at ${this.baseUrl}/api/health`);
    }
    this.backoffMs = 1_000;
    this.watchTimer = setInterval(() => void this.checkSlotHealthOnce(), 25_000);
    console.log(`[tether-ssh] Tunnel healthy at ${this.baseUrl}`);
  }

  stop() {
    this.stopped = true;
    if (this.watchTimer) {
      clearInterval(this.watchTimer);
      this.watchTimer = null;
    }
    if (this.child && !this.child.killed) {
      try {
        this.child.kill('SIGTERM');
      } catch {
        // ignore
      }
      this.child = null;
    }
  }
}

async function runOneShotRequeue(baseUrl, token, statuses, commit, limit, cfAccessId, cfAccessSecret) {
  const headers = {
    'Content-Type': 'application/json',
    Accept: 'application/json',
    ...bearerHeader(token)
  };
  if (cfAccessId && cfAccessSecret) {
    headers['CF-Access-Client-Id'] = cfAccessId;
    headers['CF-Access-Client-Secret'] = cfAccessSecret;
  }
  const res = await fetch(`${baseUrl.replace(/\/+$/, '')}/api/worker/requeue`, {
    method: 'POST',
    headers,
    body: JSON.stringify({
      statuses,
      gitCommit: commit || null,
      limit: limit > 0 ? limit : null
    }),
    signal: AbortSignal.timeout(30_000)
  });
  const body = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(`Requeue failed HTTP ${res.status}: ${body.error || res.statusText}`);
  }
  console.log(`[tether] Requeued ${body.requeued} match(es) [${statuses.join(', ')}]${commit ? ` on commit ${commit}` : ''}.`);
}

/** Everything a match needs, tried once from this process. Changes nothing on the server. */
async function runCheck(serverUrl, token) {
  const { requireOpenFrontAuth, SlidingRateLimiter, fetchAuthenticated } = await import('./auth.mjs');
  const { readyBundleCommits } = await import('./engine-updater.mjs');
  const { readMapFile } = await import('./map-store.mjs');
  const steps = {
    'server and token': async () => {
      const res = await fetch(`${serverUrl.replace(/\/+$/, '')}/api/worker/bundle`, {
        method: 'HEAD',
        headers: bearerHeader(token),
        signal: AbortSignal.timeout(20_000)
      });
      if (!res.ok && res.status !== 404) throw new Error(`HTTP ${res.status}`);
    },
    'OpenFront API and key': async () => {
      const base = (process.env.OPENFRONT_API_BASE || 'https://api.openfront.io').replace(/\/+$/, '');
      const since = new Date(Date.now() - 3_600_000).toISOString();
      const url = `${base}/public/players/recently-deleted?since=${encodeURIComponent(since)}`;
      await fetchAuthenticated(url, requireOpenFrontAuth(), new SlidingRateLimiter(5), { maxAttempts: 2 });
    },
    'engine and map download': async () => {
      const engines = readyBundleCommits();
      if (engines.size === 0) throw new Error('no prebuilt engine on this machine');
      const dir = [...engines.values()].at(-1);
      const maps = JSON.parse(fs.readFileSync(path.join(dir, 'maps.json'), 'utf8'));
      readMapFile(dir, 'world' in maps ? 'world' : Object.keys(maps)[0], 'manifest.json');
    }
  };
  let failed = false;
  for (const [name, step] of Object.entries(steps)) {
    try {
      await step();
      console.log(`[check] ok      ${name}`);
    } catch (err) {
      failed = true;
      console.log(`[check] FAILED  ${name}: ${err.message}${err.cause ? ` (${err.cause.code || err.cause.message})` : ''}`);
    }
  }
  if (failed) process.exitCode = 1;
}

function attachInteractiveTtyControls(dispatcher) {
  if (!process.stdin.isTTY || typeof process.stdin.setRawMode !== 'function') return () => {};
  process.stdin.setRawMode(true);
  process.stdin.resume();
  process.stdin.setEncoding('utf8');
  console.log('[tether] Controls: [p] pause/resume · [+] more workers · [-] fewer workers · [s] stats · [q] graceful quit');

  const onData = key => {
    if (key === '\u0003' || key === 'q' || key === 'Q') {
      void dispatcher.requestStop();
    } else if (key === 'p' || key === 'P') {
      dispatcher.togglePause();
    } else if (key === '+' || key === '=') {
      dispatcher.adjustConcurrency(+1);
    } else if (key === '-' || key === '_') {
      dispatcher.adjustConcurrency(-1);
    } else if (key === 's' || key === 'S') {
      console.log('[tether] STATUS:', JSON.stringify(dispatcher.getStatusSnapshot()));
    }
  };
  process.stdin.on('data', onData);
  return () => {
    process.stdin.off('data', onData);
    try {
      process.stdin.setRawMode(false);
      process.stdin.pause();
    } catch {
      // ignore
    }
  };
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (!args.workerToken) {
    console.error('[FATAL] REPLAY_WORKER_TOKEN (or --token) is required to authenticate with /api/worker/*.');
    process.exit(1);
  }

  let tunnel = null;
  let stagedKey = { path: '', cleanup: () => {} };
  let serverUrl = args.serverUrl;
  let transport = 'https';

  try {
    if (args.ssh) {
      if (!args.sshHost) {
        console.error('[FATAL] --ssh requires DEPLOY_HOST (or --ssh-host) in .env or CLI.');
        process.exit(1);
      }
      stagedKey = stageInlineKeyIfNeeded(args.sshKeyPath, args.sshKeyInline);
      const localPort = args.localPort > 0 ? args.localPort : await findFreeLoopbackPort();
      tunnel = new ManagedSshTunnel({
        host: args.sshHost,
        user: args.sshUser,
        port: args.sshPort,
        keyPath: stagedKey.path,
        remotePort: args.sshRemotePort,
        localPort
      });
      await tunnel.start();
      serverUrl = tunnel.baseUrl;
      transport = 'ssh-tunnel';
    } else {
      if (!serverUrl) {
        console.error('[FATAL] Specify --ssh or --server <URL> (or set REPLAY_SERVER_URL).');
        process.exit(1);
      }
      transport = serverUrl.startsWith('https://') ? 'https' : 'http';
    }

    if (args.check) {
      await runCheck(serverUrl, args.workerToken);
      return;
    }

    if (args.requeueStatuses.length > 0) {
      await runOneShotRequeue(
        serverUrl,
        args.workerToken,
        args.requeueStatuses,
        args.requeueCommit,
        args.requeueLimit,
        args.cfAccessId,
        args.cfAccessSecret
      );
      return;
    }

    const dispatcher = new ReplayDispatcher({
      serverUrl,
      workerToken: args.workerToken,
      label: args.label,
      mode: args.mode,
      transport,
      concurrency: args.concurrency,
      maxReqPer10s: args.maxReqPer10s,
      ownApiKey: args.ownApiKey,
      dedicated: args.dedicated,
      prebuiltOnly: args.prebuiltOnly,
      maxRuntimeSecs: args.maxRuntimeSecs,
      runOnce: args.runOnce,
      isLocalVm: false,
      highPriority: args.highPriority,
      quiet: args.quiet,
      spread: args.spread,
      cpuDuty: args.cpuDuty,
      cooldownMs: args.cooldownMs,
      saveDesyncSamples: args.saveDesyncSamples,
      matchTimeoutMs: args.matchTimeoutMs,
      progressStallMs: args.progressStallMs,
      recycleAfter: args.recycleAfter,
      maxRssMb: args.maxRssMb,
      workerOldGenMb: args.workerOldGenMb,
      maxWorktrees: args.maxWorktrees,
      pollMs: args.pollMs,
      cfAccessId: args.cfAccessId,
      cfAccessSecret: args.cfAccessSecret
    });

    const detachTty = attachInteractiveTtyControls(dispatcher);
    const onSig = () => void dispatcher.requestStop();
    process.on('SIGINT', onSig);
    process.on('SIGTERM', onSig);
    try {
      await dispatcher.run();
    } finally {
      detachTty();
      process.off('SIGINT', onSig);
      process.off('SIGTERM', onSig);
    }
  } finally {
    tunnel?.stop();
    stagedKey.cleanup();
  }
}

await main();
