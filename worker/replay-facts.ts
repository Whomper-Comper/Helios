// HvN Elo telemetry v3: raw replay facts (AGPL-3.0; © OpenFront and Contributors).
//
// The recorder only observes. It never derives a rating feature: every formula lives in Rust
// (`src/replay_facts.rs`), so changing a formula re-derives stored facts instead of re-simulating.
//
// Rules this file follows:
// - Measure what the engine did (balance before/after), never re-implement an engine formula.
// - One cause per loss: a troop, gold or unit loss is recorded once, where the engine applies it.
// - A hook error fails the match loudly (`errors`), it never turns into a silent zero.
// - `crossCheck` compares the ledger with the engine's own end-of-game stats.

export const FACTS_VERSION = 3;
export const BUCKET_TICKS = 100;
export const SAMPLE_TICKS = 10;
/** Contact with a nation is re-walked at most this often when the last known contact tile is gone. */
const BORDER_WALK_TICKS = 30;

/** Actor index used for tribes (bots) and for unowned land. */
export const ACTOR_BOT = -1;
export const ACTOR_NONE = -2;

/** Per-bucket sums. Suffix: N nation, B bot (tribe), H human, T unowned land. */
export const FLOWS = [
  'intents',
  // Troops
  'regen', 'regenNeg', 'regenOpt',
  'trSent', 'trRecv',
  'atkSentN', 'atkSentB', 'atkSentH', 'atkSentT', 'atkCancel',
  'lossAtkN', 'lossAtkB', 'lossAtkH', 'lossAtkT',
  'killAtkN', 'killAtkB', 'killAtkH',
  'lossDefN', 'lossDefB', 'lossDefH',
  'killDefN', 'killDefB', 'killDefH',
  'clashN', 'clashB', 'clashH',
  // Home army -> field army (attacks, boats) and back. `lossNuke`/`lossDrain` hit the home army,
  // `lossNukeOut`/`lossOther`/`lossBoat`/`lossRetreat` hit troops already in the field.
  'atkOut', 'boatOut', 'returned', 'lossNuke', 'lossDrain', 'lossNukeOut', 'lossBoat', 'lossRetreat', 'lossOther',
  // Gold
  'goldEarned', 'goldWork', 'goldWar', 'goldTrade', 'goldSteal', 'goldTrainSelf', 'goldTrainOther',
  'goldRecv', 'goldSent', 'goldSpent', 'goldLost',
  'railAlly', 'tradeAlly',
  // Land
  'tilesN', 'tilesB', 'tilesH', 'tilesT',
  // Nukes fired by this player
  'nukeTroopsN', 'nukeTroopsB', 'nukeTroopsH', 'nukeTilesN', 'nukeTilesB', 'nukeTilesH',
  // Counts
  'botKills', 'tradeSent', 'tradeArrive', 'tradeRaidGoldCount'
] as const;
export type FlowName = (typeof FLOWS)[number];
/** Counts that survive the reset at the end of the spawn phase (see `start`). */
const START_TICK_FLOWS = ['intents', 'atkSentN', 'atkSentB', 'atkSentH', 'atkSentT', 'atkCancel'] as const;
const F = Object.fromEntries(FLOWS.map((n, i) => [n, i])) as Record<FlowName, number>;

/** Stable unit codes used in events (independent of engine enum strings). */
const UNIT_CODE: Record<string, string> = {
  TransportShip: 'tr', Warship: 'ws', TradeShip: 'ts', Port: 'po', MissileSilo: 'si',
  DefensePost: 'dp', SAMLauncher: 'sa', City: 'ci', Factory: 'fa',
  AtomBomb: 'ab', HydrogenBomb: 'hb', MIRV: 'mi', MIRVWarhead: 'mw'
};
const NUKE_CODES = new Set(['ab', 'hb', 'mi', 'mw']);
/** Units whose construction, loss and capture are logged as events. */
const EVENT_UNITS = new Set(['tr', 'ws', 'ts', 'po', 'si', 'dp', 'sa', 'ci', 'fa']);

export interface FactsPlayerMeta {
  clientId: string;
  publicId: string;
  playerId?: number;
}

export interface PlayerFacts {
  i: number;
  public_id: string;
  player_id?: number;
  start: { tiles: number; troops: number; gold: number };
  death: [number, number] | null;
  flows: Record<string, number[]>;
  state: { tiles: number[]; tilesMax: number[]; troops: number[]; max: number[]; gold: number[] };
  /** Base64 bytes per 10-tick sample: troop fill (0-200), regen vs best (0-100), flags. */
  fill: string;
  eff: string;
  flags: string;
  ev: Array<Array<number | string>>;
}

export interface MatchFacts {
  v: number;
  game_id: string;
  num_turns: number;
  duration_secs: number;
  start_tick: number;
  immunity: number;
  bucket: number;
  sample: number;
  land_tiles: number;
  /** One letter per actor: H human, N nation. Players refer to actors by index. */
  actors: string;
  nations: Array<{ i: number; name: string; death: [number, number] | null; dmg: number[][] }>;
  global: Record<string, number[]>;
  players: PlayerFacts[];
}

interface Human {
  idx: number;
  smallId: number;
  player: any;
  meta: FactsPlayerMeta | null;
  clientId: string | null;
  cur: Float64Array;
  cols: number[][];
  start: { tiles: number; troops: number; gold: number };
  state: { tiles: number[]; tilesMax: number[]; troops: number[]; max: number[]; gold: number[] };
  tilesMax: number;
  fill: number[];
  eff: number[];
  flags: number[];
  ev: Array<Array<number | string>>;
  death: [number, number] | null;
  /** Troops committed to attacks and boats that are not yet lost, returned or landed. */
  pool: number;
  poolOps: number;
  contactTile: number;
  contactWalkAt: number;
  contact: boolean;
  disconnected: boolean;
}

interface Nation {
  idx: number;
  smallId: number;
  player: any;
  death: [number, number] | null;
  dmg: Map<number, [number, number, number]>;
}

interface RecorderOptions {
  gameId: string;
  numTurns: number;
  durationSecs: number;
  players: FactsPlayerMeta[];
  game: any;
  config: any;
  PlayerType: any;
  UnitType: any;
  landTiles: number;
}

