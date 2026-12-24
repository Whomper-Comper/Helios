import test from 'node:test';
import assert from 'node:assert/strict';
import { validateOpenFrontAuth } from './auth.mjs';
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
});
