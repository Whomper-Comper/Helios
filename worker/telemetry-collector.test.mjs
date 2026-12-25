import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import assert from 'node:assert/strict';
import { validateOpenFrontAuth, SlidingRateLimiter } from './auth.mjs';
import { TelemetryCollector, computeMaxTroops, computeTroopRegen } from './telemetry-collector.ts';

test('validateOpenFrontAuth rejects missing or malformed credentials', () => {
  assert.throws(() => validateOpenFrontAuth('', 'Bot/1.0'), /OPENFRONT_API_KEY/);
  assert.throws(() => validateOpenFrontAuth('invalid_key', 'Bot/1.0'), /ofdata_/);
  assert.throws(() => validateOpenFrontAuth('ofdata_12345', ''), /OPENFRONT_USER_AGENT/);
  const ok = validateOpenFrontAuth('ofdata_12345', 'HvN-Elo-Worker/2.0');
  assert.equal(ok.apiKey, 'ofdata_12345');
  assert.equal(ok.userAgent, 'HvN-Elo-Worker/2.0');
});

test('TelemetryCollector enforces global netting, 50/50 rail split, spawnkills, and unbordered vs bordering cap rules', () => {
  const collector = new TelemetryCollector({
    gameId: 'gTest1',
    randomSpawn: false, // spawnPhaseEnd = 350
    numTurns: 5000,
    players: [
      { clientId: 'cA', publicId: 'pA', playerId: 1, team: 'Humans' },
      { clientId: 'cB', publicId: 'pB', playerId: 2, team: 'Humans' },
      { clientId: 'cC', publicId: 'pC', playerId: 3, team: 'Humans' }
    ]
  });

  assert.equal(collector.spawnPhaseEnd, 350);

  // Post-spawn intents so none are AFK
  collector.recordIntent('cA', 400);
  collector.recordIntent('cB', 400);
  collector.recordIntent('cC', 400);

  // 3-way ring loop A -> B -> C -> A (100k each) must net to 0 for all 3 players
  // Space ticks > 200 apart so relay exemption doesn't suppress recv tracking
  collector.recordTroopDonation({
    tick: 410, donorClientId: 'cA', recipientClientId: 'cB', amount: 100_000,
    recipientTroops: 50_000, recipientMaxTroops: 300_000, recipientBordersNation: true, recipientHasNavalStrike: false
  });
  collector.recordTroopDonation({
    tick: 700, donorClientId: 'cB', recipientClientId: 'cC', amount: 100_000,
    recipientTroops: 50_000, recipientMaxTroops: 300_000, recipientBordersNation: true, recipientHasNavalStrike: false
  });
  collector.recordTroopDonation({
    tick: 1000, donorClientId: 'cC', recipientClientId: 'cA', amount: 100_000,
    recipientTroops: 50_000, recipientMaxTroops: 300_000, recipientBordersNation: true, recipientHasNavalStrike: false
  });

  // Cross-player rail stop 50/50 credit; dead-end isolated earns 0
  collector.recordRailStop({
    tick: 800, trainOwnerClientId: 'cA', cityOwnerClientId: 'cB',
    trainOwnerGoldEarned: 20_000, cityOwnerGoldEarned: 10_000, isDeadEndIsolated: false
  });
  collector.recordRailStop({
    tick: 810, trainOwnerClientId: 'cA', cityOwnerClientId: 'cC',
    trainOwnerGoldEarned: 20_000, cityOwnerGoldEarned: 10_000, isDeadEndIsolated: true
  });

  // Fixed-spawn lobby spawnkill at tick 650 (<= 350 + 300) split 50/50 between cA and cB
  collector.recordNationCombat({ tick: 500, humanClientId: 'cA', nationId: 'n1', nationTroopsKilled: 50_000, isDefending: false, ownTroopsLostDefending: 0 });
  collector.recordNationCombat({ tick: 510, humanClientId: 'cB', nationId: 'n1', nationTroopsKilled: 50_000, isDefending: false, ownTroopsLostDefending: 0 });
  collector.recordNationConquest(650, 'n1', 'cA');

  // Sampling unbordered 88% cap (cC) vs Nation-bordering 98% cap (cA)
  const maxT = computeMaxTroops(10_000, 1);
  assert.ok(computeTroopRegen(0.42 * maxT, maxT) > computeTroopRegen(0.88 * maxT, maxT));
  collector.sampleTick10(1500, [
    { clientId: 'cA', troops: 0.98 * maxT, tiles: 10_000, cityLevelSum: 1, bordersAliveNation: true, hasActiveNavalStrike: false },
    { clientId: 'cB', troops: 0.40 * maxT, tiles: 10_000, cityLevelSum: 1, bordersAliveNation: true, hasActiveNavalStrike: false },
    { clientId: 'cC', troops: 0.88 * maxT, tiles: 10_000, cityLevelSum: 1, bordersAliveNation: false, hasActiveNavalStrike: false }
  ]);

  // Warship deployment & effectiveness: cA builds effective warships; cB spams ineffective warships
  collector.recordWarshipBuilt('cA', 600);
  collector.recordWarshipBuilt('cA', 620);
  collector.recordWarshipCombat({ clientId: 'cA', tick: 700, enemyWarshipSunk: 3, enemyTransportSunk: 4, enemyTradeRaided: 2 });
  collector.recordWarshipBuilt('cB', 600);
  collector.recordWarshipBuilt('cB', 610);
  collector.recordWarshipCombat({ clientId: 'cB', tick: 700, ownWarshipLost: 2 });

  const rows = collector.finalize(500);
  const byId = Object.fromEntries(rows.map(r => [r.player_id, r]));

  assert.equal(byId[1].warships_built, 2);
  assert.ok(byId[1].warship_effectiveness > 0);
  assert.equal(byId[2].warships_built, 2);
  assert.equal(byId[2].warship_effectiveness, 0);

  assert.equal(byId[1].troops_sent_net, 0);
  assert.equal(byId[2].troops_sent_net, 0);
  assert.equal(byId[3].troops_sent_net, 0);

  assert.equal(byId[1].allied_rail_gold, 5_000);
  assert.equal(byId[2].allied_rail_gold, 10_000);
  assert.equal(byId[3].allied_rail_gold, 0);

  assert.equal(byId[1].nation_spawnkills_milli, 500);
  assert.equal(byId[2].nation_spawnkills_milli, 500);

  assert.equal(byId[1].unbordered_cap_ticks, 0);
  assert.equal(byId[1].unbordered_regen_waste, 0);
  assert.ok(byId[3].unbordered_regen_waste > 0);
  assert.equal(byId[1].public_id, 'pA');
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

test('TelemetryCollector emits public_id without requiring DB playerId and handles attack cancel', () => {
  const collector = new TelemetryCollector({
    gameId: 'gRemote1',
    randomSpawn: true,
    numTurns: 3000,
    players: [
      { clientId: 'c1', publicId: 'pubRemote1', team: 'Humans' },
      { clientId: 'c2', publicId: 'pubRemote2', team: 'Humans' }
    ]
  });
  collector.recordIntent('c1', 250);
  collector.recordIntent('c2', 250);
  collector.recordNationCombat({
    tick: 400,
    humanClientId: 'c1',
    nationId: 'n1',
    nationTroopsKilled: 100_000,
    isDefending: false,
    ownTroopsLostDefending: 0
  });
  collector.recordNationCombatCancel('c1', 'n1', 25_000);
  collector.recordAlliedRailGoldDirect('c1', 450, 20_000);
  collector.recordAlliedTradePayout(460, 'c1', 'c2', 12_000);
  collector.recordNukeDamage('c1', 3, 1);
  collector.recordTeammateNukeIntercepted('c2', 2);

  const rows = collector.finalize(300);
  const byPub = Object.fromEntries(rows.map(r => [r.public_id, r]));
  assert.equal(byPub.pubRemote1.player_id, undefined);
  assert.equal(byPub.pubRemote1.nation_troops_killed, 75_000);
  assert.equal(byPub.pubRemote1.allied_rail_gold, 10_000);
  assert.equal(byPub.pubRemote1.allied_trade_gold, 12_000);
  assert.equal(byPub.pubRemote1.net_enemy_nuke_dmg, 2);
  assert.equal(byPub.pubRemote2.sams_teammate, 2);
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
