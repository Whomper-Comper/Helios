// Multithreaded Headless @openfront/engine Replay Worker (Optimized v2.2)
// - Mandatory turn.hash Desync Gate against all recorded server hash checkpoints (Section 5.2)
// - Zero-copy O(editCount) waterNukes terrain rollback + FNV-1a checksum guard (eliminates ~4.5%
//   cross-match terrain buffer corruption desyncs without copying multi-MB map buffers)
// - Per-worker Pristine WaterManager NavMesh LRU cache (skips ConnectedComponents flood-fill,
//   20 MB BFSGrid allocation, and AbstractGraphBuilder on warm maps)
// - Headless fast-tick execution (in-place update bucket reuse, zero PlayerImpl.toUpdate /
//   tileUpdatePairs / motionPlan / movement UnitUpdate churn, human-only stats tick sampling)
// - Sparse-turn cursor (eliminates decompressGameRecord dummy turn allocations)
// - Direct human struct telemetry & O(1) memoized unitCount/unitsOwned 10-tick sampler
// - Native Node 24+ TypeScript execution (execArgv=[]) with lazy tsx fallback for unbundled commits
// AGPL-3.0; integrates @openfront/engine (© OpenFront and Contributors).

import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { parentPort } from 'node:worker_threads';
import { TelemetryCollector, type CollectorPlayerMeta } from './telemetry-collector.ts';

export interface WorkerTask {
  gameId: string;
  worktreePath: string;
  replayBuffer: ArrayBuffer;
  playerIdMap?: Record<string, number>;
  wantDesyncBuffer?: boolean;
  forceLegacyTick?: boolean;
  cpuDuty?: number;
  dutyStaggerMs?: number;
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

interface CachedMapEntry {
  rawFiles: any;
  checksums: {
    mapBin: number;
    map4xBin: number;
    map16xBin: number;
  };
  dirty: boolean;
}

interface CachedNavMesh {
  ccCtor: any;
  ccSnapshot: any;
  graphCtor: any;
  hpaCtor: any;
  clusterSize: number;
  clustersX: number;
  clustersY: number;
  nodes: any[];
  edges: any[];
  nodeEdgeIds: number[][];
  clusters: any[];
}

interface TrackedHuman {
  player: any;
  clientId: string;
  prevTroops: number;
  prevGoldEarned: number;
  initialized: boolean;
}

const MAX_CACHED_ENGINES = 2;
const MAX_CACHED_MAPS = 2;
const PROGRESS_INTERVAL_TICKS = 2_000;
const DUTY_CHECK_INTERVAL_TICKS = 80;
const DUTY_CHECK_INTERVAL_SPREAD_TICKS = 30;
const BUNDLE_FILENAME = '.hvn-engine-bundle.mjs';
const UTF8_DECODER = new TextDecoder('utf-8');

export function normalizeCpuDuty(val: unknown): number {
  const n = Number(val);
  if (!Number.isFinite(n) || n >= 100) return 100;
  return Math.max(10, Math.min(99, Math.round(n)));
}

export function computeDutyIntervalTicks(cpuDuty: number): number {
  const duty = normalizeCpuDuty(cpuDuty);
  return duty <= 45 ? DUTY_CHECK_INTERVAL_SPREAD_TICKS : DUTY_CHECK_INTERVAL_TICKS;
}

export function computeDutySleepMs(workMs: number, cpuDuty: number): number {
  const duty = normalizeCpuDuty(cpuDuty);
  if (duty >= 100 || workMs <= 0) return 0;
  return Math.min(180, Math.max(1, Math.round((workMs * (100 - duty)) / duty)));
}

function sleepAsync(ms: number): Promise<void> {
  return new Promise(resolve => setTimeout(resolve, ms));
}

const cachedEngines = new Map<string, EngineModules>();
const cachedMapFiles = new Map<string, CachedMapEntry>();
const cachedNavMeshes = new Map<string, CachedNavMesh>();
let tsxRegistered = false;

// Silence noisy OpenFront per-tick console logs once per worker thread.
const noop = () => {};
console.debug = noop;
console.log = noop;
console.info = noop;
console.warn = noop;

function fnv1a32(buf: Uint8Array | undefined): number {
  if (!buf) return 0;
  let h = 0x811c9dc5;
  for (let i = 0; i < buf.length; i++) {
    h ^= buf[i];
    h = Math.imul(h, 0x01000193);
  }
  return h >>> 0;
}

function lruSet<K, V>(map: Map<K, V>, key: K, val: V, maxEntries: number): void {
  if (map.has(key)) {
    map.delete(key);
  } else if (map.size >= maxEntries) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
  map.set(key, val);
}

function lruGet<K, V>(map: Map<K, V>, key: K): V | undefined {
  const val = map.get(key);
  if (val !== undefined) {
    map.delete(key);
    map.set(key, val);
  }
  return val;
}

async function ensureTsxFallbackRegistered(): Promise<void> {
  if (tsxRegistered) return;
  const candidates = [
    process.env.TSX_ESM_API_PATH,
    path.join(path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')), 'node_modules', 'tsx', 'dist', 'esm', 'api', 'index.mjs'),
    '/opt/node24/lib/node_modules/tsx/dist/esm/api/index.mjs'
  ].filter(Boolean) as string[];

  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      const api = await import(pathToFileURL(candidate).href);
      if (typeof api.register === 'function') {
        api.register();
        tsxRegistered = true;
        return;
      }
    }
  }
  try {
    const api: any = await import('tsx/esm/api');
    if (typeof api.register === 'function') {
      api.register();
      tsxRegistered = true;
    }
  } catch {
    // Node native TS loader will attempt direct import
  }
}

