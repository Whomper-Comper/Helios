// Multithreaded Headless @openfront/engine Replay Worker using OpenFrontIO's real GameRunner
// with mandatory 100-tick turn.hash Desync Gate (Section 5.2).
// AGPL-3.0; integrates @openfront/engine (© OpenFront and Contributors).

import fs from 'node:fs';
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

interface EngineModules {
  PlayerInfo: any;
  PlayerType: any;
  UnitType: any;
  GameMapType: any;
  GameUpdateType: any;
  loadTerrainMap: any;
  PseudoRandom: any;
  simpleHash: any;
  EngineConfig: any;
  Executor: any;
  createGame: any;
  createNationsForGame: any;
  GameRunner: any;
  loadMapFiles: any;
  decompressGameRecord: any;
  toWireGameStartInfo: any;
}

const cachedEngines = new Map<string, EngineModules>();
const cachedMapFiles = new Map<string, any>();

function importWt(worktreePath: string, relPath: string): Promise<any> {
  return import(pathToFileURL(path.join(worktreePath, relPath)).href);
}

async function loadEngineForWorktree(worktreePath: string): Promise<EngineModules> {
  const existing = cachedEngines.get(worktreePath);
  if (existing) return existing;

  const [
    gameTypes,
    gameUpdates,
    terrainLoader,
    pseudoRandom,
    util,
    engineConfig,
    execMgr,
    gameImpl,
    nationCreation,
    gameRunner,
    mapLoader,
    sharedUtil
  ] = await Promise.all([
    importWt(worktreePath, 'packages/engine-api/src/game/GameTypes.ts'),
    importWt(worktreePath, 'packages/engine-api/src/game/GameUpdates.ts'),
    importWt(worktreePath, 'packages/engine-lib/src/game/TerrainMapLoader.ts'),
    importWt(worktreePath, 'packages/engine-lib/src/PseudoRandom.ts'),
    importWt(worktreePath, 'packages/engine-lib/src/Util.ts'),
    importWt(worktreePath, 'packages/engine/src/configuration/EngineConfig.ts'),
    importWt(worktreePath, 'packages/engine/src/execution/ExecutionManager.ts'),
    importWt(worktreePath, 'packages/engine/src/game/GameImpl.ts'),
    importWt(worktreePath, 'packages/engine/src/game/NationCreation.ts'),
    importWt(worktreePath, 'packages/engine/src/GameRunner.ts'),
    importWt(worktreePath, 'packages/shared/src/GameMapLoader.ts'),
    importWt(worktreePath, 'packages/shared/src/SharedUtil.ts')
  ]);

  const mods: EngineModules = {
    PlayerInfo: gameTypes.PlayerInfo,
    PlayerType: gameTypes.PlayerType,
    UnitType: gameTypes.UnitType,
    GameMapType: gameTypes.GameMapType,
    GameUpdateType: gameUpdates.GameUpdateType,
    loadTerrainMap: terrainLoader.loadTerrainMap,
    PseudoRandom: pseudoRandom.PseudoRandom,
    simpleHash: util.simpleHash,
    EngineConfig: engineConfig.EngineConfig,
    Executor: execMgr.Executor,
    createGame: gameImpl.createGame,
    createNationsForGame: nationCreation.createNationsForGame,
    GameRunner: gameRunner.GameRunner,
    loadMapFiles: mapLoader.loadMapFiles,
    decompressGameRecord: sharedUtil.decompressGameRecord,
    toWireGameStartInfo: sharedUtil.toWireGameStartInfo
  };
  cachedEngines.set(worktreePath, mods);
  return mods;
}

function createNodeMapLoader(mapsDir: string, GameMapType: any) {
  return {
    getMapData(map: string) {
      const key = Object.keys(GameMapType).find(k => GameMapType[k] === map);
      if (!key) {
        throw new Error(`unknown map: ${map}`);
      }
      const dir = path.join(mapsDir, key.toLowerCase());
      const readBin = (name: string) => async () =>
        new Uint8Array(fs.readFileSync(path.join(dir, name)));
      return {
        mapBin: readBin('map.bin'),
        map4xBin: readBin('map4x.bin'),
        map16xBin: readBin('map16x.bin'),
        manifest: async () => JSON.parse(fs.readFileSync(path.join(dir, 'manifest.json'), 'utf8')),
        webpPath: path.join(dir, 'thumbnail.webp'),
        layerImage: async () => {
          throw new Error('Layer images are not supported in headless replay worker');
        }
      };
    }
  };
}

