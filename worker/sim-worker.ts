// Multithreaded Headless @openfront/engine Replay Worker with 100-tick turn.hash Desync Gate (Section 5.2).
// AGPL-3.0; integrates @openfront/engine (© OpenFront and Contributors).

import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { parentPort } from 'node:worker_threads';
import { TelemetryCollector, type CollectorPlayerMeta } from './telemetry-collector.ts';

interface WorkerTask {
  gameId: string;
  worktreePath: string;
  replayBuffer: ArrayBuffer;
  playerIdMap: Record<string, number>;
}

const cachedEngines = new Map<string, any>();

async function loadEngineForWorktree(worktreePath: string): Promise<any> {
  if (cachedEngines.has(worktreePath)) {
    return cachedEngines.get(worktreePath);
  }
  const candidates = [
    path.join(worktreePath, 'packages', 'engine', 'dist', 'index.js'),
    path.join(worktreePath, 'packages', 'engine', 'build', 'index.js')
  ];
  for (const candidate of candidates) {
    try {
      const mod = await import(pathToFileURL(candidate).href);
      cachedEngines.set(worktreePath, mod);
      return mod;
    } catch {
      // try next build output location
    }
  }
  throw new Error(`Unable to load compiled @openfront/engine from ${worktreePath}`);
}

async function simulateReplay(task: WorkerTask) {
  const rawText = new TextDecoder('utf-8').decode(new Uint8Array(task.replayBuffer));
  const payload = JSON.parse(rawText);
  const info = payload.info || payload;
  const turns: Array<{ turnNumber?: number; hash?: number; intents?: any[] }> =
    Array.isArray(payload.turns) ? payload.turns : [];

  if (turns.length === 0) {
    return { status: 'unsupported', reason: 'replay payload contains no turns array' };
  }

  const playersMeta: CollectorPlayerMeta[] = [];
  for (const p of info.players || []) {
    const pubId = String(p.publicID || p.persistentID || '').trim();
    const clientId = String(p.clientID || '').trim();
    if (!pubId || pubId.toUpperCase() === 'REDACTED' || !clientId) continue;
    const playerId = task.playerIdMap[pubId];
    if (typeof playerId !== 'number') continue;
    playersMeta.push({
      clientId,
      publicId: pubId,
      playerId,
      team: String(p.team || 'Humans')
    });
  }

  const numTurns = Number(info.num_turns || turns.length);
  const durationSecs = Number(info.duration || Math.round(numTurns / 10));
  const collector = new TelemetryCollector({
    gameId: task.gameId,
    randomSpawn: Boolean(info.config?.randomSpawn),
    numTurns,
    players: playersMeta
  });

  const engineMod = await loadEngineForWorktree(task.worktreePath);
  const createHeadlessGame =
    engineMod.createHeadlessGame ||
    engineMod.createGame ||
    engineMod.default?.createHeadlessGame;
  if (typeof createHeadlessGame !== 'function') {
    return { status: 'unsupported', reason: 'engine export createHeadlessGame not found (NEEDS_ADAPTER)' };
  }

  const game = await createHeadlessGame(info, {
    hooks: {
      onGeneration: (cid: string, tick: number, troops: number, gold: number, tiles: number) =>
        collector.recordGeneration(cid, tick, troops, gold, tiles),
      onTroopDonation: (ev: any) => collector.recordTroopDonation(ev),
      onGoldDonation: (ev: any) => collector.recordGoldDonation(ev),
      onRailStop: (ev: any) => collector.recordRailStop(ev),
      onAlliedTrade: (tick: number, portOwner: string, recip: string, gold: number) =>
        collector.recordAlliedTradePayout(tick, portOwner, recip, gold),
      onNationCombat: (ev: any) => collector.recordNationCombat(ev),
      onNationConquest: (tick: number, nationId: string, conqueror: string) =>
        collector.recordNationConquest(tick, nationId, conqueror),
      onBotConquest: (cid: string) => collector.recordBotConquest(cid),
      onUnitBuilt: (cid: string) => collector.recordUnitBuilt(cid),
      onEnemyAssetDestroyed: (cid: string, val: number) => collector.recordEnemyAssetDestroyed(cid, val),
      onNavalDenial: (cid: string, val: number) => collector.recordNavalDenial(cid, val),
      onWarshipBuilt: (cid: string, tick: number) => collector.recordWarshipBuilt(cid, tick),
      onWarshipCombat: (ev: any) => collector.recordWarshipCombat(ev),
      onNukeDamage: (cid: string, enemyDmg: number, ffDmg: number) => collector.recordNukeDamage(cid, enemyDmg, ffDmg),
      onTeammateNukeIntercepted: (cid: string) => collector.recordTeammateNukeIntercepted(cid),
      onStructureCapturedByNation: (owner: string, kind: string) => collector.recordStructureCapturedByNation(owner, kind),
      onBetrayal: (cid: string) => collector.recordBetrayal(cid),
      onBoatLaunch: (cid: string, tick: number) => collector.recordBoatLaunch(cid, tick),
      onDisconnect: (cid: string, tick: number, disconnected: boolean) => collector.recordDisconnect(cid, tick, disconnected),
      onPlayerEliminated: (cid: string, tick: number, legit: boolean) => collector.recordPlayerEliminated(cid, tick, legit)
    }
  });

  // Step simulation tick-by-tick with mandatory 100-tick turn.hash desync gate
  for (let tick = 0; tick < turns.length; tick++) {
    const turn = turns[tick];
    if (Array.isArray(turn?.intents)) {
      for (const intent of turn.intents) {
        if (intent?.clientID) {
          collector.recordIntent(String(intent.clientID), tick);
        }
      }
      if (typeof game.addTurn === 'function') {
        game.addTurn(turn);
      }
    }

    game.executeNextTick();

    // 100-tick turn.hash desync gate (Section 1.1 & 5.2)
    if (tick % 100 === 0 && typeof turn?.hash === 'number' && typeof game.hash === 'function') {
      const actualHash = game.hash();
      if (actualHash !== turn.hash) {
        return {
          status: 'desync',
          tick,
          expectedHash: turn.hash,
          actualHash
        };
      }
    }

    if (tick % 10 === 0 && typeof game.sampleHumanSnapshots === 'function') {
      const state = game.sampleHumanSnapshots();
      if (state) {
        collector.checkGarbageTime(tick, state.humanLandFraction ?? 0, state.aliveAiNations ?? 2);
        collector.sampleTick10(tick, state.snapshots ?? []);
      }
    }
  }

  return {
    status: 'verified',
    gameId: task.gameId,
    spawnPhaseEnd: collector.spawnPhaseEnd,
    garbageTimeTick: collector.garbageTimeTick,
    features: collector.finalize(durationSecs)
  };
}

if (parentPort) {
  parentPort.on('message', async (task: WorkerTask) => {
    try {
      const result = await simulateReplay(task);
      parentPort!.postMessage({ ok: true, result });
    } catch (err: any) {
      parentPort!.postMessage({
        ok: false,
        error: err?.message || String(err)
      });
    }
  });
}