const CTX_NONE = 0;
const CTX_DONATE = 1;
const CTX_BUILD = 2;
const CTX_SHELL = 3;

let R: ReplayFactsRecorder | null = null;
const patched = new WeakMap<object, Set<string>>();

function num(v: unknown): number {
  return typeof v === 'bigint' ? Number(v) : typeof v === 'number' ? v : Number(v ?? 0) || 0;
}

/** Replace `proto[name]` once per engine class; the wrapper runs plain engine code when idle. */
function patch(proto: any, name: string, make: (orig: any) => any): void {
  let done = patched.get(proto);
  if (!done) patched.set(proto, (done = new Set()));
  if (done.has(name)) return;
  const orig = proto?.[name];
  if (typeof orig !== 'function') throw new Error(`engine method ${name} not found`);
  proto[name] = make(orig);
  done.add(name);
}

function protoWith(obj: any, name: string): any {
  let p = Object.getPrototypeOf(obj);
  while (p && !Object.prototype.hasOwnProperty.call(p, name)) p = Object.getPrototypeOf(p);
  if (!p) throw new Error(`engine method ${name} not found`);
  return p;
}

export class ReplayFactsRecorder {
  readonly errors: string[] = [];
  private readonly game: any;
  private readonly cfg: any;
  private readonly map: any;
  private readonly PT: any;
  private readonly unitCode = new Map<unknown, string>();
  private readonly humans: Human[] = [];
  private readonly nations: Nation[] = [];
  private readonly humanBySmall: Array<Human | undefined> = [];
  private readonly nationBySmall: Array<Nation | undefined> = [];
  private readonly humanByClient = new Map<string, Human>();
  private readonly lastConqueror = new Map<number, number>();
  private readonly deadBots = new Set<number>();
  private readonly bots: any[] = [];
  private aliveNation = new Uint8Array(4096);
  private readonly nbuf = [0, 0, 0, 0];
  private readonly landTiles: number;
  private readonly global: Record<string, number[]> = {
    hTiles: [], nTiles: [], bTiles: [], nTroops: [], nAlive: [], hAlive: [], medGold: []
  };

  private now = 0;
  private buckets = 0;
  private started = false;
  private maxTroopsFn: (p: any) => number;
  private regenFn: (p: any) => number;

  // Transient engine-call context
  ctx = CTX_NONE;
  inAdd = false;
  regenFor = -1;
  pLogic: { loss: number } | null = null;
  pDef: { attacker: any; target: any } | null = null;
  pNuke = false;
  init: any = null;
  pendingRemoval: { h: Human; n: number } | null = null;
  justReturned: { h: Human; n: number } | null = null;
  private landings: Array<{ h: Human; n: number }> = [];
  private nukeHits: Array<{ player: any; troops: number; tiles: number }> = [];
  private friendlyNuked: Array<{ h: Human; ev: Array<number | string> }> = [];
  private railOwner: { h: Human; gold: number } | null = null;

  private readonly opts: RecorderOptions;

  constructor(opts: RecorderOptions) {
    this.opts = opts;
    this.game = opts.game;
    this.cfg = opts.config;
    this.map = typeof opts.game.map === 'function' ? opts.game.map() : opts.game;
    this.PT = opts.PlayerType;
    this.landTiles = opts.landTiles;
    for (const [name, code] of Object.entries(UNIT_CODE)) {
      if (opts.UnitType[name] === undefined) throw new Error(`engine unit ${name} not found`);
      this.unitCode.set(opts.UnitType[name], code);
    }
    this.maxTroopsFn = this.cfg.maxTroops.bind(this.cfg);
    this.regenFn = this.cfg.troopIncreaseRate.bind(this.cfg);
  }

  /** Install hooks. Must run before the first tick. */
  attach(): void {
    const all: any[] = this.game.allPlayers();
    if (all.length === 0) throw new Error('engine game has no players');
    this.indexPlayers();
    this.patchPlayer(protoWith(all[0], 'addTroops'));
    this.patchConfig();
    this.patchStats();
    this.patchGame();
    R = this;
  }

  detach(): void {
    if (R === this) R = null;
  }

  fail(where: string, err: unknown): void {
    if (this.errors.length < 5) this.errors.push(`${where}: ${(err as Error)?.message ?? err}`);
  }

  // ---- Indexing ---------------------------------------------------------------------------

  private indexPlayers(): void {
    const byClient = new Map(this.opts.players.map(p => [p.clientId, p]));
    for (const p of this.game.allPlayers()) {
      const sid = p.smallID();
      if (this.humanBySmall[sid] || this.nationBySmall[sid]) continue;
      const type = p.type();
      const idx = this.humans.length + this.nations.length;
      if (type === this.PT.Human) {
        const clientId = p.clientID();
        const h: Human = {
          idx, smallId: sid, player: p, clientId,
          meta: (clientId && byClient.get(clientId)) || null,
          cur: new Float64Array(FLOWS.length),
          cols: FLOWS.map(() => []),
          start: { tiles: 0, troops: 0, gold: 0 },
          state: { tiles: [], tilesMax: [], troops: [], max: [], gold: [] },
          tilesMax: 0, fill: [], eff: [], flags: [], ev: [], death: null,
          pool: 0, poolOps: 0, contactTile: -1, contactWalkAt: -1, contact: false, disconnected: false
        };
        this.humans.push(h);
        this.humanBySmall[sid] = h;
        if (clientId) this.humanByClient.set(clientId, h);
      } else if (type === this.PT.Nation) {
        const n: Nation = { idx, smallId: sid, player: p, death: null, dmg: new Map() };
        this.nations.push(n);
        this.nationBySmall[sid] = n;
      } else if (!this.bots.includes(p)) {
        this.bots.push(p);
      }
    }
  }

  humanOf(p: any): Human | undefined {
    return this.humanBySmall[p.smallID()];
  }

  /** Actor index of an engine player, ACTOR_BOT for tribes, ACTOR_NONE for unowned land. */
  actor(p: any): number {
    if (!p || typeof p.isPlayer !== 'function' || !p.isPlayer()) return ACTOR_NONE;
    const sid = p.smallID();
    return this.humanBySmall[sid]?.idx ?? this.nationBySmall[sid]?.idx ?? ACTOR_BOT;
  }