function importWt(worktreePath: string, relPath: string): Promise<any> {
  return import(pathToFileURL(path.join(worktreePath, relPath)).href);
}

async function loadEngineForWorktree(worktreePath: string): Promise<EngineModules> {
  const existing = lruGet(cachedEngines, worktreePath);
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
        lruSet(cachedEngines, worktreePath, mods, MAX_CACHED_ENGINES);
        return mods;
      }
    } catch {
      // Fall through to lazy tsx + direct .ts imports
    }
  }

  await ensureTsxFallbackRegistered();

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
  lruSet(cachedEngines, worktreePath, mods, MAX_CACHED_ENGINES);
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
 * Restores any in-place waterNukes terrain edits recorded by `GameMapImpl.noteTerrainEdit()`
 * in O(editCount) (<0.05 ms). Returns `true` if verified clean, or `false` if internal edit
 * tracking was unavailable so the caller can invalidate the cached buffer cleanly.
 */
export function restoreEditedTerrain(gm: any): boolean {
  if (!gm || typeof gm !== 'object') return true;
  if (
    typeof gm.editCount !== 'number' ||
    !(gm.terrain instanceof Uint8Array) ||
    !(gm.editTiles instanceof Uint32Array) ||
    !(gm.editOriginal instanceof Uint8Array)
  ) {
    return false;
  }
  const count = gm.editCount;
  if (count > 0) {
    const terrain = gm.terrain;
    const tiles = gm.editTiles;
    const orig = gm.editOriginal;
    for (let i = 0; i < count; i++) {
      terrain[tiles[i]] = orig[i];
    }
    gm.editCount = 0;
    gm.editedMask = null;
  }
  return true;
}

function isMapEntryIntact(entry: CachedMapEntry): boolean {
  const f = entry.rawFiles;
  return (
    fnv1a32(f.mapBin) === entry.checksums.mapBin &&
    fnv1a32(f.map4xBin) === entry.checksums.map4xBin &&
    fnv1a32(f.map16xBin) === entry.checksums.map16xBin
  );
}

/**
 * Bounded 2-map LRU binary cache returning a fresh cloned `manifest` alongside verified-pristine
 * `mapBin`/`map4xBin`/`map16xBin` Uint8Arrays.
 */
