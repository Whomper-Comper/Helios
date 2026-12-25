// HvN Elo v2 Headless Replay Telemetry Collector (AGPL-3.0; © OpenFront and Contributors).
// Implements all Section 1.4 & Section 5.3 per-tick and event telemetry hooks with exact
// engine growth-curve math, global donation netting, quality multipliers, 50/50 allied rail/trade
// credit, post-spawn-phase spawnkills, funneling, naval denial, and hoarding/feed tracking.

export interface CollectorPlayerMeta {
  clientId: string;
  publicId: string;
  playerId?: number;
  team: string;
}

export interface PlayerFeatureOutput {
  game_id: string;
  public_id: string;
  player_id?: number;
  is_afk: number;
  survival_secs: number;
  early_death_legit: number;
  troops_gen: number;
  troops_sent_net: number;
  troops_sent_qual: number;
  troops_recv: number;
  gold_gen: number;
  gold_sent_net: number;
  gold_sent_qual: number;
  gold_recv: number;
  allied_rail_gold: number;
  allied_trade_gold: number;
  nation_kills_milli: number;
  nation_spawnkills_milli: number;
  bot_kills: number;
  nation_troops_killed: number;
  tank_score: number;
  enemy_assets: number;
  naval_denial: number;
  warships_built: number;
  warship_effectiveness: number;
  net_enemy_nuke_dmg: number;
  sams_teammate: number;
  units_built: number;
  structures_fed_milli: number;
  peak_tiles: number;
  active_ticks: number;
  unbordered_cap_ticks: number;
  unbordered_regen_waste: number;
  killed_at: number | null;
  betrayals: number;
}

interface PendingClutch {
  donorClientId: string;
  recipientClientId: string;
  amount: number;
  baseQ: number;
  expiresAtTick: number;
}

interface PlayerAccumulator {
  meta: CollectorPlayerMeta;
  postSpawnIntents: number;
  disconnected: boolean;
  disconnectedBefore60s: boolean;
  alive: boolean;
  killedAt: number | null;
  earlyDeathLegit: boolean;
  lastActionTick: number;
  lastBoatTick: number;
  lastRecvTick: number;
  unborderedCapStreakTicks: number;

  troopsGen: number;
  troopsSentRaw: number;
  troopsSentWeightedSum: number;
  troopsRecvRaw: number;

  goldGen: number;
  goldSentRaw: number;
  goldSentWeightedSum: number;
  goldRecvRaw: number;

  alliedRailGold: number;
  alliedTradeGold: number;

  nationKills: number;
  nationSpawnkills: number;
  botKills: number;
  nationTroopsKilled: number;
  nationTroopsKilledDefending: number;
  ownTroopsLostDefending: number;
  enemyAssets: number;
  navalDenial: number;
  warshipsBuilt: number;
  warshipsDestroyed: number;
  warshipsLost: number;
  warshipTransportsSunk: number;
  warshipTradesRaided: number;
  netEnemyNukeDmg: number;
  samsTeammate: number;
  unitsBuilt: number;
  structuresFed: number;
  peakTiles: number;
  activeTicks: number;
  unborderedCapTicks: number;
  unborderedRegenWaste: number;
  betrayals: number;
}

const STRUCTURE_FEED_WEIGHTS: Record<string, number> = {
  city: 1.0,
  port: 1.2,
  factory: 1.2,
  silo: 1.5,
  missile_silo: 1.5,
  'missile silo': 1.5,
  sam: 1.0,
  sam_launcher: 1.0,
  'sam launcher': 1.0
};

/** Exact OpenFront maxTroops formula (Section 1.4.E.1). */
export function computeMaxTroops(tiles: number, cityLevelSum: number): number {
  const safeTiles = Math.max(0, tiles);
  const safeCities = Math.max(0, cityLevelSum);
  return 2 * (Math.pow(safeTiles, 0.6) * 1000 + 50_000) + safeCities * 250_000;
}

/** Exact OpenFront per-tick troop regeneration formula (Section 1.4.E.1). */
export function computeTroopRegen(troops: number, maxTroops: number): number {
  if (maxTroops <= 0) return 0;
  const clamped = Math.max(0, Math.min(troops, maxTroops));
  return (10 + 4 * Math.pow(clamped, 0.73)) * (1 - clamped / maxTroops);
}