  /** 0 nation, 1 bot, 2 human, 3 unowned land: offset into N/B/H/T flow groups. */
  private cls(p: any): number {
    if (!p || !p.isPlayer()) return 3;
    const sid = p.smallID();
    return this.nationBySmall[sid] ? 0 : this.humanBySmall[sid] ? 2 : 1;
  }

  add(h: Human, flow: number, v: number): void {
    if (v) h.cur[flow] += v;
  }

  private damageNation(target: any, h: Human, slot: 0 | 1 | 2, v: number): void {
    if (v <= 0) return;
    const n = this.nationBySmall[target.smallID()];
    if (!n) return;
    let d = n.dmg.get(h.idx);
    if (!d) n.dmg.set(h.idx, (d = [0, 0, 0]));
    d[slot] += v;
  }

  // ---- Engine hooks -----------------------------------------------------------------------

  private patchPlayer(proto: any): void {
    patch(proto, 'addTroops', orig => function (this: any, troops: number) {
      const r = R;
      const h = r?.humanOf(this);
      if (!r || !h) return orig.call(this, troops);
      const before = this.troops();
      r.inAdd = true;
      try {
        orig.call(this, troops);
      } finally {
        r.inAdd = false;
      }
      r.onAddTroops(h, this.troops() - before, troops);
    });
    patch(proto, 'removeTroops', orig => function (this: any, troops: number) {
      const r = R;
      if (!r || r.inAdd) return orig.call(this, troops);
      const n = orig.call(this, troops);
      r.onRemoveTroops(this, n);
      return n;
    });
    patch(proto, 'addGold', orig => function (this: any, gold: any, tile?: any) {
      const r = R;
      const h = r?.humanOf(this);
      if (r && h) r.add(h, F.goldEarned, num(gold));
      return orig.call(this, gold, tile);
    });
    patch(proto, 'removeGold', orig => function (this: any, gold: any) {
      const n = orig.call(this, gold);
      const r = R;
      const h = r?.humanOf(this);
      if (r && h) {
        r.add(h, r.ctx === CTX_DONATE ? F.goldSent : r.ctx === CTX_BUILD ? F.goldSpent : F.goldLost, num(n));
      }
      return n;
    });
    patch(proto, 'donateTroops', orig => function (this: any, recipient: any, troops: number) {
      return R ? R.onDonate(this, recipient, true, () => orig.call(this, recipient, troops)) : orig.call(this, recipient, troops);
    });
    patch(proto, 'donateGold', orig => function (this: any, recipient: any, gold: any) {
      return R ? R.onDonate(this, recipient, false, () => orig.call(this, recipient, gold)) : orig.call(this, recipient, gold);
    });
    patch(proto, 'buildUnit', orig => function (this: any, ...args: any[]) {
      const r = R;
      if (!r) return orig.apply(this, args);
      const h = r.humanOf(this);
      const prev = r.ctx;
      const goldBefore = h ? num(this.gold()) : 0;
      const troopsBefore = h ? this.troops() : 0;
      r.ctx = CTX_BUILD;
      let unit: any;
      try {
        unit = orig.apply(this, args);
      } finally {
        r.ctx = prev;
      }
      r.onBuild(h, unit, goldBefore, troopsBefore);
      return unit;
    });
    patch(proto, 'upgradeUnit', orig => function (this: any, unit: any) {
      const r = R;
      if (!r) return orig.call(this, unit);
      const h = r.humanOf(this);
      const prev = r.ctx;
      const goldBefore = h ? num(this.gold()) : 0;
      r.ctx = CTX_BUILD;
      try {
        orig.call(this, unit);
      } finally {
        r.ctx = prev;
      }
      if (h) h.ev.push([r.now, 'u', r.code(unit), goldBefore - num(this.gold())]);
    });
    patch(proto, 'createAttack', orig => function (this: any, ...args: any[]) {
      const attack = orig.apply(this, args);
      if (R) R.onCreateAttack(this, attack);
      return attack;
    });
  }

  private patchAttack(proto: any): void {
    patch(proto, 'setTroops', orig => function (this: any, troops: number) {
      const r = R;
      if (!r) return orig.call(this, troops);
      const before = this.troops();
      orig.call(this, troops);
      r.onAttackTroops(this, before, this.troops());
    });
    patch(proto, 'delete', orig => function (this: any) {
      const r = R;
      const active = r ? this.isActive() : false;
      orig.call(this);
      if (r && active) r.onAttackDelete(this);
    });
  }

  private patchUnit(proto: any): void {
    patch(proto, 'delete', orig => function (this: any, display?: boolean, destroyer?: any) {
      const r = R;
      if (!r) return orig.call(this, display, destroyer);
      const info = r.beforeUnitDelete(this, display, destroyer);
      orig.call(this, display, destroyer);
      if (info) info();
    });
    patch(proto, 'modifyHealth', orig => function (this: any, delta: number, attacker?: any) {
      const r = R;
      if (!r) return orig.call(this, delta, attacker);
      const prev = r.ctx;
      r.ctx = CTX_SHELL;
      try {
        return orig.call(this, delta, attacker);
      } finally {
        r.ctx = prev;
      }
    });
    patch(proto, 'setOwner', orig => function (this: any, newOwner: any) {
      const from = this.owner();
      orig.call(this, newOwner);
      if (R) R.onCapture(this, from, newOwner);
    });
    patch(proto, 'setTroops', orig => function (this: any, troops: number) {
      const before = this.troops();
      orig.call(this, troops);
      if (R) R.onUnitTroops(this, before, this.troops());
    });
  }

  private wrapInstance(obj: any, name: string, before: ((...a: any[]) => void) | null, after?: (ret: any, ...a: any[]) => void): void {
    const orig = obj?.[name];
    if (typeof orig !== 'function') throw new Error(`engine method ${name} not found`);
    const self = this;
    obj[name] = function (...args: any[]) {
      if (before) {
        try {
          before(...args);
        } catch (err) {
          self.fail(name, err);
        }
      }
      const ret = orig.apply(this, args);
      if (after) {
        try {
          after(ret, ...args);
        } catch (err) {
          self.fail(name, err);
        }
      }
      return ret;
    };
  }

