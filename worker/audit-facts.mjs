#!/usr/bin/env node
// Proves the telemetry on real matches. Run it after OpenFront changes its engine or before
// trusting a new counter:
//
//   node worker/audit-facts.mjs <dir with <gameId>.json[.zst] replays> [options]
//     --parity       also run the engine's own tick loop; the facts must be identical
//     --shard i/n    split the work over n processes
//     --limit <n>    only the first n matches
//     --out <dir>    keep the facts, for `cargo test --lib real_facts -- --ignored`
//
// For every match: the replay must reproduce OpenFront's state hashes, the recorder's own books
// must balance (see crossCheck in replay-facts.ts), and the counters must agree with the
// end-of-game stats that the players' clients reported to OpenFront.
// AGPL-3.0; the engine is © OpenFront and Contributors.

import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';

const sum = a => (a || []).reduce((s, v) => s + v, 0);
const at = (a, i) => Number(a?.[i] || 0);
const total = (o, i) => Object.values(o || {}).reduce((s, v) => s + at(v, i), 0);
const isStructure = e => e[2] !== 'tr' && e[2] !== 'ts';

/** `[name, recorded, reported]` for one player. */
function counters(p, s, idleHumans) {
  const flow = k => sum(p.flows[k]);
  const ev = k => p.ev.filter(e => e[1] === k);
  return [
    ['gold.work', flow('goldWork'), at(s.gold, 0)],
    ['gold.war', flow('goldWar'), at(s.gold, 1)],
    ['gold.trade', flow('goldTrade'), at(s.gold, 2)],
    ['gold.steal', flow('goldSteal'), at(s.gold, 3)],
    ['gold.trainSelf', flow('goldTrainSelf'), at(s.gold, 4)],
    ['gold.trainOther', flow('goldTrainOther'), at(s.gold, 5)],
    ['gold.received', flow('goldRecv'), at(s.gold, 6)],
    ['killed at', p.death?.[0] ?? -1, s.killedAt === undefined ? -1 : Number(s.killedAt)],
    ['betrayals', ev('B').length, Number(s.betrayals || 0)],
    ['units.built', ev('b').length, total(s.units, 0)],
    ['units.destroyed', ev('k').filter(isStructure).length, total(s.units, 1)],
    ['units.captured', ev('c').filter(isStructure).length, total(s.units, 2)],
    ['boats.sunk', ev('k').filter(e => e[2] === 'tr').length, at(s.boats?.trans, 3)],
    ['bombs.launched', ev('N').length, total(s.bombs, 0)],
    ['bombs.intercepted', ev('I').length, total(s.bombs, 2)],
    // The engine counts every wipe of a territory, also when the victim survives on an island, but
    // not taking over a human who never attacked.
    ['conquests', ev('Q').filter(e => !idleHumans.has(e[2])).length, sum((s.conquests || []).map(Number))]
  ];
}

/**
 * Compare facts with the stats in the game record. The reporting client's snapshot can be a few
 * ticks old. Work gold grows by the same amount every tick for everyone, so its gap gives that age:
 * at age 0 every counter must be exact.
 */
export function compareWithReported(facts, reportedPlayers) {
  const pairs = facts.players
    .map(p => [p, reportedPlayers.find(r => r.publicID === p.public_id)?.stats])
    .filter(([, s]) => s);
  const lags = new Set(
    pairs.filter(([, s]) => s.killedAt === undefined).map(([p, s]) => sum(p.flows.goldWork) - at(s.gold, 0))
  );
  const exact = lags.size === 1 && lags.has(0);
  const attacked = p => ['atkSentN', 'atkSentB', 'atkSentH', 'atkSentT'].some(k => sum(p.flows[k]) > 0);
  const idleHumans = new Set(facts.players.filter(p => !attacked(p)).map(p => p.i));
  const differences = [];
  let compared = 0;
  for (const [p, s] of pairs) {
    for (const [name, mine, theirs] of counters(p, s, idleHumans)) {
      compared += 1;
      if (Math.abs(mine - theirs) > (name.startsWith('gold.') ? 1 : 0)) differences.push([name, p.i, mine, theirs]);
    }
  }
  return { exact, consistentAge: lags.size <= 1, compared, players: pairs.length, differences };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const value = name => (args.includes(name) ? args[args.indexOf(name) + 1] : undefined);
  const dir = args[0];
  if (!dir || dir.startsWith('--')) {
    console.error('Usage: node worker/audit-facts.mjs <replay dir> [--parity] [--shard i/n] [--limit n] [--out dir]');
    process.exit(2);
  }
  const print = line => process.stdout.write(`${line}\n`); // the simulator mutes console.log
  const { ensureCommitWorktree } = await import('./engine-updater.mjs');
  const { simulateReplay } = await import('./sim-worker.ts');
  const [shard, shards] = (value('--shard') || '0/1').split('/').map(Number);
  const files = fs.readdirSync(dir).filter(f => /\.json(\.zst)?$/.test(f)).sort()
    .filter((_, i) => i % shards === shard).slice(0, Number(value('--limit')) || undefined);
  const out = value('--out');
  if (out) fs.mkdirSync(out, { recursive: true });

  const tally = { matches: 0, bad: 0, players: 0, compared: 0, exactMatches: 0 };
  for (const f of files) {
    const raw = fs.readFileSync(path.join(dir, f));
    const buf = f.endsWith('.zst') ? zlib.zstdDecompressSync(raw) : raw;
    const record = JSON.parse(buf);
    const gameId = f.split('.')[0];
    const problems = [];
    const engine = await ensureCommitWorktree(record.gitCommit, { skipDbSync: true });
    const run = forceLegacyTick =>
      simulateReplay({ gameId, worktreePath: engine.worktreePath, replayBuffer: new Uint8Array(buf).buffer, forceLegacyTick });
    const fast = await run(false);
    if (fast.status !== 'verified') problems.push(`${fast.status}: ${fast.reason || `tick ${fast.tick}`}`);
    else {
      if (args.includes('--parity')) {
        const slow = await run(true);
        if (JSON.stringify(slow.facts) !== JSON.stringify(fast.facts)) problems.push('the two tick loops give different facts');
      }
      const c = compareWithReported(fast.facts, record.info.players);
      tally.players += c.players;
      tally.compared += c.compared;
      if (!c.consistentAge) problems.push('reported stats have no single age');
      if (c.exact) {
        tally.exactMatches += 1;
        for (const [name, who, mine, theirs] of c.differences) problems.push(`${name} p${who}: recorded ${mine}, reported ${theirs}`);
      }
      if (out) fs.writeFileSync(path.join(out, `${gameId}.json`), JSON.stringify({ gameId, status: fast.status, facts: fast.facts }));
    }
    tally.matches += 1;
    if (problems.length) tally.bad += 1;
    print(`${problems.length ? 'BAD' : 'ok '} ${gameId} ${record.info.config?.gameMap} ${problems.slice(0, 5).join('; ')}`);
  }
  print(JSON.stringify(tally));
  if (tally.bad) process.exitCode = 1;
}
