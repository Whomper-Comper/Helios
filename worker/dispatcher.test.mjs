// Failure behaviour of the dispatcher against a fake coordinator and a fake OpenFront API.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';
import zlib from 'node:zlib';

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'hvn-dispatcher-test-'));
process.env.ENGINE_POOL_DIR = path.join(tmp, 'pool');
process.env.OPENFRONT_API_KEY = 'ofdata_test';
process.env.OPENFRONT_USER_AGENT = 'test-bot';
const { ReplayDispatcher, autoscaleThreads, classifyFetchError, dedicatedConcurrency, memoryLimitMb } = await import(
  './sim-dispatcher.mjs'
);
const { BUNDLE_FILENAME, BUNDLE_VERSION, getReadyCommitsOnDisk } = await import('./engine-updater.mjs');

const COMMIT = 'c'.repeat(40);
const bundle = path.join(process.env.ENGINE_POOL_DIR, 'bundles', COMMIT.slice(0, 12));
fs.mkdirSync(bundle, { recursive: true });
fs.writeFileSync(path.join(bundle, BUNDLE_FILENAME), '//'.padEnd(2_000, 'x'));
fs.writeFileSync(path.join(bundle, `${BUNDLE_FILENAME}.meta.json`), JSON.stringify({ version: BUNDLE_VERSION, commit: COMMIT }));
fs.writeFileSync(path.join(bundle, 'maps.json'), '{}');

const simStub = path.join(tmp, 'sim.mjs');
fs.writeFileSync(simStub, `
import { parentPort } from 'node:worker_threads';
parentPort.on('message', t => {
  const mode = new TextDecoder().decode(t.replayBuffer);
  if (mode === 'map') parentPort.postMessage({ ok: false, error: 'transient: map download failed' });
  else if (mode === 'selfcheck') parentPort.postMessage({ ok: true, result: { status: 'failed', reason: 'selfcheck: gold' } });
  else parentPort.postMessage({ ok: true, result: { status: 'verified', facts: { game_id: t.gameId } } });
});`);
after(() => fs.rmSync(tmp, { recursive: true, force: true }));

const listen = handler =>
  new Promise(resolve => {
    const s = http.createServer(async (req, res) => {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      let body = Buffer.concat(chunks);
      if (req.headers['content-encoding'] === 'gzip') body = zlib.gunzipSync(body);
      const [status, out] = handler(req.url, body.length ? JSON.parse(body) : null, req);
      res.writeHead(status, { 'content-type': 'application/json' });
      res.end(typeof out === 'string' ? out : JSON.stringify(out ?? {}));
    }).listen(0, '127.0.0.1', () => resolve({ s, url: `http://127.0.0.1:${s.address().port}` }));
  });

/** Run the dispatcher until it stops by itself or `until(log)` is true. */
async function scenario({ api, submit = () => [200, {}], claim, until, games = ['g1', 'g2', 'g3'], apiUrl, opts = {} }) {
  const log = { submitted: [], released: [], claims: [], submits: 0 };
  const queue = [...games];
  const coord = await listen((url, body) => {
    if (url.endsWith('/claim')) {
      log.claims.push(body);
      const forced = claim?.(body);
      if (forced) return forced;
      const matches = queue.splice(0, 2).map(gameId => ({ gameId, map: 'World', startedAt: '' }));
      return [200, { commit: matches.length ? COMMIT : null, matches, openfrontReqPer10s: 1000, pendingTotal: queue.length }];
    }
    if (url.endsWith('/release')) {
      log.released.push(...body.gameIds);
      if (!body.markOffline) queue.push(...body.gameIds);
      return [200, {}];
    }
    if (url.endsWith('/submit')) {
      log.submits += 1;
      const res = submit(body, log);
      if (res[0] === 200) log.submitted.push(...body.results);
      return res;
    }
    return [200, {}];
  });
  const openfront = await listen(url => api?.(url.split('/').pop()) ?? [200, 'ok']);
  process.env.OPENFRONT_API_BASE = apiUrl ?? openfront.url;
  process.env.HVN_DATA_DIR = fs.mkdtempSync(path.join(tmp, 'data-'));
  const d = new ReplayDispatcher({
    serverUrl: coord.url, workerToken: 't', label: 'test', mode: 'backfill', transport: 'http',
    concurrency: 1, maxReqPer10s: 1000, ownApiKey: true, pollMs: 20, recycleAfter: 300,
    maxRssMb: 1e6, workerOldGenMb: 384, maxWorktrees: 0, prebuiltOnly: true, highPriority: true, ...opts
  });
  d.workerScript = simStub;
  d.breakerBaseMs = 5;
  d.fetchAttempts = 1;
  d.limiter.maxReq = 1e6;
  const timer = setInterval(() => {
    if (until?.(log, d, queue)) void d.requestStop();
  }, 10);
  const guard = setTimeout(() => void d.requestStop(), 20_000);
  process.exitCode = 0;
  await d.run();
  clearInterval(timer);
  clearTimeout(guard);
  const exit = process.exitCode;
  process.exitCode = 0;
  coord.s.close();
  openfront.s.close();
  return { log, exit, d };
}