  private patchConfig(): void {
    if (typeof this.game.config === 'function' && this.game.config() !== this.cfg) {
      throw new Error('engine config object is not the one passed in');
    }
    this.wrapInstance(this.cfg, 'attackLogic', null, ret => {
      this.pLogic = { loss: ret.attackerTroopLoss };
      this.pNuke = false;
      this.init = null;
      this.justReturned = null;
    });
    this.wrapInstance(this.cfg, 'nukeDeathFactor', () => {
      this.pNuke = true;
      this.init = null;
    });
    this.wrapInstance(this.cfg, 'troopIncreaseRate', p => {
      this.regenFor = p.smallID();
    });
  }

  private patchStats(): void {
    const s = this.game.stats();
    const on = (name: string, fn: (...a: any[]) => void) => this.wrapInstance(s, name, fn);
    const credit = (flow: number) => (p: any, gold: any) => {
      const h = this.humanOf(p);
      if (h) this.add(h, flow, num(gold));
    };
    on('attack', (attacker, target, troops) => {
      const h = this.humanOf(attacker);
      if (h) this.add(h, F.atkSentN + this.cls(target), num(troops));
    });
    on('attackCancel', (attacker, _t, troops) => {
      const h = this.humanOf(attacker);
      if (h) this.add(h, F.atkCancel, num(troops));
    });
    on('goldWork', credit(F.goldWork));
    on('goldWar', (p, _captured, gold) => credit(F.goldWar)(p, gold));
    on('trainExternalTrade', (stationOwner, gold) => {
      credit(F.goldTrainOther)(stationOwner, gold);
      const h = this.humanOf(stationOwner);
      this.railOwner = h ? { h, gold: num(gold) } : null;
    });
    on('trainSelfTrade', (trainOwner, gold) => {
      credit(F.goldTrainSelf)(trainOwner, gold);
      const station = this.railOwner;
      this.railOwner = null;
      const h = this.humanOf(trainOwner);
      // Both sides of a stop earn the same gold: each one earned it for the other.
      if (station && h && station.h !== h) {
        this.add(h, F.railAlly, station.gold);
        this.add(station.h, F.railAlly, num(gold));
      }
    });
    on('boatSendTrade', p => {
      const h = this.humanOf(p);
      if (h) this.add(h, F.tradeSent, 1);
    });
    on('boatArriveTrade', (src, dst, gold) => {
      const g = num(gold);
      const a = this.humanOf(src);
      const b = this.humanOf(dst);
      if (a) {
        this.add(a, F.goldTrade, g);
        this.add(a, F.tradeArrive, 1);
      }
      if (b) this.add(b, F.goldTrade, g);
      if (a && b && a !== b) {
        this.add(a, F.tradeAlly, g);
        this.add(b, F.tradeAlly, g);
      }
    });
    on('boatCapturedTrade', (p, _from, gold) => {
      const h = this.humanOf(p);
      if (!h) return;
      this.add(h, F.goldSteal, num(gold));
      this.add(h, F.tradeRaidGoldCount, 1);
    });
    on('bombLaunch', (p, target, type) => {
      const h = this.humanOf(p);
      if (h) h.ev.push([this.now, 'N', this.unitCode.get(type) ?? '?', this.actor(target)]);
    });
    on('bombLand', (p, target, type) => this.onBombLand(p, target, this.unitCode.get(type) ?? '?'));
    on('betray', p => {
      const h = this.humanOf(p);
      if (h) h.ev.push([this.now, 'B', this.breaking ? this.actor(this.breaking) : ACTOR_NONE]);
    });
    on('playerKilled', (p, tick) => this.onDeath(p, num(tick)));
  }

  private patchGame(): void {
    this.wrapInstance(this.game, 'conquerPlayer', (conqueror, conquered) => {
      this.lastConqueror.set(conquered.smallID(), conqueror.smallID());
      const h = this.humanOf(conqueror);
      if (h) h.ev.push([this.now, 'Q', this.actor(conquered)]);
    });
    this.wrapInstance(this.game, 'breakAlliance', (breaker, alliance) => {
      this.breaking = alliance.requestor() === breaker ? alliance.recipient() : alliance.requestor();
    }, () => {
      this.breaking = null;
    });
    this.wrapInstance(this.game, 'addUnit', u => {
      if (!this.unitPatched) {
        this.patchUnit(protoWith(u, 'modifyHealth'));
        this.unitPatched = true;
      }
    });
  }
  private unitPatched = false;
  private breaking: any = null;

  code(unit: any): string {
    return this.unitCode.get(unit.type()) ?? '-';
  }

  // ---- Troops -----------------------------------------------------------------------------

  onAddTroops(h: Human, delta: number, asked: number): void {
    const regen = this.regenFor === h.smallId;
    this.regenFor = -1;
    if (this.ctx === CTX_DONATE) return;
    if (regen) {
      this.add(h, delta >= 0 ? F.regen : F.regenNeg, Math.abs(delta));
      return;
    }
    this.init = null;
    this.add(h, F.returned, delta);
    h.pool -= delta;
    h.poolOps++;
    this.justReturned = { h, n: asked };
  }

  onRemoveTroops(player: any, n: number): void {
    const def = this.pDef;
    if (def) {
      this.pDef = null;
      this.onDefenderLoss(def.attacker, player, n);
      return;
    }
    if (this.pNuke) {
      this.pNuke = false;
      const h = this.humanOf(player);
      if (h) this.add(h, F.lossNuke, n);
      this.nukeHit(player, n, 1);
      return;
    }
    if (n === 0 || this.ctx === CTX_DONATE || this.ctx === CTX_BUILD) return;
    const h = this.humanOf(player);
    if (!h) return;
    this.flushRemoval();
    this.pendingRemoval = { h, n };
  }

  /** A removal no attack claimed (doomsday drain and similar). */
  private flushRemoval(): void {
    const p = this.pendingRemoval;
    this.pendingRemoval = null;
    if (p) this.add(p.h, F.lossDrain, p.n);
  }

