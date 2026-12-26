// The remote worker archive and the content-addressed map store.
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';
import { fileURLToPath } from 'node:url';

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'hvn-bundle-test-'));
process.env.ENGINE_POOL_DIR = path.join(tmp, 'pool');
after(() => fs.rmSync(tmp, { recursive: true, force: true }));

const { BUNDLE_FILENAME, BUNDLE_VERSION, readyBundleCommits } = await import('./engine-updater.mjs');
const { WORKER_FILES, buildBundle } = await import('./build-worker-bundle.mjs');
const { gitBlobSha, parseMapIndex } = await import('./map-store.mjs');

const COMMIT = 'a'.repeat(40);
const engineDir = path.join(process.env.ENGINE_POOL_DIR, 'bundles', COMMIT.slice(0, 12));
const mapBytes = Buffer.from([0, 13, 10, 255, 1, 26]);
fs.mkdirSync(engineDir, { recursive: true });
fs.writeFileSync(path.join(engineDir, BUNDLE_FILENAME), '//'.padEnd(2_000, 'x'));
fs.writeFileSync(path.join(engineDir, `${BUNDLE_FILENAME}.meta.json`), JSON.stringify({ version: BUNDLE_VERSION, commit: COMMIT }));
fs.writeFileSync(path.join(engineDir, 'maps.json'), JSON.stringify({ world: { 'map.bin': gitBlobSha(mapBytes), 'map4x.bin': 'f'.repeat(40) } }));
fs.writeFileSync(path.join(engineDir, '.env'), 'SECRET=1');

test('the archive holds the listed files, no others, and is stable', () => {
  const out = path.join(tmp, 'worker.tar.gz');
  assert.equal(buildBundle(out).changed, true);
  const names = execFileSync('tar', ['-tzf', 'worker.tar.gz'], { cwd: tmp, encoding: 'utf8' })
    .split(/\r?\n/).filter(n => n && !n.endsWith('/')).sort();
  const engine = `engine-pool/bundles/${COMMIT.slice(0, 12)}`;
  assert.deepEqual(names, [
    'NOTICE',
    ...WORKER_FILES.map(f => `worker/${f}`),
    `${engine}/${BUNDLE_FILENAME}`,
    `${engine}/${BUNDLE_FILENAME}.meta.json`,
    `${engine}/maps.json`
  ].sort());
  assert.equal(buildBundle(out).changed, false);
});

test('the unpacked archive runs without node_modules', () => {
  const dir = path.join(tmp, 'unpacked');
  fs.mkdirSync(dir);
  execFileSync('tar', ['-xzf', '../worker.tar.gz'], { cwd: dir });
  assert.ok(!fs.readFileSync(path.join(dir, 'worker', 'cloud-worker.sh')).includes('\r'));
  const r = spawnSync(process.execPath, [path.join(dir, 'worker', 'tether.mjs'), '--help'], { encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /--dedicated/);
  assert.deepEqual([...readyBundleCommits().keys()], [COMMIT]);
});

test('map files are downloaded once, byte for byte, and checked', async () => {
  // readMapFile blocks while curl runs, so the server lives here and the reader in a child.
  const asked = [];
  const server = http.createServer((req, res) => {
    asked.push(req.url);
    res.end(req.url.endsWith('/map.bin') ? mapBytes : 'something else');
  });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  const { spawn } = await import('node:child_process');
  const read = name =>
    new Promise(resolve => {
      const code = `import('./map-store.mjs').then(m => process.stdout.write(m.readMapFile(${JSON.stringify(engineDir)}, 'world', '${name}').toString('hex')))`;
      const child = spawn(process.execPath, ['-e', code], {
        cwd: path.dirname(fileURLToPath(import.meta.url)),
        env: {
          ...process.env,
          OPENFRONT_RAW_URL: `http://127.0.0.1:${server.address().port}`,
          OPENFRONT_GIT_URL: path.join(tmp, 'no-such-repo')
        }
      });
      let out = '';
      let err = '';
      child.stdout.on('data', d => (out += d));
      child.stderr.on('data', d => (err += d));
      child.on('exit', status => resolve({ status, out, err }));
    });
  try {
    for (let i = 0; i < 2; i++) assert.equal((await read('map.bin')).out, mapBytes.toString('hex'));
    assert.deepEqual(asked, [`/${COMMIT}/resources/maps/world/map.bin`]);
    const bad = await read('map4x.bin');
    assert.notEqual(bad.status, 0);
    assert.match(bad.err, /transient: map download failed/);
  } finally {
    server.close();
  }
});

test('parseMapIndex keeps the files a simulation reads', () => {
  const sha = 'b'.repeat(40);
  const listing = [
    `100644 blob ${sha}\tresources/maps/world/map.bin`,
    `100644 blob ${sha}\tresources/maps/world/thumbnail.webp`,
    `100644 blob ${sha}\tresources/other/map.bin`
  ].join('\n');
  assert.deepEqual(parseMapIndex(listing), { world: { 'map.bin': sha } });
});
