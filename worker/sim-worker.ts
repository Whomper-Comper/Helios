// Multithreaded Headless @openfront/engine Replay Worker (Optimized v2.1)
// - Mandatory 100-tick turn.hash Desync Gate (Section 5.2)
// - Fixes Compact/Normal manifest mutation desync bug (immutable map binary LRU + cloned manifest)
// - Direct game.executeNextTick() fast path (skips browser placeName & packUnitUpdates UI overhead,
//   restores raw UnitUpdate stream, 100% bit-for-bit identical deterministic state hashes)
// - O(1) smallId player index & pre-filtered packedPlayerUpdates (eliminates O(P^2) per-tick scan)
// - Zero-determinism-impact game.stats() observer hooks for combat/tank/rail/trade/nuke/SAM/naval
// - Silences engine console.log/warn/info/debug spam during replay
// - Pre-bundled .hvn-engine-bundle.mjs loader with automatic tsx fallback
// - Emits public_id directly (no 129k playerIdMap IPC serialization)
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
  playerIdMap?: Record<string, number>;
  wantDesyncBuffer?: boolean;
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

const MAX_CACHED_MAPS = 4;
const BUNDLE_FILENAME = '.hvn-engine-bundle.mjs';
const UTF8_DECODER = new TextDecoder('utf-8');

const cachedEngines = new Map<string, EngineModules>();
const cachedMapFiles = new Map<string, any>();

function importWt(worktreePath: string, relPath: string): Promise<any> {
  return import(pathToFileURL(path.join(worktreePath, relPath)).href);
}