  onCreateAttack(owner: any, attack: any): void {
    if (!this.attackPatched) {
      this.patchAttack(protoWith(attack, 'setTroops'));
      this.attackPatched = true;
    }
    this.init = attack;
    this.justReturned = null;
    const h = this.humanOf(owner);
    if (!h) return;
    const troops = attack.troops();
    const p = this.pendingRemoval;
    if (p && p.h === h && p.n === troops) {
      this.pendingRemoval = null;
      this.add(h, F.atkOut, troops);
      h.pool += troops;
      h.poolOps++;
      return;
    }
    const i = this.landings.findIndex(l => l.h === h && Math.abs(l.n - troops) < 1);
    if (i >= 0) {
      this.landings.splice(i, 1);
      return;
    }
    // Troops no removal explains: keep the pool honest so the audit can see it.
    h.pool += troops;
    h.poolOps++;
  }
  private attackPatched = false;

  onAttackTroops(attack: any, before: number, after: number): void {
    const d = before - after;
    const logic = this.pLogic;
    if (logic) {
      this.pLogic = null;
      const attacker = attack.attacker();
      const target = attack.target();
      const h = this.humanOf(attacker);
      const c = this.cls(target);
      if (h) {
        this.add(h, F.lossAtkN + c, d);
        this.add(h, F.tilesN + c, 1);
        h.pool -= d;
      }
      const isPlayer = target.isPlayer();
      const v = isPlayer ? this.humanOf(target) : undefined;
      if (v) {
        this.add(v, F.killDefN + this.cls(attacker), d);
        this.damageNation(attacker, v, 1, d);
      }
      this.pDef = isPlayer ? { attacker, target } : null;
      return;
    }
    if (d === 0) return;
    const h = this.humanOf(attack.attacker());
    if (this.pNuke) {
      this.pNuke = false;
      if (h) {
        this.add(h, F.lossNukeOut, d);
        h.pool -= d;
      }
      this.nukeHit(attack.attacker(), d, 0);
      return;
    }
    const init = this.init;
    if (init && d > 0 && (attack === init || attack.attacker() === init.target())) {
      this.clash(init.attacker(), init.target(), d);
      return;
    }
    if (init && attack === init) return; // absorbed an earlier attack of the same owner
    if (h && d > 0) {
      this.add(h, F.lossOther, d);
      h.pool -= d;
    }
  }

  /** Two opposing attacks cancel out: both sides lose the same troops. */
  private clash(a: any, b: any, d: number): void {
    for (const [me, other] of [[a, b], [b, a]]) {
      const h = this.humanOf(me);
      if (!h) continue;
      this.add(h, F.clashN + this.cls(other), d);
      this.damageNation(other, h, me === a ? 0 : 1, d);
      h.pool -= d;
    }
  }

  private onDefenderLoss(attacker: any, target: any, n: number): void {
    const v = this.humanOf(target);
    if (v) this.add(v, F.lossDefN + this.cls(attacker), n);
    const h = this.humanOf(attacker);
    if (h) {
      this.add(h, F.killAtkN + this.cls(target), n);
      this.damageNation(target, h, 0, n);
    }
  }

  onAttackDelete(attack: any): void {
    const h = this.humanOf(attack.attacker());
    const back = this.justReturned;
    if (h && back && back.h === h) {
      this.justReturned = null;
      const lost = attack.troops() - back.n;
      if (lost > 0) {
        this.add(h, F.lossRetreat, lost);
        h.pool -= lost;
      }
      return;
    }
    if (!h || this.init) return; // merged into, or cancelled by, the attack being created
    const rest = attack.troops();
    if (rest > 0) {
      this.add(h, F.lossOther, rest);
      h.pool -= rest;
    }
  }

  onUnitTroops(unit: any, before: number, after: number): void {
    const wasNuke = this.pNuke;
    this.pNuke = false;
    const d = before - after;
    if (d === 0) return;
    const h = this.humanOf(unit.owner());
    if (h) {
      this.add(h, wasNuke ? F.lossNukeOut : F.lossOther, d);
      h.pool -= d;
    }
    if (wasNuke) this.nukeHit(unit.owner(), d, 0);
  }

  // ---- Donations --------------------------------------------------------------------------

  onDonate(sender: any, recipient: any, troops: boolean, run: () => boolean): boolean {
    const h = this.humanOf(sender);
    const rh = recipient ? this.humanOf(recipient) : undefined;
    if (!h && !rh) return run();
    const bal = (p: any) => (troops ? p.troops() : num(p.gold()));
    const sBefore = bal(sender);
    const rBefore = bal(recipient);
    const max = troops ? Math.round(this.maxTroopsFn(recipient)) : 0;
    const flags = troops && rh ? this.flagsOf(rh, true) : 0;
    const prev = this.ctx;
    this.ctx = CTX_DONATE;
    let ok = false;
    try {
      ok = run();
    } finally {
      this.ctx = prev;
    }
    if (!ok) return ok;
    const amount = sBefore - bal(sender);
    if (h) {
      if (troops) this.add(h, F.trSent, amount);
      h.ev.push(
        troops
          ? [this.now, 't', this.actor(recipient), amount, rBefore, max, flags]
          : [this.now, 'g', this.actor(recipient), amount, rBefore, this.medianHumanGold()]
      );
    }
    if (rh) this.add(rh, troops ? F.trRecv : F.goldRecv, amount);
    return ok;
  }

  private medianHumanGold(): number {
    const g: number[] = [];
    for (const h of this.humans) if (h.player.isAlive()) g.push(num(h.player.gold()));
    if (g.length === 0) return 0;
    g.sort((a, b) => a - b);
    const m = g.length >> 1;
    return g.length % 2 ? g[m] : Math.round((g[m - 1] + g[m]) / 2);
  }

  // ---- Units ------------------------------------------------------------------------------

  onBuild(h: Human | undefined, unit: any, goldBefore: number, troopsBefore: number): void {
    if (!h) return;
    const code = this.code(unit);
    if (code === 'tr') {
      const n = troopsBefore - h.player.troops();
      this.add(h, F.boatOut, n);
      h.pool += n;
      h.poolOps++;
      const target = typeof unit.targetTile === 'function' ? unit.targetTile() : undefined;
      h.ev.push([this.now, 'o', n, target === undefined ? ACTOR_NONE : this.actor(this.game.owner(target))]);
    } else if (EVENT_UNITS.has(code) && code !== 'ts') {
      h.ev.push([this.now, 'b', code, goldBefore - num(h.player.gold())]);
    }
  }