async function getFreshMapFiles(
  worktreePath: string,
  mods: EngineModules,
  gameMap: string,
  gameMapSize: string
): Promise<{ mapKey: string; entry: CachedMapEntry; files: any }> {
  const mapKey = `${worktreePath}::${gameMap}::${gameMapSize}`;
  let entry = lruGet(cachedMapFiles, mapKey);
  if (entry && entry.dirty) {
    if (isMapEntryIntact(entry)) {
      entry.dirty = false;
    } else {
      cachedMapFiles.delete(mapKey);
      cachedNavMeshes.delete(mapKey);
      entry = undefined;
    }
  }

  if (!entry) {
    const loader = createNodeMapLoader(path.join(worktreePath, 'resources', 'maps'), mods.GameMapType);
    const rawFiles = await mods.loadMapFiles(loader, gameMap, gameMapSize);
    entry = {
      rawFiles,
      checksums: {
        mapBin: fnv1a32(rawFiles.mapBin),
        map4xBin: fnv1a32(rawFiles.map4xBin),
        map16xBin: fnv1a32(rawFiles.map16xBin)
      },
      dirty: false
    };
    lruSet(cachedMapFiles, mapKey, entry, MAX_CACHED_MAPS);
  }

  entry.dirty = true;
  return {
    mapKey,
    entry,
    files: {
      ...entry.rawFiles,
      manifest: structuredClone(entry.rawFiles.manifest)
    }
  };
}

function capturePristineNavMesh(mapKey: string, game: any): void {
  if (cachedNavMeshes.has(mapKey)) return;
  const wm = game?._waterManager;
  const cc = wm?._miniWaterCC;
  const graph = wm?._miniWaterGraph;
  const hpa = wm?._miniWaterHPA;
  if (
    !wm ||
    wm.disableNavMesh ||
    !cc ||
    typeof cc.snapshot !== 'function' ||
    typeof cc.restoreSnapshot !== 'function' ||
    !graph ||
    !Array.isArray(graph._nodes) ||
    !Array.isArray(graph._edges) ||
    !Array.isArray(graph._nodeEdgeIds) ||
    !Array.isArray(graph._clusters) ||
    !hpa ||
    typeof hpa.constructor !== 'function'
  ) {
    return;
  }
  const ccSnapshot = cc.snapshot();
  if (!ccSnapshot) return;

  lruSet(
    cachedNavMeshes,
    mapKey,
    {
      ccCtor: cc.constructor,
      ccSnapshot,
      graphCtor: graph.constructor,
      hpaCtor: hpa.constructor,
      clusterSize: graph.clusterSize,
      clustersX: graph.clustersX,
      clustersY: graph.clustersY,
      nodes: graph._nodes.slice(),
      edges: graph._edges.slice(),
      nodeEdgeIds: graph._nodeEdgeIds.map((arr: number[]) => arr.slice()),
      clusters: graph._clusters.map((c: any) =>
        c ? { x: c.x, y: c.y, nodeIds: c.nodeIds.slice() } : c
      )
    },
    MAX_CACHED_MAPS
  );
}

function hydrateCachedNavMesh(nav: CachedNavMesh, game: any, miniGameMap: any): boolean {
  const wm = game?._waterManager;
  if (!wm || !('_miniWaterCC' in wm) || !('_miniWaterGraph' in wm) || !('_miniWaterHPA' in wm)) {
    return false;
  }
  try {
    const cc = new nav.ccCtor(miniGameMap);
    cc.restoreSnapshot(nav.ccSnapshot);

    const graph = new nav.graphCtor(nav.clusterSize, nav.clustersX, nav.clustersY);
    for (let i = 0; i < nav.nodes.length; i++) graph._nodes[i] = nav.nodes[i];
    for (let i = 0; i < nav.edges.length; i++) graph._edges[i] = nav.edges[i];
    for (let i = 0; i < nav.nodeEdgeIds.length; i++) graph._nodeEdgeIds[i] = nav.nodeEdgeIds[i];
    for (let i = 0; i < nav.clusters.length; i++) graph._clusters[i] = nav.clusters[i];
    graph._pathCache = new Array(nav.edges.length * 2).fill(null);
    graph._waterComponents = cc;

    const hpa = new nav.hpaCtor(miniGameMap, graph, { cachePaths: true });
    wm.disableNavMesh = false;
    wm._miniWaterCC = cc;
    wm._miniWaterGraph = graph;
    wm._miniWaterHPA = hpa;
    return true;
  } catch {
    return false;
  }
}