export function computeOptimalRegen42(maxTroops: number): number {
  return computeTroopRegen(0.42 * maxTroops, maxTroops);
}

export class TelemetryCollector {
  readonly gameId: string;
  readonly spawnPhaseEnd: number;
  readonly numTurns: number;
  garbageTimeTick: number;

  private readonly players = new Map<string, PlayerAccumulator>();
  private readonly nationDamageLedger = new Map<string, Map<string, number>>();
  private readonly pendingClutches: PendingClutch[] = [];

  constructor(opts: {
    gameId: string;
    randomSpawn: boolean;
    numTurns: number;
    players: CollectorPlayerMeta[];
  }) {
    this.gameId = opts.gameId;
    // Exact OpenFront Spawn Phase (150 random / 300 fixed) + 50 ticks (5s) spawn immunity
    this.spawnPhaseEnd = (opts.randomSpawn ? 150 : 300) + 50;
    this.numTurns = Math.max(0, opts.numTurns);
    this.garbageTimeTick = Math.floor(0.85 * this.numTurns);

    for (const meta of opts.players) {
      this.players.set(meta.clientId, {
        meta,
        postSpawnIntents: 0,
        disconnected: false,
        disconnectedBefore60s: false,
        alive: true,
        killedAt: null,
        earlyDeathLegit: false,
        lastActionTick: 0,
        lastBoatTick: -9999,
        lastRecvTick: -9999,
        unborderedCapStreakTicks: 0,
        troopsGen: 0,
        troopsSentRaw: 0,
        troopsSentWeightedSum: 0,
        troopsRecvRaw: 0,
        goldGen: 0,
        goldSentRaw: 0,
        goldSentWeightedSum: 0,
        goldRecvRaw: 0,
        alliedRailGold: 0,
        alliedTradeGold: 0,
        nationKills: 0,
        nationSpawnkills: 0,
        botKills: 0,
        nationTroopsKilled: 0,
        nationTroopsKilledDefending: 0,
        ownTroopsLostDefending: 0,
        enemyAssets: 0,
        navalDenial: 0,
        warshipsBuilt: 0,
        warshipsDestroyed: 0,
        warshipsLost: 0,
        warshipTransportsSunk: 0,
        warshipTradesRaided: 0,
        netEnemyNukeDmg: 0,
        samsTeammate: 0,
        unitsBuilt: 0,
        structuresFed: 0,
        peakTiles: 0,
        activeTicks: 0,
        unborderedCapTicks: 0,
        unborderedRegenWaste: 0,
        betrayals: 0
      });
    }
  }

  private inEffectiveWindow(tick: number): boolean {
    return tick <= this.garbageTimeTick;
  }

  private isPositiveFrozen(acc: PlayerAccumulator): boolean {
    return acc.disconnected || !acc.alive;
  }

  /** Update global garbage-time cutoff T_eff (Section 1.1). */
  checkGarbageTime(tick: number, humanLandFraction: number, aliveAiNations: number): void {
    if (tick < this.garbageTimeTick) {
      if (humanLandFraction >= 0.70 || aliveAiNations < 2) {
        this.garbageTimeTick = tick;
      }
    }
  }

  recordIntent(clientId: string, tick: number): void {
    const acc = this.players.get(clientId);
    if (!acc) return;
    if (tick > this.spawnPhaseEnd) {
      acc.postSpawnIntents += 1;
    }
    acc.lastActionTick = tick;
    acc.unborderedCapStreakTicks = 0;
  }

  recordDisconnect(clientId: string, tick: number, disconnected: boolean): void {
    const acc = this.players.get(clientId);
    if (!acc) return;
    acc.disconnected = disconnected;
    if (disconnected && tick < 600) {
      acc.disconnectedBefore60s = true;
    }
  }

  recordBoatLaunch(clientId: string, tick: number): void {
    const acc = this.players.get(clientId);
    if (!acc || this.isPositiveFrozen(acc)) return;
    acc.lastBoatTick = tick;
    acc.lastActionTick = tick;
    acc.unborderedCapStreakTicks = 0;
  }