  /**
   * One loss, one cause:
   *   c shells, n enemy nuke, f own or friendly nuke, q land taken from under it, i intercepted,
   *   x removed with no attacker (death of the owner, land lost to nobody).
   */
  beforeUnitDelete(unit: any, display?: boolean, destroyer?: any): (() => void) | null {
    const code = this.code(unit);
    const nuke = NUKE_CODES.has(code);
    if (!nuke && !EVENT_UNITS.has(code)) return null;
    const owner = unit.owner();
    const h = this.humanOf(owner);
    const troops = code === 'tr' ? unit.troops() : 0;

    if (display === false) {
      if (code !== 'tr' || !h) return null;
      const back = this.justReturned;
      this.justReturned = null;
      if (back && back.h === h) {
        const lost = troops - back.n;
        if (lost > 0) {
          this.add(h, F.lossRetreat, lost);
          h.pool -= lost;
        }
      } else {
        this.landings.push({ h, n: troops });
      }
      return null;
    }

    const k = destroyer ? this.humanOf(destroyer) : undefined;
    if (nuke) {
      if (!k) return null;
      const target = typeof unit.targetTile === 'function' ? unit.targetTile() : undefined;
      const guarded = target === undefined ? ACTOR_NONE : this.actor(this.game.owner(target));
      const ev = [this.now, 'I', code, this.actor(owner), guarded];
      return () => k.ev.push(ev);
    }
    if (h && troops > 0) {
      this.add(h, F.lossBoat, troops);
      h.pool -= troops;
    }
    if (!h && !k) return null;
    const cause =
      this.ctx === CTX_SHELL ? (destroyer ? 'c' : 'x')
        : destroyer ? (code === 'dp' && this.game.owner(unit.tile()) === destroyer ? 'q' : 'n')
          : display === true ? 'f' : 'x';
    const level = num(unit.level());
    const lost: Array<number | string> = [this.now, 'l', code, level, cause, destroyer ? this.actor(destroyer) : ACTOR_NONE, Math.round(troops)];
    const kill: Array<number | string> = [this.now, 'k', code, level, cause, this.actor(owner), Math.round(troops)];
    return () => {
      if (h) {
        h.ev.push(lost);
        if (cause === 'f') this.friendlyNuked.push({ h, ev: lost });
      }
      if (k) k.ev.push(kill);
    };
  }

  onCapture(unit: any, from: any, to: any): void {
    const code = this.code(unit);
    if (!EVENT_UNITS.has(code)) return;
    const a = this.humanOf(from);
    const b = this.humanOf(to);
    const level = num(unit.level());
    if (a) a.ev.push([this.now, 'p', code, level, this.actor(to)]);
    if (b) b.ev.push([this.now, 'c', code, level, this.actor(from)]);
    if (code === 'tr') {
      const n = unit.troops();
      if (a) a.pool -= n;
      if (b) b.pool += n;
    }
  }

  // ---- Nukes ------------------------------------------------------------------------------

  private nukeHit(player: any, troops: number, tiles: number): void {
    const last = this.nukeHits[this.nukeHits.length - 1];
    if (last && last.player === player) {
      last.troops += troops;
      last.tiles += tiles;
    } else {
      this.nukeHits.push({ player, troops, tiles });
    }
  }

  /** The engine reports the landing after applying the blast, so the buffered hits are this bomb's. */
  private onBombLand(p: any, target: any, code: string): void {
    this.pNuke = false;
    const h = this.humanOf(p);
    const by = this.actor(p);
    if (code !== 'mi') {
      for (const f of this.friendlyNuked) f.ev[5] = by;
      this.friendlyNuked.length = 0;
      if (h) {
        for (const hit of this.nukeHits) {
          const c = this.cls(hit.player);
          this.add(h, F.nukeTroopsN + c, hit.troops);
          this.add(h, F.nukeTilesN + c, hit.tiles);
          this.damageNation(hit.player, h, 2, hit.troops);
        }
      }
      this.nukeHits.length = 0;
    }
    if (h && code !== 'mw') h.ev.push([this.now, 'L', code, this.actor(target)]);
  }

  // ---- Deaths -----------------------------------------------------------------------------

  private onDeath(p: any, tick: number): void {
    const sid = p.smallID();
    const killer = this.lastConqueror.get(sid);
    const by = killer === undefined ? ACTOR_NONE
      : this.humanBySmall[killer]?.idx ?? this.nationBySmall[killer]?.idx ?? ACTOR_BOT;
    const h = this.humanBySmall[sid];
    if (h) {
      h.death ??= [tick, by];
      return;
    }
    const n = this.nationBySmall[sid];
    if (n) {
      n.death ??= [tick, by];
      return;
    }
    if (this.deadBots.has(sid)) return;
    this.deadBots.add(sid);
    const k = killer === undefined ? undefined : this.humanBySmall[killer];
    if (k) this.add(k, F.botKills, 1);
  }

  // ---- Per-tick driver --------------------------------------------------------------------

  beforeTick(): void {
    this.now = this.game.ticks();
  }

  intent(clientId: string): void {
    const h = this.humanByClient.get(clientId);
    if (h) this.add(h, F.intents, 1);
  }

  disconnect(clientId: string, off: boolean): void {
    const h = this.humanByClient.get(clientId);
    if (!h || h.disconnected === off) return;
    h.disconnected = off;
    h.ev.push([this.now, 'D', off ? 1 : 0]);
  }

  afterTick(): void {
    try {
      this.flushRemoval();
      for (const l of this.landings) {
        // Landed on ground its owner could no longer attack: the engine drops these troops.
        this.add(l.h, F.lossOther, l.n);
        l.h.pool -= l.n;
      }
      this.landings.length = 0;
      this.init = null;
      this.justReturned = null;
      this.pLogic = null;
      this.pDef = null;
      this.pNuke = false;
      this.regenFor = -1;

      if (!this.started) {
        if (this.game.inSpawnPhase()) return;
        this.start();
      }
      for (const h of this.humans) {
        const t = h.player.numTilesOwned();
        if (t > h.tilesMax) h.tilesMax = t;
      }
      if (this.now % SAMPLE_TICKS === 0) this.sample();
      if ((this.now + 1) % BUCKET_TICKS === 0) this.closeBucket();
    } catch (err) {
      this.fail('afterTick', err);
    }
  }

