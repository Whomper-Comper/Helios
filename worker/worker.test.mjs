import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import assert from 'node:assert/strict';
import { validateOpenFrontAuth, SlidingRateLimiter } from './auth.mjs';

test('validateOpenFrontAuth rejects missing or malformed credentials', () => {
  assert.throws(() => validateOpenFrontAuth('', 'Bot/1.0'), /OPENFRONT_API_KEY/);
  assert.throws(() => validateOpenFrontAuth('invalid_key', 'Bot/1.0'), /ofdata_/);
  assert.throws(() => validateOpenFrontAuth('ofdata_12345', ''), /OPENFRONT_USER_AGENT/);
  const ok = validateOpenFrontAuth('ofdata_12345', 'HvN-Elo-Worker/2.0');
  assert.equal(ok.apiKey, 'ofdata_12345');
  assert.equal(ok.userAgent, 'HvN-Elo-Worker/2.0');
});

test('SlidingRateLimiter supports dynamic budget scaling and cooldown callback', () => {
  let reportedCooldown = 0;
  const limiter = new SlidingRateLimiter(50, {
    onRateLimited: ms => {
      reportedCooldown = ms;
    }
  });
  assert.equal(limiter.getMaxReq(), 50);
  limiter.setMaxReq(18);
  assert.equal(limiter.getMaxReq(), 18);
  limiter.triggerCooldown(1500);
  assert.equal(reportedCooldown, 1500);
});

test('SpilloverJournal round-trips and clears pending results cleanly', async () => {
  const { SpilloverJournal } = await import('./sim-dispatcher.mjs');
  const tmpFile = path.join(os.tmpdir(), `hvn-spillover-test-${process.pid}.ndjson`);
  try {
    const j = new SpilloverJournal(tmpFile);
    j.append([{ gameId: 'g1', status: 'verified' }, { gameId: 'g2', status: 'desync' }]);
    assert.equal(j.readAll().length, 2);
    j.replaceAll([{ gameId: 'g2', status: 'desync' }]);
    assert.deepEqual(j.readAll(), [{ gameId: 'g2', status: 'desync' }]);
    j.replaceAll([]);
    assert.equal(fs.existsSync(tmpFile), false);
  } finally {
    try {
      fs.unlinkSync(tmpFile);
    } catch {
      // ignore
    }
  }
});

test('restoreEditedTerrain rolls back in-place waterNukes terrain mutations in O(editCount)', async () => {
  const { restoreEditedTerrain } = await import('./sim-worker.ts');
  const terrain = new Uint8Array([0x85, 0x8a, 0x00, 0xc3, 0x9f]);
  const pristine = terrain.slice();

  // Simulate GameMapImpl water-nuke edits on tile 0 and tile 3
  const editTiles = new Uint32Array([0, 3, 0, 0]);
  const editOriginal = new Uint8Array([0x85, 0xc3, 0, 0]);
  terrain[0] = 0x00;
  terrain[3] = 0x20;

  const mockMap = {
    terrain,
    editTiles,
    editOriginal,
    editCount: 2,
    editedMask: new Uint8Array([0b00001001])
  };

  assert.equal(restoreEditedTerrain(mockMap), true);
  assert.deepEqual([...terrain], [...pristine]);
  assert.equal(mockMap.editCount, 0);
  assert.equal(mockMap.editedMask, null);
});

test('takeNextReadyForSlot prioritizes exact (worktreePath, map) affinity before worktree and FIFO', async () => {
  const { takeNextReadyForSlot } = await import('./sim-dispatcher.mjs');
  const queue = [
    { worktreePath: '/wt/a', item: { gameId: 'g1', map: 'Asia' } },
    { worktreePath: '/wt/b', item: { gameId: 'g2', map: 'World' } },
    { worktreePath: '/wt/b', item: { gameId: 'g3', map: 'Europe' } }
  ];

  // 1. Exact (worktreePath, map) match picks g3
  const first = takeNextReadyForSlot(queue, '/wt/b', 'Europe');
  assert.equal(first.item.gameId, 'g3');

  // 2. Same worktreePath fallback picks g2
  const second = takeNextReadyForSlot(queue, '/wt/b', 'Europe');
  assert.equal(second.item.gameId, 'g2');

  // 3. FIFO fallback picks g1
  const third = takeNextReadyForSlot(queue, '/wt/b', 'Europe');
  assert.equal(third.item.gameId, 'g1');
  assert.equal(takeNextReadyForSlot(queue, '/wt/b', 'Europe'), null);
});

test('normalizeCpuDuty, computeDutyIntervalTicks, and computeDutySleepMs enforce staggered fan-friendly bounds', async () => {
  const { normalizeCpuDuty, computeDutyIntervalTicks, computeDutySleepMs } = await import('./sim-worker.ts');
  const { computeMemoryAwareConcurrency } = await import('./sim-dispatcher.mjs');
  assert.equal(normalizeCpuDuty(100), 100);
  assert.equal(normalizeCpuDuty(undefined), 100);
  assert.equal(normalizeCpuDuty(5), 10);
  assert.equal(normalizeCpuDuty(25), 25);
  assert.equal(computeDutyIntervalTicks(25), 30);
  assert.equal(computeDutyIntervalTicks(60), 80);
  assert.equal(computeDutySleepMs(40, 100), 0);
  assert.equal(computeDutySleepMs(50, 50), 50);
  assert.equal(computeDutySleepMs(500, 15), 180);
  assert.ok(computeMemoryAwareConcurrency('', { spread: true }) >= 1);
});