  recordGeneration(clientId: string, tick: number, troopsDelta: number, goldDelta: number, tiles: number): void {
    const acc = this.players.get(clientId);
    if (!acc || this.isPositiveFrozen(acc) || !this.inEffectiveWindow(tick)) return;
    if (troopsDelta > 0) acc.troopsGen += troopsDelta;
    if (goldDelta > 0) acc.goldGen += goldDelta;
    if (tiles > acc.peakTiles) acc.peakTiles = tiles;
  }

  /** Troop donation hook (DonateTroopExecution.ts) with q_cap, q_front, 300-tick clutch save & 20s relay exemption. */
  recordTroopDonation(opts: {
    tick: number;
    donorClientId: string;
    recipientClientId: string;
    amount: number;
    recipientTroops: number;
    recipientMaxTroops: number;
    recipientBordersNation: boolean;
    recipientHasNavalStrike: boolean;
  }): void {
    if (!this.inEffectiveWindow(opts.tick) || opts.amount <= 0) return;
    const donor = this.players.get(opts.donorClientId);
    const recip = this.players.get(opts.recipientClientId);
    if (!donor || !recip || donor === recip) return;
    if (this.isPositiveFrozen(donor)) return;

    donor.lastActionTick = opts.tick;
    donor.unborderedCapStreakTicks = 0;

    const capFrac = opts.recipientMaxTroops > 0
      ? opts.recipientTroops / opts.recipientMaxTroops
      : 0;
    const qCap = capFrac < 0.75
      ? 1.0
      : capFrac >= 0.95
        ? 0.20
        : 1.0 - ((capFrac - 0.75) / 0.20) * 0.80;

    const isFront = opts.recipientBordersNation || opts.recipientHasNavalStrike;
    const baseQFront = isFront ? 1.20 : 1.00;
    const baseQ = qCap * baseQFront;

    donor.troopsSentRaw += opts.amount;
    donor.troopsSentWeightedSum += opts.amount * baseQ;

    // Relay pass-through forwarding exemption (<= 20s = 200 ticks): do not double-penalize relay receivers
    const isRelayForward = opts.tick - donor.lastRecvTick <= 200;
    if (!isRelayForward) {
      recip.troopsRecvRaw += opts.amount;
    }
    recip.lastRecvTick = opts.tick;

    // Clutch Save bonus (+0.30 to reach 1.50) if bordering a Nation at < 25% troops and survives +300 ticks
    if (opts.recipientBordersNation && capFrac < 0.25) {
      this.pendingClutches.push({
        donorClientId: opts.donorClientId,
        recipientClientId: opts.recipientClientId,
        amount: opts.amount,
        baseQ: qCap * (1.50 - baseQFront),
        expiresAtTick: opts.tick + 300
      });
    }
  }

  /** Gold donation hook (DonateGoldExecution.ts) with poor-recipient multiplier M_poor. */
  recordGoldDonation(opts: {
    tick: number;
    donorClientId: string;
    recipientClientId: string;
    amount: number;
    recipientGold: number;
    medianHumanGold: number;
  }): void {
    if (!this.inEffectiveWindow(opts.tick) || opts.amount <= 0) return;
    const donor = this.players.get(opts.donorClientId);
    const recip = this.players.get(opts.recipientClientId);
    if (!donor || !recip || donor === recip) return;
    if (this.isPositiveFrozen(donor)) return;

    const mPoor = Math.max(0.5, Math.min(2.5, opts.medianHumanGold / Math.max(opts.recipientGold, 1)));
    donor.goldSentRaw += opts.amount;
    donor.goldSentWeightedSum += opts.amount * mPoor;
    recip.goldRecvRaw += opts.amount;
  }