  private start(): void {
    this.started = true;
    this.indexPlayers();
    this.buckets = Math.floor(this.now / BUCKET_TICKS);
    for (const h of this.humans) {
      h.start = { tiles: h.player.numTilesOwned(), troops: h.player.troops(), gold: num(h.player.gold()) };
      // Regen and work income of this same tick are already in the opening balance.
      // Attacks sent in it are not part of any balance and stay.
      const kept = START_TICK_FLOWS.map(f => h.cur[F[f]]);
      h.cur.fill(0);
      START_TICK_FLOWS.forEach((f, i) => (h.cur[F[f]] = kept[i]));
      h.pool = this.fieldTroops(h);
    }
    for (const h of this.humans) for (const k of ['tiles', 'tilesMax', 'troops', 'max', 'gold'] as const) {
      for (let b = 0; b < this.buckets; b++) h.state[k].push(0);
    }
    for (const col of Object.values(this.global)) for (let b = 0; b < this.buckets; b++) col.push(0);
  }

  private fieldTroops(h: Human): number {
    let n = 0;
    for (const a of h.player.outgoingAttacks()) n += a.troops();
    for (const u of h.player.units(this.opts.UnitType.TransportShip)) n += u.troops();
    return n;
  }

  private flagsOf(h: Human, fresh = false): number {
    const boats = num(h.player.unitsOwned(this.opts.UnitType.TransportShip)) + num(h.player.unitsOwned(this.opts.UnitType.Warship));
    return (this.touchesNation(h, fresh) ? 1 : 0) | (boats > 0 ? 2 : 0) | (h.disconnected ? 4 : 0);
  }

  private refreshAliveNations(): number {
    let alive = 0;
    for (const n of this.nations) {
      if (n.smallId >= this.aliveNation.length) {
        const bigger = new Uint8Array(n.smallId * 2);
        bigger.set(this.aliveNation);
        this.aliveNation = bigger;
      }
      const a = n.player.isAlive() ? 1 : 0;
      this.aliveNation[n.smallId] = a;
      alive += a;
    }
    return alive;
  }

  private tileTouchesNation(tile: number): boolean {
    const n = this.map.neighbors4(tile, this.nbuf);
    for (let i = 0; i < n; i++) {
      const o = this.map.ownerID(this.nbuf[i]);
      if (o !== 0 && this.aliveNation[o] === 1) return true;
    }
    return false;
  }

  /** One walk over the player's border, starting from the tile that touched a nation last time. */
  private touchesNation(h: Human, fresh: boolean): boolean {
    if (h.contactTile >= 0 && this.map.ownerID(h.contactTile) === h.smallId && this.tileTouchesNation(h.contactTile)) {
      return (h.contact = true);
    }
    if (!fresh && h.contactWalkAt >= 0 && this.now - h.contactWalkAt < BORDER_WALK_TICKS) return h.contact;
    h.contactWalkAt = this.now;
    h.contactTile = -1;
    h.contact = false;
    for (const tile of h.player.borderTiles()) {
      if (this.tileTouchesNation(tile)) {
        h.contactTile = tile;
        h.contact = true;
        break;
      }
    }
    return h.contact;
  }

  private sample(): void {
    this.refreshAliveNations();
    for (const h of this.humans) {
      if (h.death || !h.player.isAlive()) continue;
      const want = Math.floor(this.now / SAMPLE_TICKS);
      while (h.fill.length < want) {
        h.fill.push(0);
        h.eff.push(0);
        h.flags.push(0);
      }
      const p = h.player;
      const max = this.maxTroopsFn(p);
      const troops = p.troops();
      const frac = max > 0 ? troops / max : 0;
      const atBest = Object.create(p);
      atBest.troops = () => 0.42 * max;
      const best = this.regenFn(atBest);
      const actual = this.regenFn(p);
      this.add(h, F.regenOpt, Math.max(0, best) * SAMPLE_TICKS);
      h.fill.push(Math.max(0, Math.min(200, Math.floor(frac * 200))));
      h.eff.push(best > 0 ? Math.max(0, Math.min(100, Math.round((actual / best) * 100))) : 100);
      h.flags.push(this.flagsOf(h));
    }
  }

  private closeBucket(): void {
    const b = this.buckets++;
    let hTiles = 0;
    let hAlive = 0;
    for (const h of this.humans) {
      const p = h.player;
      const tiles = p.numTilesOwned();
      hTiles += tiles;
      if (p.isAlive()) hAlive++;
      h.state.tiles.push(tiles);
      h.state.tilesMax.push(h.tilesMax);
      h.tilesMax = tiles;
      h.state.troops.push(p.troops());
      h.state.max.push(p.isAlive() ? Math.round(this.maxTroopsFn(p)) : 0);
      h.state.gold.push(num(p.gold()));
      for (let f = 0; f < h.cur.length; f++) {
        // Carry the rounding remainder so column sums stay exact.
        const v = Math.round(h.cur[f]);
        if (v === 0) continue;
        h.cur[f] -= v;
        const col = h.cols[f];
        while (col.length < b) col.push(0);
        col[b] = v;
      }
    }
    let nTiles = 0;
    let nTroops = 0;
    for (const n of this.nations) {
      nTiles += n.player.numTilesOwned();
      if (n.player.isAlive()) nTroops += n.player.troops();
    }
    let bTiles = 0;
    for (const p of this.bots) bTiles += p.numTilesOwned();
    const g = this.global;
    g.hTiles.push(hTiles);
    g.nTiles.push(nTiles);
    g.bTiles.push(bTiles);
    g.nTroops.push(Math.round(nTroops));
    g.nAlive.push(this.refreshAliveNations());
    g.hAlive.push(hAlive);
    g.medGold.push(this.medianHumanGold());
  }