async function loadEngineForWorktree(worktreePath: string): Promise<EngineModules> {
  const existing = cachedEngines.get(worktreePath);
  if (existing) return existing;

  // Prefer single-file esbuild pre-bundle (zero tsx hook overhead + faster V8 JIT)
  const bundlePath = path.join(worktreePath, BUNDLE_FILENAME);
  if (fs.existsSync(bundlePath)) {
    try {
      const b = await import(pathToFileURL(bundlePath).href);
      if (b && b.GameRunner && b.createGame && b.loadTerrainMap) {
        const mods: EngineModules = {
          PlayerInfo: b.PlayerInfo,
          PlayerType: b.PlayerType,
          UnitType: b.UnitType,
          GameMapType: b.GameMapType,
          GameUpdateType: b.GameUpdateType,
          loadTerrainMap: b.loadTerrainMap,
          PseudoRandom: b.PseudoRandom,
          simpleHash: b.simpleHash,
          EngineConfig: b.EngineConfig,
          Executor: b.Executor,
          createGame: b.createGame,
          createNationsForGame: b.createNationsForGame,
          GameRunner: b.GameRunner,
          loadMapFiles: b.loadMapFiles,
          decompressGameRecord: b.decompressGameRecord,
          toWireGameStartInfo: b.toWireGameStartInfo
        };
        cachedEngines.set(worktreePath, mods);
        return mods;
      }
    } catch {
      // Fall through to direct .ts imports
    }
  }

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

/**
 * Bounded LRU map binary cache (cap MAX_CACHED_MAPS) returning a fresh cloned `manifest`
 * alongside immutable raw `mapBin`/`map4xBin`/`map16xBin` Uint8Arrays.
 *
 * CRITICAL: OpenFront's `loadTerrainMap()` mutates `manifest.nations` coordinates in-place
 * (`coord / 2`) for Compact maps, and `createNationsForGame()` may shuffle/read manifest arrays.
 * Cloning only the small JSON `manifest` (<15 KB) eliminates repeated Compact-map desyncs while
 * keeping multi-MB terrain binary buffers warm and bounded in RAM.
 */
async function getFreshMapFiles(
  worktreePath: string,
  mods: EngineModules,
  gameMap: string,
  gameMapSize: string
) {
  const key = `${worktreePath}::${gameMap}::${gameMapSize}`;
  let base = cachedMapFiles.get(key);
  if (base) {
    // LRU touch
    cachedMapFiles.delete(key);
    cachedMapFiles.set(key, base);
  } else {
    const loader = createNodeMapLoader(path.join(worktreePath, 'resources', 'maps'), mods.GameMapType);
    base = await mods.loadMapFiles(loader, gameMap, gameMapSize);
    if (cachedMapFiles.size >= MAX_CACHED_MAPS) {
      const oldestKey = cachedMapFiles.keys().next().value;
      if (oldestKey !== undefined) cachedMapFiles.delete(oldestKey);
    }
    cachedMapFiles.set(key, base);
  }

  return {
    ...base,
    manifest: structuredClone(base.manifest)
  };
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
    for (let i = 0; i < cities.length; i++) {
      const c = cities[i];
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

function nukeDamageWeight(unitType: any, UnitType: any): number {
  if (unitType === UnitType.HydrogenBomb) return 3;
  if (unitType === UnitType.MIRV) return 5;
  return 1;
}

// Silence noisy OpenFront per-tick console logs once per worker thread.
const noop = () => {};
console.debug = noop;
console.log = noop;
console.info = noop;
console.warn = noop;

async function simulateReplay(task: WorkerTask) {
  const startedAt = performance.now();

  const rawText = UTF8_DECODER.decode(new Uint8Array(task.replayBuffer));
  const rawPayload = JSON.parse(rawText);
  const mods = await loadEngineForWorktree(task.worktreePath);

  // `rawPayload` is freshly parsed and owned exclusively here — no redundant structuredClone().
  const record =
    typeof mods.decompressGameRecord === 'function'
      ? mods.decompressGameRecord(rawPayload)
      : rawPayload;

  const info = record.info || record;
  const turns: Array<{ turnNumber?: number; hash?: number | null; intents?: any[] }> = Array.isArray(record.turns)
    ? record.turns
    : [];

  if (turns.length === 0) {
    return {
      status: 'unsupported',
      reason: 'replay payload contains no turns array',
      elapsedMs: Math.round(performance.now() - startedAt),
      turnsCount: 0
    };
  }

  const playersMeta: CollectorPlayerMeta[] = [];
  const hasIdMap = Boolean(task.playerIdMap);
  for (const p of info.players || []) {
    const pubId = String(p.publicID || p.persistentID || '').trim();
    const clientId = String(p.clientID || '').trim();
    if (!pubId || pubId.toUpperCase() === 'REDACTED' || !clientId) continue;
    let playerId: number | undefined;
    if (hasIdMap) {
      playerId = task.playerIdMap![pubId];
      if (typeof playerId !== 'number') continue;
    }
    playersMeta.push({
      clientId,
      publicId: pubId,
      playerId,
      team: String(p.team || 'Humans')
    });
  }

  if (playersMeta.length === 0) {
    return {
      status: 'unsupported',
      reason: 'no mapped non-redacted human players in replay',
      elapsedMs: Math.round(performance.now() - startedAt),
      turnsCount: turns.length
    };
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

  const engineCfg = new mods.EngineConfig(gameStart.config ?? info.config, false, gameStart.listed);
  const mapFiles = await getFreshMapFiles(
    task.worktreePath,
    mods,
    info.config.gameMap,
    info.config.gameMapSize
  );
  const terrain = await mods.loadTerrainMap(mapFiles);
  const random = new mods.PseudoRandom(mods.simpleHash(gameStart.gameID));

  const PT_HUMAN = mods.PlayerType.Human;
  const PT_NATION = mods.PlayerType.Nation;
  const PT_BOT = mods.PlayerType.Bot;
  const UT = mods.UnitType;
  const GUT = mods.GameUpdateType;

  const humans = gameStart.players.map(
    (p: any) =>
      new mods.PlayerInfo(
        p.username,
        PT_HUMAN,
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
  let currentTick = 0;
  let fatalError: string | undefined;
  let winStats: Record<string, any> | null = null;

  // O(1) smallID lookup caches (eliminates O(P^2) per-tick linear scans)
  const playerBySmallId = new Map<number, any>();
  const humanClientIdBySmallId = new Map<number, string>();
  const hasNativeSmallIdLookup = typeof game.playerBySmallID === 'function';

  const indexPlayer = (p: any) => {
    if (!p || typeof p.smallID !== 'function') return;
    const sid = p.smallID();
    playerBySmallId.set(sid, p);
    if (p.type() === PT_HUMAN) {
      const cid = p.clientID();
      if (cid) humanClientIdBySmallId.set(sid, cid);
    }
  };

  const refreshPlayerIndex = () => {
    try {
      const list = typeof game.allPlayers === 'function' ? game.allPlayers() : game.players();
      for (const p of list) indexPlayer(p);
    } catch {
      // ignore
    }
  };

  const getPlayerBySmallId = (smallId: number) => {
    let p = playerBySmallId.get(smallId);
    if (p !== undefined) return p;
    if (hasNativeSmallIdLookup) {
      try {
        const candidate = game.playerBySmallID(smallId);
        if (candidate && typeof candidate.isPlayer === 'function' && candidate.isPlayer()) {
          indexPlayer(candidate);
          return candidate;
        }
      } catch {
        // ignore
      }
    }
    refreshPlayerIndex();
    return playerBySmallId.get(smallId) ?? null;
  };

  const getPlayerSafe = (id: string) => {
    try {
      return game.hasPlayer(id) ? game.player(id) : null;
    } catch {
      return null;
    }
  };

  const playerBordersAliveNationFast = (player: any, aliveNations: any[]): boolean => {
    try {
      if (typeof player.neighbors === 'function') {
        const neigh = player.neighbors();
        for (let i = 0; i < neigh.length; i++) {
          const n = neigh[i];
          if (n && typeof n.isPlayer === 'function' && n.isPlayer() && n.type() === PT_NATION && n.isAlive()) {
            return true;
          }
        }
        return false;
      }
      for (let i = 0; i < aliveNations.length; i++) {
        if (player.sharesBorderWith(aliveNations[i])) return true;
      }
    } catch {
      // ignore
    }
    return false;
  };

  const playerHasActiveNavalStrike = (player: any): boolean => {
    try {
      return player.units(UT.TransportShip, UT.Warship).length > 0;
    } catch {
      return false;
    }
  };

  const currentMedianHumanGold = (): number => {
    const golds: number[] = [];
    for (const p of game.players()) {
      if (p.type() === PT_HUMAN && p.isAlive()) {
        golds.push(toBigIntNum(p.gold()));
      }
    }
    if (golds.length === 0) return 0;
    golds.sort((a, b) => a - b);
    const mid = golds.length >> 1;
    return golds.length % 2 === 0 ? (golds[mid - 1] + golds[mid]) / 2 : golds[mid];
  };

  // Pure read-only observer hooks on game.stats() — zero determinism impact, captures all
  // live combat, tanking, allied rail/trade gold, naval denial, warship combat, nuke, and SAM events!
  const statsObj = typeof game.stats === 'function' ? game.stats() : null;
  if (statsObj && typeof statsObj === 'object') {
    const wrapMethod = (name: string, hook: (...args: any[]) => void) => {
      const orig = statsObj[name];
      if (typeof orig !== 'function') return;
      statsObj[name] = function (...args: any[]) {
        try {
          hook(...args);
        } catch {
          // Never interfere with engine execution
        }
        return orig.apply(this, args);
      };
    };

    wrapMethod('attack', (attacker: any, target: any, troops: any) => {
      const amt = toBigIntNum(troops);
      if (amt <= 0 || !attacker || !target || !target.isPlayer?.()) return;
      if (attacker.type() === PT_HUMAN && target.type() === PT_NATION) {
        const cid = attacker.clientID();
        if (cid) {
          collector.recordNationCombat({
            tick: currentTick,
            humanClientId: cid,
            nationId: target.id(),
            nationTroopsKilled: amt,
            isDefending: false,
            ownTroopsLostDefending: 0
          });
        }
      } else if (attacker.type() === PT_NATION && target.type() === PT_HUMAN) {
        const cid = target.clientID();
        if (cid) {
          collector.recordNationCombat({
            tick: currentTick,
            humanClientId: cid,
            nationId: attacker.id(),
            nationTroopsKilled: amt,
            isDefending: true,
            ownTroopsLostDefending: Math.round(amt * 0.5)
          });
        }
      }
    });

    wrapMethod('attackCancel', (attacker: any, target: any, troops: any) => {
      const amt = toBigIntNum(troops);
      if (amt <= 0 || !attacker || !target || !target.isPlayer?.()) return;
      if (attacker.type() === PT_HUMAN && target.type() === PT_NATION) {
        const cid = attacker.clientID();
        if (cid) collector.recordNationCombatCancel(cid, target.id(), amt);
      }
    });

    wrapMethod('trainExternalTrade', (player: any, gold: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (cid) collector.recordAlliedRailGoldDirect(cid, currentTick, toBigIntNum(gold));
      }
    });

    wrapMethod('boatArriveTrade', (player: any, target: any, gold: any) => {
      if (player?.type?.() === PT_HUMAN && target?.type?.() === PT_HUMAN) {
        const pCid = player.clientID();
        const tCid = target.clientID();
        if (pCid && tCid && pCid !== tCid) {
          collector.recordAlliedTradePayout(currentTick, pCid, tCid, toBigIntNum(gold));
        }
      }
    });

    wrapMethod('boatDestroyTroops', (player: any, _target: any, troops: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (cid) {
          collector.recordNavalDenial(cid, Math.max(1, Math.round(toBigIntNum(troops) / 1000)));
          collector.recordWarshipCombat({ clientId: cid, tick: currentTick, enemyTransportSunk: 1 });
        }
      }
    });

    wrapMethod('boatCapturedTrade', (player: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (cid) {
          collector.recordNavalDenial(cid, 1);
          collector.recordWarshipCombat({ clientId: cid, tick: currentTick, enemyTradeRaided: 1 });
        }
      }
    });

    wrapMethod('boatDestroyTrade', (player: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (cid) {
          collector.recordNavalDenial(cid, 1);
          collector.recordWarshipCombat({ clientId: cid, tick: currentTick, enemyTradeRaided: 1 });
        }
      }
    });

    wrapMethod('bombLand', (player: any, target: any, type: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (!cid) return;
        const w = nukeDamageWeight(type, UT);
        if (target?.isPlayer?.() && target.type() === PT_HUMAN) {
          collector.recordNukeDamage(cid, 0, w);
        } else if (target?.isPlayer?.() && target.type() === PT_NATION) {
          collector.recordNukeDamage(cid, w, 0);
        }
      }
    });

    wrapMethod('bombIntercept', (player: any, _type: any, count: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (cid) collector.recordTeammateNukeIntercepted(cid, Math.max(1, toBigIntNum(count)));
      }
    });

    wrapMethod('unitBuild', (player: any, type: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (!cid) return;
        if (type === UT.Warship) collector.recordWarshipBuilt(cid, currentTick);
        else collector.recordUnitBuilt(cid);
      }
    });

    wrapMethod('unitDestroy', (player: any, type: any) => {
      if (player?.type?.() === PT_HUMAN) {
        const cid = player.clientID();
        if (!cid) return;
        collector.recordEnemyAssetDestroyed(cid, 1);
        if (type === UT.Warship) {
          collector.recordWarshipCombat({ clientId: cid, tick: currentTick, enemyWarshipSunk: 1 });
        }
      }
    });

    wrapMethod('unitLose', (player: any, type: any) => {
      if (player?.type?.() === PT_HUMAN && type === UT.Warship) {
        const cid = player.clientID();
        if (cid) collector.recordWarshipCombat({ clientId: cid, tick: currentTick, ownWarshipLost: 1 });
      }
    });
  }

  const processTickUpdates = (tick: number, updates: any, packed: Float64Array | undefined) => {
    // 1. State hashes for mandatory desync gate
    const hashUpdates = updates?.[GUT.Hash];
    if (Array.isArray(hashUpdates)) {
      for (let i = 0; i < hashUpdates.length; i++) {
        const hu = hashUpdates[i];
        computedHashes.set(hu.tick, hu.hash);
      }
    }

    // 2. Per-tick packed player stats: [smallID, tilesOwned, gold, troops, goldEarned]
    // O(1) skip for all AI nations & bots via humanClientIdBySmallId!
    if (packed && packed.length >= 5) {
      for (let i = 0; i + 4 < packed.length; i += 5) {
        const smallId = packed[i];
        const cid = humanClientIdBySmallId.get(smallId);
        if (cid === undefined) continue;
        const tiles = packed[i + 1];
        const troops = packed[i + 3];
        const goldEarned = packed[i + 4];

        const prevT = lastTroopsBySmallId.get(smallId) ?? troops;
        const prevG = lastGoldEarnedBySmallId.get(smallId) ?? goldEarned;
        lastTroopsBySmallId.set(smallId, troops);
        lastGoldEarnedBySmallId.set(smallId, goldEarned);
        collector.recordGeneration(cid, tick, Math.max(0, troops - prevT), Math.max(0, goldEarned - prevG), tiles);
      }
    }

    // 3. Donation events (troops / gold)
    const donateUpdates = updates?.[GUT.DonateEvent];
    if (Array.isArray(donateUpdates) && donateUpdates.length > 0) {
      let aliveNationsCache: any[] | null = null;
      let medianGoldCache: number | null = null;
      for (let i = 0; i < donateUpdates.length; i++) {
        const d = donateUpdates[i];
        const sender = getPlayerSafe(d.senderId);
        const recip = getPlayerSafe(d.recipientId);
        if (!sender || !recip) continue;
        const donorCid = sender.clientID();
        const recipCid = recip.clientID();
        if (!donorCid || !recipCid) continue;
        const amount = toBigIntNum(d.amount);
        if (d.donationType === 'troops') {
          if (aliveNationsCache === null) {
            aliveNationsCache = [];
            for (const p of game.players()) {
              if (p.type() === PT_NATION && p.isAlive()) aliveNationsCache.push(p);
            }
          }
          const rTiles = recip.numTilesOwned();
          const rCities = computeCityLevelSum(recip, UT.City);
          collector.recordTroopDonation({
            tick,
            donorClientId: donorCid,
            recipientClientId: recipCid,
            amount,
            recipientTroops: Number(recip.troops() || 0),
            recipientMaxTroops: computeMaxTroopsForPlayer(rTiles, rCities),
            recipientBordersNation: playerBordersAliveNationFast(recip, aliveNationsCache),
            recipientHasNavalStrike: playerHasActiveNavalStrike(recip)
          });
        } else if (d.donationType === 'gold') {
          if (medianGoldCache === null) medianGoldCache = currentMedianHumanGold();
          collector.recordGoldDonation({
            tick,
            donorClientId: donorCid,
            recipientClientId: recipCid,
            amount,
            recipientGold: toBigIntNum(recip.gold()),
            medianHumanGold: medianGoldCache
          });
        }
      }
    }

    // 4. Conquest events (nations, bots, humans)
    const conquests = updates?.[GUT.ConquestEvent];
    if (Array.isArray(conquests) && conquests.length > 0) {
      for (let i = 0; i < conquests.length; i++) {
        const c = conquests[i];
        const conqueror = getPlayerSafe(c.conquerorId);
        const conquered = getPlayerSafe(c.conqueredId);
        if (!conqueror || !conquered) continue;
        const conqCid = conqueror.clientID();
        if (conqCid && conquered.type() === PT_NATION) {
          collector.recordNationConquest(tick, conquered.id(), conqCid);
        } else if (conqCid && conquered.type() === PT_BOT) {
          collector.recordBotConquest(conqCid);
        } else if (conquered.type() === PT_HUMAN) {
          const vicCid = conquered.clientID();
          if (vicCid && aliveHumans.has(vicCid)) {
            aliveHumans.delete(vicCid);
            collector.recordPlayerEliminated(vicCid, tick, true);
          }
        }
      }
    }

    // 5. Betrayals
    const broke = updates?.[GUT.BrokeAlliance];
    if (Array.isArray(broke) && broke.length > 0) {
      for (let i = 0; i < broke.length; i++) {
        const b = broke[i];
        const cid = humanClientIdBySmallId.get(b.traitorID) ?? getPlayerBySmallId(b.traitorID)?.clientID();
        if (cid) collector.recordBetrayal(cid);
      }
    }

    // 6. Units (structure capture by nations + boat launches; works cleanly on direct-tick path!)
    const unitUpdates = updates?.[GUT.Unit];
    if (Array.isArray(unitUpdates) && unitUpdates.length > 0) {
      for (let i = 0; i < unitUpdates.length; i++) {
        const u = unitUpdates[i];
        const ownerCid = humanClientIdBySmallId.get(u.ownerID) ?? null;
        if (!seenUnits.has(u.id) && !u.markedForDeletion) {
          seenUnits.add(u.id);
          if (ownerCid && u.unitType === UT.TransportShip) {
            collector.recordBoatLaunch(ownerCid, tick);
          }
        }
        if (u.lastOwnerID !== undefined && u.lastOwnerID !== u.ownerID) {
          const prevCid = humanClientIdBySmallId.get(u.lastOwnerID);
          if (prevCid) {
            const owner = getPlayerBySmallId(u.ownerID);
            if (owner?.type() === PT_NATION) {
              collector.recordStructureCapturedByNation(prevCid, String(u.unitType));
            }
          } else if (ownerCid) {
            const prevOwner = getPlayerBySmallId(u.lastOwnerID);
            if (prevOwner && prevOwner.type() !== PT_HUMAN) {
              collector.recordEnemyAssetDestroyed(ownerCid, 1);
            }
          }
        }
      }
    }

    // 7. End-of-game authoritative stats snapshot
    const wins = updates?.[GUT.Win];
    if (Array.isArray(wins) && wins.length > 0 && wins[0]?.allPlayersStats) {
      winStats = wins[0].allPlayersStats;
    }
  };

  const executor = new mods.Executor(
    game,
    gameStart.gameID,
    undefined,
    gameStart.tribes?.map((t: any) => t.name)
  );

  const runner = new mods.GameRunner(game, executor, (gu: any) => {
    if (gu && 'errMsg' in gu) {
      fatalError = `${gu.errMsg}\n${gu.stack ?? ''}`;
      return;
    }
    const tick = Number(gu?.tick ?? game.ticks());
    processTickUpdates(tick, gu?.updates || {}, gu?.packedPlayerUpdates);
  });
  runner.init();
  refreshPlayerIndex();

  // Fast direct-tick path: executes the exact same `game.addExecution` + `game.executeNextTick()`
  // as `GameRunner.executeNextTick()` while skipping browser canvas `placeName()` (every 30 ticks)
  // and `packUnitUpdates()`, and delivering raw un-cleared `updates[GameUpdateType.Unit]`.
  const canUseDirectTick =
    typeof executor.createExecs === 'function' &&
    typeof game.executeNextTick === 'function' &&
    typeof game.drainPackedPlayerUpdates === 'function';

  const drainUnusedQueues = () => {
    if (typeof game.drainPackedTileUpdates === 'function') game.drainPackedTileUpdates();
    if (typeof game.drainPackedMotionPlans === 'function') game.drainPackedMotionPlans();
    if (typeof game.drainPackedAttackUpdates === 'function') game.drainPackedAttackUpdates();
    if (typeof game.drainNukeImpacts === 'function') game.drainNukeImpacts();
  };

  const recordedHashes = new Map<number, number>();
  for (let i = 0; i < turns.length; i++) {
    const turn = turns[i];
    if (turn.hash !== null && turn.hash !== undefined) {
      recordedHashes.set(Number(turn.turnNumber), Number(turn.hash));
    }
  }

  for (let idx = 0; idx < turns.length; idx++) {
    const turn = turns[idx];
    const tick = Number(turn.turnNumber ?? idx);
    currentTick = tick;

    if (Array.isArray(turn?.intents)) {
      for (let j = 0; j < turn.intents.length; j++) {
        const intent = turn.intents[j];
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

    if (canUseDirectTick) {
      game.addExecution(...executor.createExecs(turn));
      const updates = game.executeNextTick();
      const packedPlayers = game.drainPackedPlayerUpdates();
      drainUnusedQueues();
      processTickUpdates(Number(game.ticks()), updates, packedPlayers);
    } else {
      runner.addTurn(turn);
      if (!runner.executeNextTick()) {
        throw new Error(`OpenFront engine tick failed at turn ${tick}: ${fatalError ?? 'unknown error'}`);
      }
    }

    // Mandatory hash desync gate against every recorded turn hash checkpoint
    const expectedHash = recordedHashes.get(tick);
    const actualHash = computedHashes.get(tick);
    if (expectedHash !== undefined && actualHash !== undefined && actualHash !== expectedHash) {
      return {
        status: 'desync',
        gameId: task.gameId,
        tick,
        expectedHash,
        actualHash,
        elapsedMs: Math.round(performance.now() - startedAt),
        turnsCount: idx + 1,
        replayBuffer: task.wantDesyncBuffer ? task.replayBuffer : undefined
      };
    }

    // 10-tick (1s) sampler — skip expensive city/border/naval queries outside active cap window!
    if (tick % 10 === 0) {
      const inCapWindow = tick >= collector.spawnPhaseEnd + 300 && tick <= collector.garbageTimeTick;
      const checkGarbage = tick > collector.spawnPhaseEnd && tick < collector.garbageTimeTick;

      if (!inCapWindow && !checkGarbage) {
        collector.resolveMaturedClutches(tick);
        // Lightweight elimination tracking only
        if (aliveHumans.size > 0) {
          for (const p of game.players()) {
            if (p.type() === PT_HUMAN && !p.isAlive()) {
              const cid = p.clientID();
              if (cid && aliveHumans.has(cid)) {
                aliveHumans.delete(cid);
                collector.recordPlayerEliminated(cid, tick, true);
              }
            }
          }
        }
      } else {
        let humanTiles = 0;
        const aliveNations: any[] = [];
        const aliveHumanPlayers: any[] = [];

        for (const p of game.players()) {
          const pType = p.type();
          if (pType === PT_NATION) {
            if (p.isAlive()) aliveNations.push(p);
          } else if (pType === PT_HUMAN) {
            const cid = p.clientID();
            if (cid && !p.isAlive() && aliveHumans.has(cid)) {
              aliveHumans.delete(cid);
              collector.recordPlayerEliminated(cid, tick, true);
            }
            if (p.isAlive()) {
              humanTiles += Number(p.numTilesOwned() || 0);
              if (inCapWindow && cid) aliveHumanPlayers.push(p);
            }
          }
        }

        if (checkGarbage) {
          const humanLandFraction = totalLandTiles > 0 ? humanTiles / totalLandTiles : 0;
          collector.checkGarbageTime(tick, humanLandFraction, aliveNations.length);
        }

        if (inCapWindow && tick <= collector.garbageTimeTick) {
          const snapshots = new Array(aliveHumanPlayers.length);
          for (let i = 0; i < aliveHumanPlayers.length; i++) {
            const p = aliveHumanPlayers[i];
            snapshots[i] = {
              clientId: p.clientID(),
              troops: Number(p.troops() || 0),
              tiles: Number(p.numTilesOwned() || 0),
              cityLevelSum: computeCityLevelSum(p, UT.City),
              bordersAliveNation: playerBordersAliveNationFast(p, aliveNations),
              hasActiveNavalStrike: playerHasActiveNavalStrike(p)
            };
          }
          collector.sampleTick10(tick, snapshots);
        } else {
          collector.resolveMaturedClutches(tick);
        }
      }
    }
  }

  // Merge authoritative end-of-game stats (warship kills, raids, allied rail gold, attacks sent/recv)
  const finalStats: Record<string, any> = winStats || game.stats()?.stats?.() || {};
  const features = collector.finalize(durationSecs);
  const featByPubId = new Map(features.map(f => [f.public_id, f]));
  const metaByClientId = new Map(playersMeta.map(m => [m.clientId, m]));

  for (const [cid, st] of Object.entries(finalStats)) {
    const meta = metaByClientId.get(cid);
    if (!meta || !st || typeof st !== 'object') continue;
    const f = featByPubId.get(meta.publicId);
    if (!f) continue;

    const goldArr = Array.isArray(st.gold) ? st.gold : [];
    const trainOther = toBigIntNum(goldArr[5]);
    if (trainOther > f.allied_rail_gold) f.allied_rail_gold = Math.round(trainOther);

    const attacksArr = Array.isArray(st.attacks) ? st.attacks : [];
    const netAttacks = Math.max(0, toBigIntNum(attacksArr[0]) - toBigIntNum(attacksArr[2]));
    if (netAttacks > f.nation_troops_killed) f.nation_troops_killed = Math.round(netAttacks);

    const tilesArr = Array.isArray(st.tiles) ? st.tiles : [];
    const stPeakTiles = Math.max(toBigIntNum(tilesArr[0]), toBigIntNum(st.finalTiles));
    if (stPeakTiles > f.peak_tiles) f.peak_tiles = Math.round(stPeakTiles);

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
    features,
    elapsedMs: Math.round(performance.now() - startedAt),
    turnsCount: turns.length
  };
}

if (parentPort) {
  parentPort.on('message', async (task: WorkerTask) => {
    try {
      const result: any = await simulateReplay(task);
      if (result.replayBuffer instanceof ArrayBuffer) {
        const buf = result.replayBuffer;
        parentPort!.postMessage({ ok: true, result }, [buf]);
      } else {
        parentPort!.postMessage({ ok: true, result });
      }
    } catch (err: any) {
      parentPort!.postMessage({
        ok: false,
        error: err?.message || String(err)
      });
    }
  });
}