test('results carry the telemetry version and the facts, compressed', async () => {
  let version;
  const { log, exit } = await scenario({
    submit: b => ((version = b.telemetryVersion), [200, {}]),
    until: l => l.submitted.length >= 0 && l.claims.length > 4
  });
  assert.equal(version, 3);
  assert.equal(log.claims[0].telemetryVersion, 3);
  assert.equal(log.claims[0].onlyReadyCommits, true);
  assert.deepEqual(log.claims[0].readyCommits, [COMMIT]);
  assert.deepEqual(log.submitted.map(r => [r.gameId, r.status, r.facts.game_id]).sort(), [
    ['g1', 'verified', 'g1'], ['g2', 'verified', 'g2'], ['g3', 'verified', 'g3']
  ]);
  assert.equal(exit, 0);
});

for (const [name, opts, code] of [
  ['a rejected API key', { api: () => [401, {}] }, 3],
  ['a blocked host (proxy 403)', { api: () => [403, 'blocked'] }, 4],
  ['an unreachable API', { apiUrl: 'http://127.0.0.1:9' }, 4],
  ['constant rate limiting', { api: () => [429, {}] }, 4],
  ['failing map downloads', { api: () => [200, 'map'] }, 4]
]) {
  test(`${name} stops the worker and never marks a match failed`, async () => {
    const { log, exit } = await scenario(opts);
    assert.equal(exit, code);
    assert.deepEqual(log.submitted, []);
    assert.deepEqual([...new Set(log.released)].sort(), ['g1', 'g2', 'g3']);
  });
}

test('a missing replay and a failed self-check are the only reported failures', async () => {
  const { log } = await scenario({
    api: id => (id === 'g1' ? [404, {}] : id === 'g2' ? [200, 'selfcheck'] : [200, 'ok']),
    until: l => l.claims.length > 4
  });
  const by = Object.fromEntries(log.submitted.map(r => [r.gameId, r.status]));
  assert.deepEqual(by, { g1: 'failed', g2: 'failed', g3: 'verified' });
});

test('an outdated worker stops at once', async () => {
  const { log, exit } = await scenario({ claim: () => [426, {}] });
  assert.equal(exit, 5);
  assert.equal(log.claims.length, 1);
});

test('results survive a server outage in the spillover journal', async () => {
  const { log, d } = await scenario({ submit: () => [401, {}], until: l => l.claims.length > 4 });
  assert.deepEqual(log.submitted, []);
  assert.equal(d.spillover.readAll().length, 3);
  // A later run sends them, without the ones an older version left behind.
  d.spillover.append([{ gameId: 'old', status: 'verified', features: [] }]);
  const sent = [];
  d.backend.submit = async batch => void sent.push(...batch.map(b => b.gameId));
  await d.flushSubmitQueue();
  assert.deepEqual(sent.sort(), ['g1', 'g2', 'g3']);
  assert.equal(d.spillover.readAll().length, 0);
});

test('one bad result does not block the rest of its batch', async () => {
  const { log } = await scenario({
    submit: b => (b.results.some(r => r.gameId === 'g2') ? [400, {}] : [200, {}]),
    claim: b => (b.excluded ? null : undefined),
    until: l => l.submits > 6 || l.claims.length > 8
  });
  const ids = new Set(log.submitted.map(r => r.gameId));
  assert.ok(ids.has('g1') && ids.has('g3') && !ids.has('g2'));
});

test('sizing for a dedicated machine respects CPUs and the container memory limit', () => {
  assert.equal(dedicatedConcurrency(4, 15 * 1024), 4);
  assert.equal(dedicatedConcurrency(16, 4 * 1024), 4);
  assert.equal(dedicatedConcurrency(4, 1024), 1);
  assert.equal(memoryLimitMb(() => '536870912\n'), 512);
  assert.ok(memoryLimitMb(() => 'max\n') > 512);
  // A systemd service: no limit on the root group, 256 MB on its own.
  const systemd = {
    '/proc/self/cgroup': '0::/system.slice/worker.service\n',
    '/sys/fs/cgroup/memory.max': 'max\n',
    '/sys/fs/cgroup/system.slice/worker.service/memory.max': '268435456\n'
  };
  assert.equal(memoryLimitMb(f => systemd[f] ?? assert.fail(f)), 256);
  assert.equal(classifyFetchError({ status: 404 }), 'missing');
  assert.equal(classifyFetchError({ status: 401 }), 'key');
  assert.equal(classifyFetchError(new Error('fetch failed')), 'transient');
  assert.deepEqual(getReadyCommitsOnDisk(), [COMMIT]);
});

test('an autoscaled worker grows with the queue and rests when it is empty', async () => {
  assert.deepEqual(
    [0, 1, 5, 6, 11, 500].map(n => autoscaleThreads(n, 120_000, 4)),
    [0, 1, 1, 2, 3, 4]
  );
  const awake = []; // changes between "has threads" and "has none"
  let late = false;
  const { log, d } = await scenario({
    opts: { autoscale: true, concurrency: 2, restAfterMs: 50, restPollMs: 20 },
    until: (l, disp, queue) => {
      const on = disp.workers.length > 0;
      if (awake.at(-1) !== on) awake.push(on);
      // A match that arrives while the worker rests wakes it up again.
      if (!on && disp.totals.verified === 3 && !late) late = queue.push('g4') > 0;
      return !on && disp.totals.verified === 4;
    }
  });
  assert.deepEqual(log.submitted.map(r => r.gameId).sort(), ['g1', 'g2', 'g3', 'g4']);
  assert.equal(d.targetConcurrency, 0);
  assert.deepEqual(awake.slice(-4), [true, false, true, false]);
});