  finish(): MatchFacts {
    if (this.started) {
      // The game can end on the tick a player falls, before the engine stamps the death.
      for (const p of [...this.humans.map(h => h.player), ...this.nations.map(n => n.player), ...this.bots]) {
        if (!p.isAlive() && this.lastConqueror.has(p.smallID())) this.onDeath(p, this.now);
      }
      if ((this.now + 1) % BUCKET_TICKS !== 0) this.closeBucket();
    }
    const b64 = (a: number[]) => Buffer.from(Uint8Array.from(a)).toString('base64');
    const actors: string[] = [];
    for (const h of this.humans) actors[h.idx] = 'H';
    for (const n of this.nations) actors[n.idx] = 'N';
    const startTick = this.started ? num(this.game.startTick ?? 0) : 0;
    return {
      v: FACTS_VERSION,
      game_id: this.opts.gameId,
      num_turns: this.opts.numTurns,
      duration_secs: this.opts.durationSecs,
      start_tick: startTick,
      immunity: num(this.cfg.spawnImmunityDuration()),
      bucket: BUCKET_TICKS,
      sample: SAMPLE_TICKS,
      land_tiles: this.landTiles,
      actors: actors.join(''),
      nations: this.nations.map(n => ({
        i: n.idx,
        name: String(n.player.name()),
        death: n.death,
        dmg: [...n.dmg].map(([i, d]) => [i, ...d.map(Math.round)])
      })),
      global: this.global,
      players: this.humans.filter(h => h.meta).map(h => {
        const flows: Record<string, number[]> = {};
        FLOWS.forEach((name, f) => {
          if (h.cols[f].length > 0) flows[name] = h.cols[f];
        });
        const out: PlayerFacts = {
          i: h.idx,
          public_id: h.meta!.publicId,
          start: h.start,
          death: h.death,
          flows,
          state: h.state,
          fill: b64(h.fill),
          eff: b64(h.eff),
          flags: b64(h.flags),
          ev: h.ev
        };
        if (typeof h.meta!.playerId === 'number') out.player_id = h.meta!.playerId;
        return out;
      })
    };
  }

  /**
   * Compare the ledger with the engine's own counters and balances. Returns every mismatch;
   * a match with mismatches must not be submitted as verified.
   */
  crossCheck(stats: Record<string, any>): string[] {
    const bad: string[] = [];
    for (const h of this.humans) {
      if (!h.clientId) continue;
      const s = stats[h.clientId] ?? {};
      const sum = (f: FlowName) => h.cols[F[f]].reduce((a, v) => a + v, 0) + h.cur[F[f]];
      const at = (arr: any, i: number) => num(Array.isArray(arr) ? arr[i] : 0);
      const eq = (what: string, mine: number, engine: number, tol = 0) => {
        if (Math.abs(mine - engine) > tol) bad.push(`${what} p${h.idx}: ledger ${Math.round(mine)} engine ${engine}`);
      };
      const g = s.gold;
      const loose = 1;
      eq('gold.war', sum('goldWar'), at(g, 1), loose);
      eq('gold.trade', sum('goldTrade'), at(g, 2), loose);
      eq('gold.steal', sum('goldSteal'), at(g, 3), loose);
      eq('gold.trainSelf', sum('goldTrainSelf'), at(g, 4), loose);
      eq('gold.trainOther', sum('goldTrainOther'), at(g, 5), loose);
      eq('gold.recv', sum('goldRecv'), at(g, 6), loose);
      const sent = sum('atkSentN') + sum('atkSentB') + sum('atkSentH') + sum('atkSentT');
      const attacks = h.poolOps + 2;
      eq('attacks.sent', sent - sum('atkCancel'), at(s.attacks, 0), attacks);
      eq('betrayals', h.ev.filter(e => e[1] === 'B').length, num(s.betrayals ?? 0));
      if (s.killedAt !== undefined && num(s.killedAt) !== h.death?.[0]) {
        bad.push(`killedAt p${h.idx}: ledger ${h.death?.[0]} engine ${num(s.killedAt)}`);
      }
      const units = { b: 0, k: 0, c: 0, lost: 0, trLost: 0, trKill: 0, N: 0, L: 0, I: 0 };
      const isStruct = (c: unknown) => c !== 'tr' && c !== 'ts';
      for (const e of h.ev) {
        if (e[1] === 'b') units.b++;
        else if (e[1] === 'k') isStruct(e[2]) ? units.k++ : e[2] === 'tr' && units.trKill++;
        else if (e[1] === 'c') isStruct(e[2]) && units.c++;
        else if (e[1] === 'p') isStruct(e[2]) && units.lost++;
        else if (e[1] === 'l') isStruct(e[2]) ? e[4] !== 'x' && e[4] !== 'f' && units.lost++ : e[2] === 'tr' && units.trLost++;
        else if (e[1] === 'N') units.N++;
        else if (e[1] === 'L') units.L++;
        else if (e[1] === 'I') units.I++;
      }
      const tot = (o: any, i: number) => Object.values(o ?? {}).reduce((a: number, v: any) => a + at(v, i), 0);
      eq('units.built', units.b, tot(s.units, 0));
      eq('units.destroyed', units.k, tot(s.units, 1));
      eq('units.captured', units.c, tot(s.units, 2));
      eq('units.lost', units.lost, tot(s.units, 3));
      eq('boats.killed', units.trKill, at(s.boats?.trans, 3));
      eq('boats.lost', units.trLost, at(s.boats?.trans, 4));
      eq('bombs.launched', units.N, tot(s.bombs, 0));
      eq('bombs.intercepted', units.I, tot(s.bombs, 2));

      if (!this.started) continue;
      const p = h.player;
      const troops = h.start.troops + sum('regen') - sum('regenNeg') + sum('trRecv') - sum('trSent') + sum('returned')
        - sum('lossDefN') - sum('lossDefB') - sum('lossDefH') - sum('atkOut') - sum('boatOut') - sum('lossNuke') - sum('lossDrain');
      eq('troops.balance', troops, p.troops(), loose);
      const gold = h.start.gold + sum('goldEarned') - sum('goldSent') - sum('goldSpent') - sum('goldLost');
      eq('gold.balance', gold, num(p.gold()), loose);
      eq('troops.field', h.pool, Math.round(this.fieldTroops(h)), attacks);
    }
    return bad;
  }
}