  /** Cross-player intermediate rail stop 50/50 split (TrainExecution.ts / RailNetworkImpl.ts). */
  recordRailStop(opts: {
    tick: number;
    trainOwnerClientId: string;
    cityOwnerClientId: string;
    trainOwnerGoldEarned: number;
    cityOwnerGoldEarned: number;
    isDeadEndIsolated: boolean;
  }): void {
    if (!this.inEffectiveWindow(opts.tick) || opts.isDeadEndIsolated) return;
    if (opts.trainOwnerClientId === opts.cityOwnerClientId) return;
    const trainOwner = this.players.get(opts.trainOwnerClientId);
    const cityOwner = this.players.get(opts.cityOwnerClientId);
    if (!trainOwner || !cityOwner) return;

    if (!this.isPositiveFrozen(cityOwner) && opts.trainOwnerGoldEarned > 0) {
      cityOwner.alliedRailGold += 0.50 * opts.trainOwnerGoldEarned;
    }
    if (!this.isPositiveFrozen(trainOwner) && opts.cityOwnerGoldEarned > 0) {
      trainOwner.alliedRailGold += 0.50 * opts.cityOwnerGoldEarned;
    }
  }

  /** Direct external train revenue recorded by engine Stats.trainExternalTrade (50% credit). */
  recordAlliedRailGoldDirect(clientId: string, tick: number, goldEarned: number): void {
    if (!this.inEffectiveWindow(tick) || goldEarned <= 0) return;
    const acc = this.players.get(clientId);
    if (!acc || this.isPositiveFrozen(acc)) return;
    acc.alliedRailGold += 0.50 * goldEarned;
  }

  /** Allied trade ship payout (TradeShipExecution.ts / Stats.boatArriveTrade). */
  recordAlliedTradePayout(tick: number, portOwnerClientId: string, recipientClientId: string, goldDelivered: number): void {
    if (!this.inEffectiveWindow(tick) || goldDelivered <= 0) return;
    if (portOwnerClientId === recipientClientId) return;
    const portOwner = this.players.get(portOwnerClientId);
    if (!portOwner || this.isPositiveFrozen(portOwner)) return;
    portOwner.alliedTradeGold += goldDelivered;
  }

  /** Combat damage against AI Nations (AttackExecution.ts / Stats.attack). */
  recordNationCombat(opts: {
    tick: number;
    humanClientId: string;
    nationId: string;
    nationTroopsKilled: number;
    isDefending: boolean;
    ownTroopsLostDefending: number;
  }): void {
    const acc = this.players.get(opts.humanClientId);
    if (!acc || this.isPositiveFrozen(acc)) return;

    if (opts.nationTroopsKilled > 0) {
      acc.nationTroopsKilled += opts.nationTroopsKilled;
      let ledger = this.nationDamageLedger.get(opts.nationId);
      if (!ledger) {
        ledger = new Map();
        this.nationDamageLedger.set(opts.nationId, ledger);
      }
      ledger.set(opts.humanClientId, (ledger.get(opts.humanClientId) ?? 0) + opts.nationTroopsKilled);

      if (opts.isDefending) {
        acc.nationTroopsKilledDefending += opts.nationTroopsKilled;
      }
    }
    if (opts.isDefending && opts.ownTroopsLostDefending > 0) {
      acc.ownTroopsLostDefending += opts.ownTroopsLostDefending;
    }
  }

  /** Subtract cancelled attack troops from nation combat totals/ledger (Stats.attackCancel). */
  recordNationCombatCancel(humanClientId: string, nationId: string, troopsCancelled: number): void {
    if (troopsCancelled <= 0) return;
    const acc = this.players.get(humanClientId);
    if (!acc) return;
    acc.nationTroopsKilled = Math.max(0, acc.nationTroopsKilled - troopsCancelled);
    const ledger = this.nationDamageLedger.get(nationId);
    if (ledger) {
      const prev = ledger.get(humanClientId) ?? 0;
      const next = Math.max(0, prev - troopsCancelled);
      if (next > 0) ledger.set(humanClientId, next);
      else ledger.delete(humanClientId);
    }
  }