test('takeNextReadyForSlot honors preferNonHeavy throttling without starving slots', async () => {
  const { takeNextReadyForSlot, isHeavyMap } = await import('./sim-dispatcher.mjs');
  assert.equal(isHeavyMap('World'), true);
  assert.equal(isHeavyMap('Baikal Nuke Wars'), true);
  assert.equal(isHeavyMap('Four Islands'), false);

  const queue = [
    { worktreePath: '/wt/a', item: { gameId: 'gHeavy1', map: 'World' } },
    { worktreePath: '/wt/a', item: { gameId: 'gLight1', map: 'Four Islands' } },
    { worktreePath: '/wt/a', item: { gameId: 'gHeavy2', map: 'Europe' } }
  ];

  // When heavy slots are saturated, picks the non-heavy map even if heavy map matches affinity
  const first = takeNextReadyForSlot(queue, '/wt/a', 'World', { preferNonHeavy: true });
  assert.equal(first.item.gameId, 'gLight1');

  // When only heavy maps remain, still dispatches so worker slots never sit idle
  const second = takeNextReadyForSlot(queue, '/wt/a', 'World', { preferNonHeavy: true });
  assert.equal(second.item.gameId, 'gHeavy1');
});

test('classifyBuildError treats unverified/transient checkouts as transient and only verified missing files as NEEDS_ADAPTER', async () => {
  const { classifyBuildError, hasCompatibleSharedDeps } = await import('./engine-updater.mjs');
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hvn-updater-test-'));
  try {
    // Empty directory without verifiedCleanCheckout must be transient (never poison matches!)
    const transient = classifyBuildError(tmpDir, 'missing expected engine files', {
      verifiedCleanCheckout: false
    });
    assert.equal(transient.status, 'TRANSIENT_ERROR');
    assert.equal(transient.permanent, false);

    // Windows lock error must be transient
    const lockErr = classifyBuildError(tmpDir, 'EBUSY: resource busy or locked', {
      verifiedCleanCheckout: true
    });
    assert.equal(lockErr.status, 'TRANSIENT_ERROR');
    assert.equal(lockErr.permanent, false);

    // Verified clean checkout with root package.json but missing required engine files -> NEEDS_ADAPTER
    fs.writeFileSync(path.join(tmpDir, 'package.json'), '{"name":"openfront"}\n', 'utf8');
    const perm = classifyBuildError(tmpDir, 'missing expected engine files', {
      verifiedCleanCheckout: true
    });
    assert.equal(perm.status, 'NEEDS_ADAPTER');
    assert.equal(perm.permanent, true);

    // hasCompatibleSharedDeps validates major versions against packages/*/package.json
    fs.mkdirSync(path.join(tmpDir, 'packages', 'engine'), { recursive: true });
    fs.writeFileSync(
      path.join(tmpDir, 'packages', 'engine', 'package.json'),
      JSON.stringify({ dependencies: { '@openfront/engine-api': '0.0.0', zod: '^4.6.7' } }),
      'utf8'
    );
    const sharedNm = path.join(tmpDir, 'shared_nm');
    fs.mkdirSync(path.join(sharedNm, 'zod'), { recursive: true });
    fs.writeFileSync(path.join(sharedNm, 'zod', 'package.json'), '{"version":"4.6.7"}', 'utf8');
    assert.equal(hasCompatibleSharedDeps(tmpDir, sharedNm), true);

    fs.writeFileSync(path.join(sharedNm, 'zod', 'package.json'), '{"version":"3.24.0"}', 'utf8');
    assert.equal(hasCompatibleSharedDeps(tmpDir, sharedNm), false);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('attacks sent in the tick that ends the spawn phase are counted', async () => {
  const { ReplayFactsRecorder, FLOWS } = await import('./replay-facts.ts');
  const player = {
    numTilesOwned: () => 52, troops: () => 1000, gold: () => 0n, outgoingAttacks: () => [{ troops: () => 700 }], units: () => []
  };
  const human = { player, cur: FLOWS.map(() => 5), state: { tiles: [], tilesMax: [], troops: [], max: [], gold: [] } };
  const recorder = Object.assign(Object.create(ReplayFactsRecorder.prototype), {
    now: 201, humans: [human], global: {}, indexPlayers() {}, opts: { UnitType: { TransportShip: 'Transport' } }
  });
  recorder.start();
  const kept = FLOWS.filter((_, i) => human.cur[i] === 5);
  // Everything else is already part of the opening balance.
  assert.deepEqual(kept, ['intents', 'atkSentN', 'atkSentB', 'atkSentH', 'atkSentT', 'atkCancel']);
  assert.equal(human.pool, 700);
});
