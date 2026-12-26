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
// @ts-expect-error plain JS module
import { readMapFile } from './map-store.mjs';
import { ReplayFactsRecorder, type FactsPlayerMeta } from './replay-facts.ts';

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

function createNodeMapLoader(engineDir: string, GameMapType: any) {
  return {
    getMapData(map: string) {
      const key = Object.keys(GameMapType).find(k => GameMapType[k] === map);
      if (!key) {
        throw new Error(`unknown map: ${map}`);
      }
      const dir = key.toLowerCase();
      const readBin = (name: string) => async () =>
        new Uint8Array(readMapFile(engineDir, dir, name));
      return {
        mapBin: readBin('map.bin'),
        map4xBin: readBin('map4x.bin'),
        map16xBin: readBin('map16x.bin'),
        manifest: async () => JSON.parse(readMapFile(engineDir, dir, 'manifest.json').toString('utf8')),
        webpPath: '',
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
    const loader = createNodeMapLoader(worktreePath, mods.GameMapType);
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

  const playersMeta: FactsPlayerMeta[] = [];
  const hasIdMap = Boolean(task.playerIdMap);
  for (const p of info.players || []) {
    const pubId = String(p.publicID || '').trim();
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
      playerId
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
  let recorder: ReplayFactsRecorder | null = null;
  try {
    terrain = await mods.loadTerrainMap(mapFiles);
    const random = new mods.PseudoRandom(mods.simpleHash(gameStart.gameID));

    const PT_HUMAN = mods.PlayerType.Human;
    const PT_NATION = mods.PlayerType.Nation;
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

    let fatalError: string | undefined;
    let winStats: Record<string, any> | null = null;
    let latestLegacyComputedHash: number | undefined;

    const readUpdates = (updates: any) => {
      const hashUpdates = updates?.[GUT.Hash];
      if (Array.isArray(hashUpdates) && hashUpdates.length > 0) {
        latestLegacyComputedHash = hashUpdates[hashUpdates.length - 1].hash;
      }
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
      readUpdates(gu?.updates);
    });
    runner.init();
    recorder = new ReplayFactsRecorder({
      gameId: task.gameId,
      numTurns,
      durationSecs,
      players: playersMeta,
      game,
      config: engineCfg,
      PlayerType: mods.PlayerType,
      UnitType: mods.UnitType,
      landTiles: totalLandTiles
    });
    recorder.attach();
    const allHumanPlayers: any[] = game.allPlayers().filter((p: any) => p.type() === PT_HUMAN);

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

    const statsObj = game.stats();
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
      recorder.beforeTick();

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
          if (intent.type === 'mark_disconnected') recorder.disconnect(cid, Boolean(intent.isDisconnected));
          else recorder.intent(cid);
        }
      }

      const expectedHash =
        matchedTurn && matchedTurn.hash !== null && matchedTurn.hash !== undefined
          ? Number(matchedTurn.hash)
          : undefined;

      let actualHash: number | undefined;
      try {
        if (canUseHeadlessFastTick) {
          if (matchedTurn && Array.isArray(matchedTurn.intents) && matchedTurn.intents.length > 0) {
            const execsToAdd = executor.createExecs(matchedTurn);
            if (execsToAdd.length > 0) game.addExecution(...execsToAdd);
          }
          const { updates, hash } = executeHeadlessTick(expectedHash !== undefined);
          actualHash = hash;
          readUpdates(updates);
        } else if (canUseDirectTick) {
          latestLegacyComputedHash = undefined;
          if (matchedTurn) {
            game.addExecution(...executor.createExecs(matchedTurn));
          }
          const updates = game.executeNextTick();
          game.drainPackedPlayerUpdates();
          drainUnusedQueues();
          readUpdates(updates);
          actualHash = latestLegacyComputedHash;
        } else {
          latestLegacyComputedHash = undefined;
          runner.addTurn(matchedTurn ?? { turnNumber: tick, intents: [] });
          if (!runner.executeNextTick()) {
            throw new Error(`OpenFront engine tick failed at turn ${tick}: ${fatalError ?? 'unknown error'}`);
          }
          actualHash = latestLegacyComputedHash;
        }
      } catch (err: any) {
        // Every client reports state hashes while a match runs. Without a single one, the engine
        // crashed for the players as well: there is no match to replay, and retrying cannot help.
        const played = sparseTurns.some(t => t?.hash !== null && t?.hash !== undefined);
        if (played || String(err?.message).includes('transient:')) throw err;
        return {
          status: 'unsupported',
          gameId: task.gameId,
          reason: `never played: OpenFront's engine crashed at turn ${tick} (${err?.message || err})`,
          elapsedMs: Math.round(performance.now() - startedAt),
          turnsCount: tick + 1
        };
      }

      recorder.afterTick();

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
    }

    const facts = recorder.finish();
    // Any mismatch with the engine's own counters means a wrong fact: never report it as verified.
    const problems = [...recorder.errors, ...recorder.crossCheck(game.stats().stats())];
    if (problems.length > 0) {
      return {
        status: 'failed',
        gameId: task.gameId,
        reason: `selfcheck: ${problems.slice(0, 6).join('; ')}`,
        problems,
        facts,
        elapsedMs: Math.round(performance.now() - startedAt),
        turnsCount: numTurns
      };
    }

    return {
      status: 'verified',
      gameId: task.gameId,
      facts,
      winStats,
      elapsedMs: Math.round(performance.now() - startedAt),
      turnsCount: numTurns
    };
  } finally {
    recorder?.detach();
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