  /** Nation conquest with post-spawn-phase spawnkill window and damage-share splits (Section 1.4.C.1). */
  recordNationConquest(tick: number, nationId: string, conquerorClientId: string): void {
    const ledger = this.nationDamageLedger.get(nationId);
    const isSpawnkill = tick <= this.spawnPhaseEnd + 300;

    let totalDmg = 0;
    if (ledger) {
      for (const dmg of ledger.values()) totalDmg += dmg;
    }

    if (isSpawnkill) {
      const qualifying: Array<[string, number]> = [];
      if (ledger && totalDmg > 0) {
        for (const [cid, dmg] of ledger.entries()) {
          if (dmg / totalDmg > 0.25) qualifying.push([cid, dmg]);
        }
      }
      if (qualifying.length >= 2) {
        const qSum = qualifying.reduce((s, [, d]) => s + d, 0);
        for (const [cid, dmg] of qualifying) {
          const acc = this.players.get(cid);
          if (acc) acc.nationSpawnkills += dmg / qSum;
        }
      } else {
        const acc = this.players.get(conquerorClientId);
        if (acc) acc.nationSpawnkills += 1.0;
      }
    } else {
      const conqAcc = this.players.get(conquerorClientId);
      if (ledger && totalDmg > 0) {
        if (conqAcc) conqAcc.nationKills += 0.60;
        for (const [cid, dmg] of ledger.entries()) {
          const acc = this.players.get(cid);
          if (acc) acc.nationKills += 0.40 * (dmg / totalDmg);
        }
      } else if (conqAcc) {
        conqAcc.nationKills += 1.0;
      }
    }
    this.nationDamageLedger.delete(nationId);
  }

  recordBotConquest(clientId: string): void {
    const acc = this.players.get(clientId);
    if (acc && !this.isPositiveFrozen(acc)) acc.botKills += 1;
  }

  recordUnitBuilt(clientId: string): void {
    const acc = this.players.get(clientId);
    if (acc && !this.isPositiveFrozen(acc)) acc.unitsBuilt += 1;
  }

  recordEnemyAssetDestroyed(clientId: string, value = 1): void {
    const acc = this.players.get(clientId);
    if (acc && !this.isPositiveFrozen(acc) && value > 0) acc.enemyAssets += value;
  }

  recordNavalDenial(clientId: string, value: number): void {
    const acc = this.players.get(clientId);
    if (acc && !this.isPositiveFrozen(acc) && value > 0) acc.navalDenial += value;
  }

  /** Record a warship constructed/deployed by a human player (WarshipExecution.ts). */
  recordWarshipBuilt(clientId: string, tick: number): void {
    const acc = this.players.get(clientId);
    if (!acc || this.isPositiveFrozen(acc)) return;
    acc.warshipsBuilt += 1;
    acc.unitsBuilt += 1;
    acc.lastBoatTick = tick;
    acc.lastActionTick = tick;
    acc.unborderedCapStreakTicks = 0;
  }

  /** Record warship combat effectiveness: enemy warships/transports sunk, trades raided, or own warship lost. */
  recordWarshipCombat(opts: {
    clientId: string;
    tick: number;
    enemyWarshipSunk?: number;
    enemyTransportSunk?: number;
    enemyTradeRaided?: number;
    ownWarshipLost?: number;
  }): void {
    const acc = this.players.get(opts.clientId);
    if (!acc) return;
    if (opts.ownWarshipLost && opts.ownWarshipLost > 0) {
      acc.warshipsLost += opts.ownWarshipLost;
    }
    if (this.isPositiveFrozen(acc) || !this.inEffectiveWindow(opts.tick)) return;
    if (opts.enemyWarshipSunk && opts.enemyWarshipSunk > 0) {
      acc.warshipsDestroyed += opts.enemyWarshipSunk;
    }
    if (opts.enemyTransportSunk && opts.enemyTransportSunk > 0) {
      acc.warshipTransportsSunk += opts.enemyTransportSunk;
    }
    if (opts.enemyTradeRaided && opts.enemyTradeRaided > 0) {
      acc.warshipTradesRaided += opts.enemyTradeRaided;
    }
  }

  recordNukeDamage(clientId: string, enemyDmg: number, friendlyFireDmg = 0): void {
    const acc = this.players.get(clientId);
    if (!acc || this.isPositiveFrozen(acc)) return;
    acc.netEnemyNukeDmg += enemyDmg - friendlyFireDmg;
  }

  recordTeammateNukeIntercepted(clientId: string, count = 1): void {
    const acc = this.players.get(clientId);
    if (acc && !this.isPositiveFrozen(acc) && count > 0) acc.samsTeammate += count;
  }