async function getCachedMapFiles(worktreePath: string, mods: EngineModules, gameMap: string, gameMapSize: string) {
  const key = `${worktreePath}::${gameMap}::${gameMapSize}`;
  if (cachedMapFiles.has(key)) return cachedMapFiles.get(key);
  const loader = createNodeMapLoader(path.join(worktreePath, 'resources', 'maps'), mods.GameMapType);
  const files = await mods.loadMapFiles(loader, gameMap, gameMapSize);
  cachedMapFiles.set(key, files);
  return files;
}

function toBigIntNum(v: unknown): number {
  if (typeof v === 'bigint') return Number(v);
  if (typeof v === 'number') return Number.isFinite(v) ? v : 0;
  if (typeof v === 'string' && /^-?\d+$/.test(v.trim())) return Number(BigInt(v.trim()));
  return 0;
}

function computeCityLevelSum(player: any, cityType: any): number {
  try {
    const cities = player.units(cityType);
    let total = 0;
    for (const c of cities) {
      total += typeof c.level === 'function' ? Number(c.level() || 1) : 1;
    }
    return total;
  } catch {
    return 0;
  }
}

function computeMaxTroopsForPlayer(tiles: number, cityLevelSum: number): number {
  return 2 * (Math.pow(Math.max(0, tiles), 0.6) * 1000 + 50_000) + Math.max(0, cityLevelSum) * 250_000;
}