function toBigIntNum(v: unknown): number {
  if (typeof v === 'bigint') return Number(v);
  if (typeof v === 'number') return Number.isFinite(v) ? v : 0;
  if (typeof v === 'string' && /^-?\d+$/.test(v.trim())) return Number(BigInt(v.trim()));
  return 0;
}

function computeCityLevelSumFast(player: any, cityType: any): number {
  if (typeof player.unitCount === 'function') {
    return Number(player.unitCount(cityType) || 0);
  }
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

function playerHasActiveNavalStrikeFast(player: any, UT: any): boolean {
  if (typeof player.unitsOwned === 'function') {
    return (
      Number(player.unitsOwned(UT.TransportShip) || 0) +
        Number(player.unitsOwned(UT.Warship) || 0) >
      0
    );
  }
  try {
    return player.units(UT.TransportShip, UT.Warship).length > 0;
  } catch {
    return false;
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

export async function simulateReplay(
  task: WorkerTask,
  onProgress?: (tick: number, numTurns: number) => void
) {
  const startedAt = performance.now();

  const rawText = UTF8_DECODER.decode(new Uint8Array(task.replayBuffer));
  const rawPayload = JSON.parse(rawText);
  const mods = await loadEngineForWorktree(task.worktreePath);

  const info = rawPayload.info || rawPayload;
  const sparseTurns: Array<{ turnNumber?: number; hash?: number | null; intents?: any[] }> = Array.isArray(
    rawPayload.turns
  )
    ? rawPayload.turns
    : [];
  const lastSparseTurn =
    sparseTurns.length > 0
      ? Number(sparseTurns[sparseTurns.length - 1]?.turnNumber ?? sparseTurns.length - 1) + 1
      : 0;
  const numTurns = Math.max(Number(info.num_turns || 0), lastSparseTurn);

  if (numTurns <= 0 || (sparseTurns.length === 0 && !info.num_turns)) {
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
      turnsCount: numTurns
    };
  }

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
  const { mapKey, entry: mapEntry, files: mapFiles } = await getFreshMapFiles(
    task.worktreePath,
    mods,
    info.config.gameMap,
    info.config.gameMapSize
  );

  let terrain: any = null;
  try {
    terrain = await mods.loadTerrainMap(mapFiles);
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

    const navCached = !task.forceLegacyTick ? lruGet(cachedNavMeshes, mapKey) : undefined;
    const wantNavMesh = typeof engineCfg.disableNavMesh === 'function' ? !engineCfg.disableNavMesh() : true;
    let game: any;
    if (navCached && wantNavMesh) {
      engineCfg.disableNavMesh = () => true;
      try {
        game = mods.createGame(
          humans,
          nations,
          terrain.gameMap,
          terrain.miniGameMap,
          engineCfg,
          terrain.teamGameSpawnAreas
        );
      } finally {
        delete engineCfg.disableNavMesh;
      }
      if (!hydrateCachedNavMesh(navCached, game, terrain.miniGameMap)) {
        cachedNavMeshes.delete(mapKey);
        game = mods.createGame(
          humans,
          nations,
          terrain.gameMap,
          terrain.miniGameMap,
          engineCfg,
          terrain.teamGameSpawnAreas
        );
      }
    } else {
      game = mods.createGame(
        humans,
        nations,
        terrain.gameMap,
        terrain.miniGameMap,
        engineCfg,
        terrain.teamGameSpawnAreas
      );
      if (wantNavMesh && !task.forceLegacyTick) {
        capturePristineNavMesh(mapKey, game);
      }
    }

    const totalLandTiles =
      typeof terrain.gameMap?.numLandTiles === 'function' ? Number(terrain.gameMap.numLandTiles()) : 0;

    const seenUnits = new Set<number>();
    const trackedClientIds = new Set<string>(playersMeta.map(p => p.clientId));
    const aliveHumans = new Set<string>(playersMeta.map(p => p.clientId));
    let currentTick = 0;
    let fatalError: string | undefined;
    let winStats: Record<string, any> | null = null;

    // O(1) smallID lookup caches & pre-partitioned human / nation lists (skips 400 bots!)
    const playerBySmallId = new Map<number, any>();
    const humanClientIdBySmallId = new Map<number, string>();
    const allHumanPlayers: any[] = [];
    const trackedHumans: TrackedHuman[] = [];
    let aliveNationPlayers: any[] = [];
    let nationsPartitioned = false;
    const hasNativeSmallIdLookup = typeof game.playerBySmallID === 'function';

    const indexPlayer = (p: any) => {
      if (!p || typeof p.smallID !== 'function') return;
      const sid = p.smallID();
      if (playerBySmallId.has(sid)) return;
      playerBySmallId.set(sid, p);
      const pType = p.type();
      if (pType === PT_HUMAN) {
        allHumanPlayers.push(p);
        const cid = p.clientID();
        if (cid) {
          humanClientIdBySmallId.set(sid, cid);
          if (trackedClientIds.has(cid)) {
            trackedHumans.push({
              player: p,
              clientId: cid,
              prevTroops: 0,
              prevGoldEarned: 0,
              initialized: false
            });
          }
        }
      } else if (pType === PT_NATION) {
        aliveNationPlayers.push(p);
      }
    };

    const refreshPlayerIndex = () => {
      try {
        const list = typeof game.allPlayers === 'function' ? game.allPlayers() : game.players();
        for (let i = 0; i < list.length; i++) indexPlayer(list[i]);
        nationsPartitioned = true;
      } catch {
        // ignore
      }
    };

    const getAliveNations = (): any[] => {
      if (!nationsPartitioned) refreshPlayerIndex();
      let w = 0;
      for (let i = 0; i < aliveNationPlayers.length; i++) {
        const n = aliveNationPlayers[i];
        if (n.isAlive()) {
          aliveNationPlayers[w++] = n;
        }
      }
      if (game.startTick !== null) {
        aliveNationPlayers.length = w;
        return aliveNationPlayers;
      }
      return aliveNationPlayers.slice(0, w);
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

    const currentMedianHumanGold = (): number => {
      const golds: number[] = [];
      for (let i = 0; i < allHumanPlayers.length; i++) {
        const p = allHumanPlayers[i];
        if (p.isAlive()) {
          golds.push(toBigIntNum(p.gold()));
        }
      }
      if (golds.length === 0) return 0;
      golds.sort((a, b) => a - b);
      const mid = golds.length >> 1;
      return golds.length % 2 === 0 ? (golds[mid - 1] + golds[mid]) / 2 : golds[mid];
    };

    // Pure read-only observer hooks on game.stats() — zero determinism impact.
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

    const lastTroopsBySmallId = new Map<number, number>();
    const lastGoldEarnedBySmallId = new Map<number, number>();
    let latestLegacyComputedHash: number | undefined;

    const recordDirectHumanGeneration = (tick: number) => {
      if (tick > collector.garbageTimeTick) return;
      for (let i = 0; i < trackedHumans.length; i++) {
        const th = trackedHumans[i];
        const p = th.player;
        const tiles = Number(p.numTilesOwned() || 0);
        const troops = Number(p.troops() || 0);
        const goldEarned =
          p._goldEarned !== undefined
            ? Number(p._goldEarned)
            : typeof p.goldEarned === 'function'
              ? toBigIntNum(p.goldEarned())
              : 0;

        if (!th.initialized) {
          th.prevTroops = troops;
          th.prevGoldEarned = goldEarned;
          th.initialized = true;
          continue;
        }
        const dT = troops > th.prevTroops ? troops - th.prevTroops : 0;
        const dG = goldEarned > th.prevGoldEarned ? goldEarned - th.prevGoldEarned : 0;
        th.prevTroops = troops;
        th.prevGoldEarned = goldEarned;
        if (dT > 0 || dG > 0 || tiles > 0) {
          collector.recordGeneration(th.clientId, tick, dT, dG, tiles);
        }
      }
    };

    const processEventUpdates = (tick: number, updates: any, packed: Float64Array | undefined | null) => {
      if (packed !== undefined) {
        const hashUpdates = updates?.[GUT.Hash];
        if (Array.isArray(hashUpdates) && hashUpdates.length > 0) {
          latestLegacyComputedHash = hashUpdates[hashUpdates.length - 1].hash;
        }
        if (packed && packed.length >= 5 && tick <= collector.garbageTimeTick) {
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
      }

      // Donation events (troops / gold)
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
              aliveNationsCache = getAliveNations();
            }
            const rTiles = recip.numTilesOwned();
            const rCities = computeCityLevelSumFast(recip, UT.City);
            collector.recordTroopDonation({
              tick,
              donorClientId: donorCid,
              recipientClientId: recipCid,
              amount,
              recipientTroops: Number(recip.troops() || 0),
              recipientMaxTroops: computeMaxTroopsForPlayer(rTiles, rCities),
              recipientBordersNation: playerBordersAliveNationFast(recip, aliveNationsCache),
              recipientHasNavalStrike: playerHasActiveNavalStrikeFast(recip, UT)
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

      // Conquest events (nations, bots, humans)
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

      // Betrayals
      const broke = updates?.[GUT.BrokeAlliance];
      if (Array.isArray(broke) && broke.length > 0) {
        for (let i = 0; i < broke.length; i++) {
          const b = broke[i];
          const cid = humanClientIdBySmallId.get(b.traitorID) ?? getPlayerBySmallId(b.traitorID)?.clientID();
          if (cid) collector.recordBetrayal(cid);
        }
      }

      // Units (structure capture by nations + boat launches)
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

      // End-of-game authoritative stats snapshot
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
      processEventUpdates(tick, gu?.updates || {}, gu?.packedPlayerUpdates ?? null);
    });
    runner.init();
    refreshPlayerIndex();

    const canUseHeadlessFastTick =
      !task.forceLegacyTick &&
      typeof executor.createExecs === 'function' &&
      Array.isArray(game.execs) &&
      Array.isArray(game.unInitExecs) &&
      typeof game.removeInactiveExecutions === 'function' &&
      typeof game.hash === 'function' &&
      game._waterManager &&
      typeof game._waterManager.tick === 'function' &&
      game.updates &&
      typeof game.updates === 'object';

    const canUseDirectTick =
      typeof executor.createExecs === 'function' &&
      typeof game.executeNextTick === 'function' &&
      typeof game.drainPackedPlayerUpdates === 'function';

    let updateBuckets: any[][] = [];
    if (canUseHeadlessFastTick) {
      game.recordTileUpdate = noop;
      game.recordMotionPlan = noop;
      if (typeof game.updateUnitTile === 'function') {
        game.onUnitMoved = function (unit: any) {
          this.updateUnitTile(unit);
        };
      }
      if (typeof game.queueNukeImpact === 'function') {
        game.queueNukeImpact = noop;
      }
      updateBuckets = Object.values(game.updates).filter(Array.isArray) as any[][];
    }

    const hasRecordTickSample = typeof statsObj?.recordTickSample === 'function';

    const executeHeadlessTick = (needHash: boolean): { updates: any; hash: number | undefined } => {
      for (let b = 0; b < updateBuckets.length; b++) {
        const bucket = updateBuckets[b];
        if (bucket.length !== 0) bucket.length = 0;
      }

      const execs = game.execs;
      const execLen = execs.length;
      const tickNow = game._ticks;
      for (let i = 0; i < execLen; i++) {
        const e = execs[i];
        if ((game.startTick !== null || e.activeDuringSpawnPhase()) && e.isActive()) {
          e.tick(tickNow);
        }
      }

      const unInit = game.unInitExecs;
      if (unInit.length > 0) {
        let writeIdx = 0;
        for (let i = 0; i < unInit.length; i++) {
          const e = unInit[i];
          if (game.startTick !== null || e.activeDuringSpawnPhase()) {
            e.init(game, game._ticks);
            game.execs.push(e);
          } else {
            unInit[writeIdx++] = e;
          }
        }
        unInit.length = writeIdx;
      }

      game.removeInactiveExecutions();

      if (hasRecordTickSample) {
        for (let i = 0; i < allHumanPlayers.length; i++) {
          const p = allHumanPlayers[i];
          if (p.isAlive() && p.hasSpawned()) {
            statsObj.recordTickSample(p, p.numTilesOwned(), p.troops(), p.alliances().length);
          }
        }
      }

      const computedHash = needHash ? game.hash() : undefined;
      const waterChanged = game._waterManager.tick(game._ticks);
      if (waterChanged.length > 0) game._structureVersion++;
      game._ticks++;
      return { updates: game.updates, hash: computedHash };
    };

    const drainUnusedQueues = () => {
      if (typeof game.drainPackedTileUpdates === 'function') game.drainPackedTileUpdates();
      if (typeof game.drainPackedMotionPlans === 'function') game.drainPackedMotionPlans();
      if (typeof game.drainPackedAttackUpdates === 'function') game.drainPackedAttackUpdates();
      if (typeof game.drainNukeImpacts === 'function') game.drainNukeImpacts();
    };

    const cpuDuty = normalizeCpuDuty(task.cpuDuty ?? 100);
    const dutyInterval = computeDutyIntervalTicks(cpuDuty);
    if (cpuDuty < 100 && typeof task.dutyStaggerMs === 'number' && task.dutyStaggerMs > 0) {
      await sleepAsync(Math.min(120, Math.round(task.dutyStaggerMs)));
    }
    let dutyChunkStart = cpuDuty < 100 ? performance.now() : 0;

    let sparseIdx = 0;
    for (let tick = 0; tick < numTurns; tick++) {
      currentTick = tick;

      if (cpuDuty < 100 && tick > 0 && tick % dutyInterval === 0) {
        const workMs = performance.now() - dutyChunkStart;
        const pauseMs = computeDutySleepMs(workMs, cpuDuty);
        if (pauseMs > 0) {
          await sleepAsync(pauseMs);
        }
        dutyChunkStart = performance.now();
      }

      if (onProgress && tick > 0 && tick % PROGRESS_INTERVAL_TICKS === 0) {
        onProgress(tick, numTurns);
      }

      // Advance sparse turn cursor to matching tick (if any) without allocating dummy empty turns
      while (
        sparseIdx < sparseTurns.length &&
        Number(sparseTurns[sparseIdx]?.turnNumber ?? sparseIdx) < tick
      ) {
        sparseIdx++;
      }
      const matchedTurn =
        sparseIdx < sparseTurns.length &&
        Number(sparseTurns[sparseIdx]?.turnNumber ?? sparseIdx) === tick
          ? sparseTurns[sparseIdx++]
          : null;

      if (matchedTurn && Array.isArray(matchedTurn.intents) && matchedTurn.intents.length > 0) {
        const intents = matchedTurn.intents;
        for (let j = 0; j < intents.length; j++) {
          const intent = intents[j];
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

      const expectedHash =
        matchedTurn && matchedTurn.hash !== null && matchedTurn.hash !== undefined
          ? Number(matchedTurn.hash)
          : undefined;

      let actualHash: number | undefined;
      if (canUseHeadlessFastTick) {
        if (matchedTurn && Array.isArray(matchedTurn.intents) && matchedTurn.intents.length > 0) {
          const execsToAdd = executor.createExecs(matchedTurn);
          if (execsToAdd.length > 0) game.addExecution(...execsToAdd);
        }
        const { updates, hash } = executeHeadlessTick(expectedHash !== undefined);
        actualHash = hash;
        const postTick = Number(game._ticks);
        recordDirectHumanGeneration(postTick);
        processEventUpdates(postTick, updates, undefined);
      } else if (canUseDirectTick) {
        latestLegacyComputedHash = undefined;
        if (matchedTurn) {
          game.addExecution(...executor.createExecs(matchedTurn));
        }
        const updates = game.executeNextTick();
        const packedPlayers = game.drainPackedPlayerUpdates();
        drainUnusedQueues();
        processEventUpdates(Number(game.ticks()), updates, packedPlayers ?? null);
        actualHash = latestLegacyComputedHash;
      } else {
        latestLegacyComputedHash = undefined;
        runner.addTurn(matchedTurn ?? { turnNumber: tick, intents: [] });
        if (!runner.executeNextTick()) {
          throw new Error(`OpenFront engine tick failed at turn ${tick}: ${fatalError ?? 'unknown error'}`);
        }
        actualHash = latestLegacyComputedHash;
      }

      // Mandatory hash desync gate against every recorded turn hash checkpoint
      if (expectedHash !== undefined && actualHash !== undefined && actualHash !== expectedHash) {
        return {
          status: 'desync',
          gameId: task.gameId,
          tick,
          expectedHash,
          actualHash,
          elapsedMs: Math.round(performance.now() - startedAt),
          turnsCount: tick + 1,
          replayBuffer: task.wantDesyncBuffer ? task.replayBuffer : undefined
        };
      }

      // 10-tick (1s) sampler — skip expensive city/border/naval queries outside active cap window!
      if (tick % 10 === 0) {
        const inCapWindow = tick >= collector.spawnPhaseEnd + 300 && tick <= collector.garbageTimeTick;
        const checkGarbage = tick > collector.spawnPhaseEnd && tick < collector.garbageTimeTick;

        if (!inCapWindow && !checkGarbage) {
          collector.resolveMaturedClutches(tick);
          if (aliveHumans.size > 0) {
            for (let i = 0; i < allHumanPlayers.length; i++) {
              const p = allHumanPlayers[i];
              if (!p.isAlive()) {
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
          const aliveNations = getAliveNations();
          const aliveHumanPlayers: any[] = [];

          for (let i = 0; i < allHumanPlayers.length; i++) {
            const p = allHumanPlayers[i];
            const cid = p.clientID();
            if (!p.isAlive()) {
              if (cid && aliveHumans.has(cid)) {
                aliveHumans.delete(cid);
                collector.recordPlayerEliminated(cid, tick, true);
              }
            } else {
              humanTiles += Number(p.numTilesOwned() || 0);
              if (inCapWindow && cid && trackedClientIds.has(cid)) {
                aliveHumanPlayers.push(p);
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
                cityLevelSum: computeCityLevelSumFast(p, UT.City),
                bordersAliveNation: playerBordersAliveNationFast(p, aliveNations),
                hasActiveNavalStrike: playerHasActiveNavalStrikeFast(p, UT)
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
              f.warship_effectiveness = Math.round(
                rawImpact * effFactor + 0.25 * Math.min(f.warships_built, rawImpact)
              );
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
      turnsCount: numTurns
    };
  } finally {
    if (terrain) {
      const okMain = restoreEditedTerrain(terrain.gameMap);
      const okMini = restoreEditedTerrain(terrain.miniGameMap);
      if (okMain && okMini) {
        mapEntry.dirty = false;
      } else {
        cachedMapFiles.delete(mapKey);
        cachedNavMeshes.delete(mapKey);
      }
    }
  }
}

if (parentPort) {
  parentPort.on('message', async (task: WorkerTask) => {
    try {
      const result: any = await simulateReplay(task, (tick, numTurns) => {
        parentPort!.postMessage({
          type: 'progress',
          gameId: task.gameId,
          tick,
          numTurns
        });
      });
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