  recordStructureCapturedByNation(ownerClientId: string, structureType: string): void {
    const acc = this.players.get(ownerClientId);
    if (!acc) return;
    const weight = STRUCTURE_FEED_WEIGHTS[structureType.toLowerCase()] ?? 1.0;
    acc.structuresFed += weight;
  }

  recordBetrayal(clientId: string): void {
    const acc = this.players.get(clientId);
    if (acc) acc.betrayals += 1;
  }

  recordPlayerEliminated(clientId: string, tick: number, defendingOrOutnumbered: boolean): void {
    const acc = this.players.get(clientId);
    if (!acc) return;
    acc.alive = false;
    acc.killedAt = tick;
    acc.earlyDeathLegit = defendingOrOutnumbered;
  }

  /** Resolve matured clutch saves cheaply (can run even when sampleTick10 is outside cap window). */
  resolveMaturedClutches(tick: number): void {
    for (let i = this.pendingClutches.length - 1; i >= 0; i--) {
      const c = this.pendingClutches[i];
      if (tick >= c.expiresAtTick) {
        const recip = this.players.get(c.recipientClientId);
        const donor = this.players.get(c.donorClientId);
        if (recip && recip.alive && donor) {
          donor.troopsSentWeightedSum += c.amount * c.baseQ;
        }
        this.pendingClutches.splice(i, 1);
      }
    }
  }

  /**
   * 10-tick (1s) unbordered cap & growth-curve regen-waste sampler (Section 1.4.E.1).
   */
  sampleTick10(tick: number, snapshots: Array<{
    clientId: string;
    troops: number;
    tiles: number;
    cityLevelSum: number;
    bordersAliveNation: boolean;
    hasActiveNavalStrike: boolean;
  }>): void {
    this.resolveMaturedClutches(tick);

    if (tick < this.spawnPhaseEnd + 300 || !this.inEffectiveWindow(tick)) {
      return;
    }

    // Single-pass check if all enemy-bordering human allies are >= 95% cap (global exemption)
    let frontlineCount = 0;
    let allFrontlineCapped = true;
    for (let i = 0; i < snapshots.length; i++) {
      const s = snapshots[i];
      if (!s.bordersAliveNation) continue;
      frontlineCount += 1;
      const maxT = computeMaxTroops(s.tiles, s.cityLevelSum);
      if (!(maxT > 0 && s.troops / maxT >= 0.95)) {
        allFrontlineCapped = false;
      }
    }
    const globalFrontlineExempt = frontlineCount > 0 && allFrontlineCapped;

    for (let i = 0; i < snapshots.length; i++) {
      const s = snapshots[i];
      const acc = this.players.get(s.clientId);
      if (!acc || !acc.alive || acc.disconnected) continue;
      acc.activeTicks += 10;

      const maxT = computeMaxTroops(s.tiles, s.cityLevelSum);
      if (maxT <= 0) continue;
      const frac = s.troops / maxT;

      const isNavalExempt = s.hasActiveNavalStrike || (tick - acc.lastBoatTick <= 300);
      const isRelayExempt = tick - acc.lastRecvTick <= 200;
      if (s.bordersAliveNation || isNavalExempt || isRelayExempt || globalFrontlineExempt) {
        acc.unborderedCapStreakTicks = 0;
        continue;
      }

      // Hard Cap: >= 95% maxTroops strictly after 15s (150 ticks) continuous grace period
      if (frac >= 0.95) {
        acc.unborderedCapStreakTicks += 10;
        if (acc.unborderedCapStreakTicks > 150) {
          acc.unborderedCapTicks += 10;
        }
      } else {
        acc.unborderedCapStreakTicks = 0;
      }

      // Soft Regen Waste: > 75% maxTroops vs 42% peak regen over 10 ticks
      if (frac > 0.75) {
        const opt = computeOptimalRegen42(maxT);
        const actual = computeTroopRegen(s.troops, maxT);
        acc.unborderedRegenWaste += Math.max(0, opt - actual) * 10;
      }
    }
  }