async function simulateReplay(task: WorkerTask) {
  // Silence per-tick debug logging from OpenFront engine
  console.debug = () => {};

  const rawText = new TextDecoder('utf-8').decode(new Uint8Array(task.replayBuffer));
  const rawPayload = JSON.parse(rawText);
  const mods = await loadEngineForWorktree(task.worktreePath);

  const record =
    typeof mods.decompressGameRecord === 'function'
      ? mods.decompressGameRecord(structuredClone(rawPayload))
      : rawPayload;

  const info = record.info || record;
  const turns: Array<{ turnNumber?: number; hash?: number | null; intents?: any[] }> = Array.isArray(record.turns)
    ? record.turns
    : [];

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

  if (playersMeta.length === 0) {
    return { status: 'unsupported', reason: 'no mapped non-redacted human players in replay' };
  }

  const numTurns = Number(info.num_turns || turns.length);
  const durationSecs = Number(info.duration || Math.round(numTurns / 10));
  const collector = new TelemetryCollector({
    gameId: task.gameId,
    randomSpawn: Boolean(info.config?.randomSpawn),
    numTurns,
    players: playersMeta
  });

  const gameStart = mods.toWireGameStartInfo({
    gameID: info.gameID,
    lobbyCreatedAt: info.lobbyCreatedAt,
    config: info.config,
    players: info.players,
    tribes: info.tribes
  });

  const engineCfg = new mods.EngineConfig(info.config, false);
  const mapFiles = await getCachedMapFiles(
    task.worktreePath,
    mods,
    info.config.gameMap,
    info.config.gameMapSize
  );
  const terrain = await mods.loadTerrainMap(mapFiles);
  const random = new mods.PseudoRandom(mods.simpleHash(gameStart.gameID));

  const humans = gameStart.players.map(
    (p: any) =>
      new mods.PlayerInfo(
        p.username,
        mods.PlayerType.Human,
        p.clientID,
        random.nextID(),
        p.isLobbyCreator ?? false,
        p.clanTag,
        p.friends ?? [],
        p.teamIndex ?? null
      )
  );
  const nations = mods.createNationsForGame(
    gameStart,
    terrain.nations,
    terrain.additionalNations,
    humans.length,
    random
  );
  const game = mods.createGame(
    humans,
    nations,
    terrain.gameMap,
    terrain.miniGameMap,
    engineCfg,
    terrain.teamGameSpawnAreas
  );

  const totalLandTiles =
    typeof terrain.gameMap?.numLandTiles === 'function' ? Number(terrain.gameMap.numLandTiles()) : 0;

  const computedHashes = new Map<number, number>();
  const lastTroopsBySmallId = new Map<number, number>();
  const lastGoldEarnedBySmallId = new Map<number, number>();
  const seenUnits = new Set<number>();
  const aliveHumans = new Set<string>(playersMeta.map(p => p.clientId));
  let fatalError: string | undefined;
  let winStats: Record<string, any> | null = null;

  const getPlayerBySmallId = (smallId: number) => {
    try {
      for (const p of game.players()) {
        if (p.smallID() === smallId) return p;
      }
    } catch {
      // ignore
    }
    return null;
  };

  const getPlayerSafe = (id: string) => {
    try {
      return game.hasPlayer(id) ? game.player(id) : null;
    } catch {
      return null;
    }
  };

  const playerBordersAliveNation = (player: any): boolean => {
    try {
      for (const other of game.players()) {
        if (other.type() === mods.PlayerType.Nation && other.isAlive()) {
          if (player.sharesBorderWith(other)) return true;
        }
      }
    } catch {
      // ignore
    }
    return false;
  };

  const playerHasActiveNavalStrike = (player: any): boolean => {
    try {
      return player.units(mods.UnitType.TransportShip, mods.UnitType.Warship).length > 0;
    } catch {
      return false;
    }
  };

  const currentMedianHumanGold = (): number => {
    const golds: number[] = [];
    for (const p of game.players()) {
      if (p.type() === mods.PlayerType.Human && p.isAlive()) {
        golds.push(toBigIntNum(p.gold()));
      }
    }
    if (golds.length === 0) return 0;
    golds.sort((a, b) => a - b);
    const mid = Math.floor(golds.length / 2);
    return golds.length % 2 === 0 ? (golds[mid - 1] + golds[mid]) / 2 : golds[mid];
  };

  const runner = new mods.GameRunner(
    game,
    new mods.Executor(
      game,
      gameStart.gameID,
      undefined,
      gameStart.tribes?.map((t: any) => t.name)
    ),
    (gu: any) => {
      if (gu && 'errMsg' in gu) {
        fatalError = `${gu.errMsg}\n${gu.stack ?? ''}`;
        return;
      }
      const tick = Number(gu?.tick ?? game.ticks());
      const updates = gu?.updates || {};

      // 1. State hashes for mandatory desync gate
      const hashUpdates = updates[mods.GameUpdateType.Hash];
      if (Array.isArray(hashUpdates)) {
        for (const hu of hashUpdates) {
          computedHashes.set(hu.tick, hu.hash);
        }
      }

      // 2. Per-tick packed player stats: [smallID, tilesOwned, gold, troops, goldEarned]
      const packed = gu?.packedPlayerUpdates;
      if (packed && packed.length >= 5) {
        for (let i = 0; i + 4 < packed.length; i += 5) {
          const smallId = packed[i];
          const tiles = packed[i + 1];
          const troops = packed[i + 3];
          const goldEarned = packed[i + 4];
          const pl = getPlayerBySmallId(smallId);
          if (!pl || pl.type() !== mods.PlayerType.Human) continue;
          const cid = pl.clientID();
          if (!cid) continue;

          const prevT = lastTroopsBySmallId.get(smallId) ?? troops;
          const prevG = lastGoldEarnedBySmallId.get(smallId) ?? goldEarned;
          lastTroopsBySmallId.set(smallId, troops);
          lastGoldEarnedBySmallId.set(smallId, goldEarned);
          collector.recordGeneration(cid, tick, Math.max(0, troops - prevT), Math.max(0, goldEarned - prevG), tiles);
        }
      }

      // 3. Donation events (troops / gold)
      const donateUpdates = updates[mods.GameUpdateType.DonateEvent];
      if (Array.isArray(donateUpdates)) {
        for (const d of donateUpdates) {
          const sender = getPlayerSafe(d.senderId);
          const recip = getPlayerSafe(d.recipientId);
          if (!sender || !recip) continue;
          const donorCid = sender.clientID();
          const recipCid = recip.clientID();
          if (!donorCid || !recipCid) continue;
          const amount = toBigIntNum(d.amount);
          if (d.donationType === 'troops') {
            const rTiles = recip.numTilesOwned();
            const rCities = computeCityLevelSum(recip, mods.UnitType.City);
            collector.recordTroopDonation({
              tick,
              donorClientId: donorCid,
              recipientClientId: recipCid,
              amount,
              recipientTroops: Number(recip.troops() || 0),
              recipientMaxTroops: computeMaxTroopsForPlayer(rTiles, rCities),
              recipientBordersNation: playerBordersAliveNation(recip),
              recipientHasNavalStrike: playerHasActiveNavalStrike(recip)
            });
          } else if (d.donationType === 'gold') {
            collector.recordGoldDonation({
              tick,
              donorClientId: donorCid,
              recipientClientId: recipCid,
              amount,
              recipientGold: toBigIntNum(recip.gold()),
              medianHumanGold: currentMedianHumanGold()
            });
          }
        }
      }

      // 4. Conquest events (nations, bots, humans)
      const conquests = updates[mods.GameUpdateType.ConquestEvent];
      if (Array.isArray(conquests)) {
        for (const c of conquests) {
          const conqueror = getPlayerSafe(c.conquerorId);
          const conquered = getPlayerSafe(c.conqueredId);
          if (!conqueror || !conquered) continue;
          const conqCid = conqueror.clientID();
          if (conqCid && conquered.type() === mods.PlayerType.Nation) {
            collector.recordNationConquest(tick, conquered.id(), conqCid);
          } else if (conqCid && conquered.type() === mods.PlayerType.Bot) {
            collector.recordBotConquest(conqCid);
          } else if (conquered.type() === mods.PlayerType.Human) {
            const vicCid = conquered.clientID();
            if (vicCid && aliveHumans.has(vicCid)) {
              aliveHumans.delete(vicCid);
              collector.recordPlayerEliminated(vicCid, tick, true);
            }
          }
        }
      }

      // 5. Betrayals
      const broke = updates[mods.GameUpdateType.BrokeAlliance];
      if (Array.isArray(broke)) {
        for (const b of broke) {
          const traitor = getPlayerBySmallId(b.traitorID);
          const cid = traitor?.clientID();
          if (cid) collector.recordBetrayal(cid);
        }
      }

      // 6. Units (built/warship/structure capture tracking)
      const unitUpdates = updates[mods.GameUpdateType.Unit];
      if (Array.isArray(unitUpdates)) {
        for (const u of unitUpdates) {
          const owner = getPlayerBySmallId(u.ownerID);
          const ownerCid = owner?.type() === mods.PlayerType.Human ? owner.clientID() : null;
          if (!seenUnits.has(u.id) && !u.markedForDeletion) {
            seenUnits.add(u.id);
            if (ownerCid) {
              if (u.unitType === mods.UnitType.Warship) {
                collector.recordWarshipBuilt(ownerCid, tick);
              } else if (
                u.unitType === mods.UnitType.City ||
                u.unitType === mods.UnitType.Port ||
                u.unitType === mods.UnitType.Factory ||
                u.unitType === mods.UnitType.MissileSilo ||
                u.unitType === mods.UnitType.SAMLauncher ||
                u.unitType === mods.UnitType.DefensePost
              ) {
                collector.recordUnitBuilt(ownerCid);
              } else if (u.unitType === mods.UnitType.TransportShip) {
                collector.recordBoatLaunch(ownerCid, tick);
              }
            }
          }
          if (u.lastOwnerID !== undefined && u.lastOwnerID !== u.ownerID) {
            const prevOwner = getPlayerBySmallId(u.lastOwnerID);
            if (
              prevOwner?.type() === mods.PlayerType.Human &&
              owner?.type() === mods.PlayerType.Nation
            ) {
              const prevCid = prevOwner.clientID();
              if (prevCid) {
                collector.recordStructureCapturedByNation(prevCid, String(u.unitType));
              }
            } else if (ownerCid && prevOwner && prevOwner.type() !== mods.PlayerType.Human) {
              collector.recordEnemyAssetDestroyed(ownerCid, 1);
            }
          }
          if (u.markedForDeletion && u.unitType === mods.UnitType.Warship && ownerCid) {
            collector.recordWarshipCombat({ clientId: ownerCid, tick, ownWarshipLost: 1 });
          }
        }
      }

      // 7. End-of-game authoritative stats snapshot
      const wins = updates[mods.GameUpdateType.Win];
      if (Array.isArray(wins) && wins.length > 0 && wins[0]?.allPlayersStats) {
        winStats = wins[0].allPlayersStats;
      }
    }
  );
  runner.init();

  const recordedHashes = new Map<number, number>();
  for (const turn of turns) {
    if (turn.hash !== null && turn.hash !== undefined) {
      recordedHashes.set(Number(turn.turnNumber), Number(turn.hash));
    }
  }

  for (let idx = 0; idx < turns.length; idx++) {
    const turn = turns[idx];
    const tick = Number(turn.turnNumber ?? idx);

    if (Array.isArray(turn?.intents)) {
      for (const intent of turn.intents) {
        if (!intent?.clientID) continue;
        const cid = String(intent.clientID);
        if (intent.type === 'mark_disconnected') {
          collector.recordDisconnect(cid, tick, Boolean(intent.isDisconnected));
        } else {
          collector.recordIntent(cid, tick);
          if (intent.type === 'boat') {
            collector.recordBoatLaunch(cid, tick);
          }
        }
      }
    }

    runner.addTurn(turn);
    if (!runner.executeNextTick()) {
      throw new Error(`OpenFront engine tick failed at turn ${tick}: ${fatalError ?? 'unknown error'}`);
    }

    // Mandatory hash desync gate against every recorded turn hash checkpoint
    const expectedHash = recordedHashes.get(tick);
    const actualHash = computedHashes.get(tick);
    if (expectedHash !== undefined && actualHash !== undefined && actualHash !== expectedHash) {
      return {
        status: 'desync',
        tick,
        expectedHash,
        actualHash
      };
    }

    // 10-tick (1s) unbordered cap & growth-curve regen-waste sampler
    if (tick % 10 === 0) {
      let humanTiles = 0;
      let aliveNations = 0;
      const snapshots: Array<{
        clientId: string;
        troops: number;
        tiles: number;
        cityLevelSum: number;
        bordersAliveNation: boolean;
        hasActiveNavalStrike: boolean;
      }> = [];

      for (const p of game.players()) {
        if (p.type() === mods.PlayerType.Nation && p.isAlive()) {
          aliveNations += 1;
        } else if (p.type() === mods.PlayerType.Human) {
          const cid = p.clientID();
          if (cid && !p.isAlive() && aliveHumans.has(cid)) {
            aliveHumans.delete(cid);
            collector.recordPlayerEliminated(cid, tick, true);
          }
          if (p.isAlive()) {
            const tiles = Number(p.numTilesOwned() || 0);
            humanTiles += tiles;
            if (cid) {
              snapshots.push({
                clientId: cid,
                troops: Number(p.troops() || 0),
                tiles,
                cityLevelSum: computeCityLevelSum(p, mods.UnitType.City),
                bordersAliveNation: playerBordersAliveNation(p),
                hasActiveNavalStrike: playerHasActiveNavalStrike(p)
              });
            }
          }
        }
      }
      const humanLandFraction = totalLandTiles > 0 ? humanTiles / totalLandTiles : 0;
      if (tick > collector.spawnPhaseEnd) {
        collector.checkGarbageTime(tick, humanLandFraction, aliveNations);
      }
      collector.sampleTick10(tick, snapshots);
    }
  }

  // Merge authoritative end-of-game stats (warship kills, raids, allied rail gold, attacks sent/recv)
  const finalStats: Record<string, any> = winStats || game.stats()?.stats?.() || {};
  const features = collector.finalize(durationSecs);
  const featByPlayerId = new Map(features.map(f => [f.player_id, f]));
  const metaByClientId = new Map(playersMeta.map(m => [m.clientId, m]));

  for (const [cid, st] of Object.entries(finalStats)) {
    const meta = metaByClientId.get(cid);
    if (!meta || !st || typeof st !== 'object') continue;
    const f = featByPlayerId.get(meta.playerId);
    if (!f) continue;

    // Backfill train/other allied rail gold if not emitted as a separate update event
    const goldArr = Array.isArray(st.gold) ? st.gold : [];
    const trainOther = toBigIntNum(goldArr[5]);
    if (trainOther > f.allied_rail_gold) f.allied_rail_gold = Math.round(trainOther);

    // Backfill nation troops killed proxy from attacks[0] - attacks[2] when combat hooks aren't emitted
    const attacksArr = Array.isArray(st.attacks) ? st.attacks : [];
    const netAttacks = Math.max(0, toBigIntNum(attacksArr[0]) - toBigIntNum(attacksArr[2]));
    if (netAttacks > f.nation_troops_killed) f.nation_troops_killed = Math.round(netAttacks);

    // Backfill peak tiles from authoritative stats if higher
    const tilesArr = Array.isArray(st.tiles) ? st.tiles : [];
    const stPeakTiles = Math.max(toBigIntNum(tilesArr[0]), toBigIntNum(st.finalTiles));
    if (stPeakTiles > f.peak_tiles) f.peak_tiles = Math.round(stPeakTiles);

    // Backfill enemy assets destroyed (units + boats + bombs) & units built
    let assetsDestroyed = 0;
    let builtUnits = 0;
    if (st.units && typeof st.units === 'object') {
      for (const arr of Object.values(st.units) as any[]) {
        if (Array.isArray(arr)) {
          builtUnits += toBigIntNum(arr[0]);
          assetsDestroyed += toBigIntNum(arr[1]) + toBigIntNum(arr[2]);
        }
      }
      const wshp = st.units.wshp;
      if (Array.isArray(wshp)) {
        const wBuilt = toBigIntNum(wshp[0]);
        const wDest = toBigIntNum(wshp[1]);
        const wLost = toBigIntNum(wshp[3]);
        if (wBuilt > f.warships_built) f.warships_built = Math.round(wBuilt);
        const trans = st.boats?.trans;
        const transDest = Array.isArray(trans) ? toBigIntNum(trans[2]) + toBigIntNum(trans[3]) : 0;
        const trade = st.boats?.trade;
        const tradeRaid = Array.isArray(trade) ? toBigIntNum(trade[2]) + toBigIntNum(trade[3]) : 0;
        if (f.warship_effectiveness === 0 && f.warships_built > 0) {
          const rawImpact = 2.0 * wDest + 1.5 * transDest + 0.5 * tradeRaid;
          if (rawImpact > 0) {
            const eff = Math.min(2.5, rawImpact / (wLost + 1));
            const effFactor = 0.5 + 0.5 * (eff / 2.5);
            f.warship_effectiveness = Math.round(rawImpact * effFactor + 0.25 * Math.min(f.warships_built, rawImpact));
          }
        }
      }
    }
    if (st.boats && typeof st.boats === 'object') {
      for (const arr of Object.values(st.boats) as any[]) {
        if (Array.isArray(arr)) assetsDestroyed += toBigIntNum(arr[2]) + toBigIntNum(arr[3]);
      }
    }
    if (st.bombs && typeof st.bombs === 'object') {
      for (const arr of Object.values(st.bombs) as any[]) {
        if (Array.isArray(arr)) assetsDestroyed += toBigIntNum(arr[1]) + toBigIntNum(arr[2]);
      }
    }
    if (assetsDestroyed > f.enemy_assets) f.enemy_assets = Math.round(assetsDestroyed);
    if (builtUnits > f.units_built) f.units_built = Math.round(builtUnits);
  }

  return {
    status: 'verified',
    gameId: task.gameId,
    spawnPhaseEnd: collector.spawnPhaseEnd,
    garbageTimeTick: collector.garbageTimeTick,
    features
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