  /** Finalize normalized `player_features` rows for SQLite batch commit. */
  finalize(durationSecs: number): PlayerFeatureOutput[] {
    const out: PlayerFeatureOutput[] = [];
    for (const acc of this.players.values()) {
      const isAfk = acc.postSpawnIntents === 0 || acc.disconnectedBefore60s ? 1 : 0;
      const survivalSecs = acc.killedAt !== null && this.numTurns > 0
        ? Math.round((acc.killedAt / this.numTurns) * durationSecs)
        : durationSecs;

      const troopsSentNet = Math.max(0, acc.troopsSentRaw - acc.troopsRecvRaw);
      const meanQTroop = acc.troopsSentRaw > 0 ? acc.troopsSentWeightedSum / acc.troopsSentRaw : 0;
      const troopsSentQual = Math.round(troopsSentNet * meanQTroop);

      const goldSentNet = Math.max(0, acc.goldSentRaw - acc.goldRecvRaw);
      const meanQGold = acc.goldSentRaw > 0 ? acc.goldSentWeightedSum / acc.goldSentRaw : 0;
      const goldSentQual = Math.round(goldSentNet * meanQGold);

      const tankScore = Math.round(
        acc.nationTroopsKilledDefending *
          Math.min(2.5, acc.nationTroopsKilledDefending / (acc.ownTroopsLostDefending + 1))
      );

      let warshipEffectiveness = 0;
      if (acc.warshipsBuilt > 0) {
        const rawImpact =
          2.0 * acc.warshipsDestroyed +
          1.5 * acc.warshipTransportsSunk +
          0.5 * acc.warshipTradesRaided;
        if (rawImpact > 0) {
          const eff = Math.min(2.5, rawImpact / (acc.warshipsLost + 1));
          const effFactor = 0.5 + 0.5 * (eff / 2.5);
          warshipEffectiveness = Math.round(
            rawImpact * effFactor + 0.25 * Math.min(acc.warshipsBuilt, rawImpact)
          );
        }
      }

      const row: PlayerFeatureOutput = {
        game_id: this.gameId,
        public_id: acc.meta.publicId,
        is_afk: isAfk,
        survival_secs: Math.max(0, survivalSecs),
        early_death_legit: acc.earlyDeathLegit ? 1 : 0,
        troops_gen: Math.round(acc.troopsGen),
        troops_sent_net: Math.round(troopsSentNet),
        troops_sent_qual: troopsSentQual,
        troops_recv: Math.round(acc.troopsRecvRaw),
        gold_gen: Math.round(acc.goldGen),
        gold_sent_net: Math.round(goldSentNet),
        gold_sent_qual: goldSentQual,
        gold_recv: Math.round(acc.goldRecvRaw),
        allied_rail_gold: Math.round(acc.alliedRailGold),
        allied_trade_gold: Math.round(acc.alliedTradeGold),
        nation_kills_milli: Math.round(acc.nationKills * 1000),
        nation_spawnkills_milli: Math.round(acc.nationSpawnkills * 1000),
        bot_kills: Math.round(acc.botKills),
        nation_troops_killed: Math.round(acc.nationTroopsKilled),
        tank_score: tankScore,
        enemy_assets: Math.round(acc.enemyAssets),
        naval_denial: Math.round(acc.navalDenial),
        warships_built: Math.round(acc.warshipsBuilt),
        warship_effectiveness: warshipEffectiveness,
        net_enemy_nuke_dmg: Math.round(acc.netEnemyNukeDmg),
        sams_teammate: Math.round(acc.samsTeammate),
        units_built: Math.round(acc.unitsBuilt),
        structures_fed_milli: Math.round(acc.structuresFed * 1000),
        peak_tiles: Math.round(acc.peakTiles),
        active_ticks: Math.round(acc.activeTicks),
        unbordered_cap_ticks: Math.round(acc.unborderedCapTicks),
        unbordered_regen_waste: Math.round(acc.unborderedRegenWaste),
        killed_at: acc.killedAt,
        betrayals: acc.betrayals
      };
      if (typeof acc.meta.playerId === 'number') {
        row.player_id = acc.meta.playerId;
      }
      out.push(row);
    }
    return out;
  }
}
