//! Telemetry v3: raw replay facts recorded by the workers, and the only place where rating
//! features are derived from them.
//!
//! A worker reports what the engine did (`worker/replay-facts.ts`). It never sends a feature, so a
//! formula change here is a quick `--rederive-features` run and not another re-simulation.
//! `docs/TELEMETRY.md` lists every fact and feature with its meaning and the check that proves it.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::elo_v2::PlayerFeatureRow;

/// Lowest telemetry version the server accepts from workers and uses for ratings.
pub const TELEMETRY_VERSION: i64 = 3;

/// Actor index of tribes (bots). Unowned land is -2.
#[cfg(test)]
const ACTOR_BOT: i64 = -1;

const BUCKET: i64 = 100;
const SAMPLE: i64 = 10;
/// Fraction of the match after which positive stats stop counting, at the latest.
const GARBAGE_TIME_FRACTION: f64 = 0.85;
/// Human share of the land from which the match counts as decided.
const DECIDED_LAND_SHARE: f64 = 0.70;
/// A nation that dies this soon after spawn immunity ends counts as a spawnkill.
const SPAWNKILL_TICKS: i64 = 300;
const RELAY_TICKS: i64 = 200;
const NAVAL_TICKS: i64 = 300;
const CLUTCH_TICKS: i64 = 300;
const CAP_GRACE_TICKS: i64 = 150;
/// Nuked teammates' troops that cost one asset point, the value of one destroyed structure level.
const NUKED_TROOPS_PER_ASSET: f64 = 100_000.0;
/// Asset points per nation ship, however it was sunk. A warship costs about as much as a structure
/// level; a transport carries about 13,000 troops.
const WARSHIP_POINTS: f64 = 1.0;
const TRANSPORT_POINTS: f64 = 0.25;
const TRADE_SHIP_POINTS: f64 = 0.5;

/// On a split-start map a full army is only held against players while at least this many connected
/// humans touch a living nation.
const SPLIT_START_MIN_FRONTS: usize = 3;
/// Maps where OpenFront gives two teams their own spawn areas (`teamGameSpawnAreas` with 2 teams),
/// often called Nuke Wars maps. Armies there wait behind water with nobody to attack or feed.
const SPLIT_START_MAPS: [&str; 27] = [
    "Aegean",
    "Bab el-Mandeb Strait",
    "Baikal",
    "Baikal Nuke Wars",
    "Bering Sea",
    "Bering Strait",
    "Bosphorus Straits",
    "Brahmaputra",
    "Caspian Sea",
    "Chopping Block",
    "Conakry",
    "Falkland Islands",
    "Four Islands",
    "Korea",
    "Labyrinth",
    "Luna",
    "Madagascar",
    "New Zealand",
    "Pluto",
    "Rio de Janeiro",
    "Strait of Gibraltar",
    "Strait of Hormuz",
    "Surrounded",
    "Taiwan Strait",
    "Traders Dream",
    "Vietnam",
    "Warship Warship",
];

const FLAG_FRONT: u8 = 1;
const FLAG_NAVAL: u8 = 2;
const FLAG_OFFLINE: u8 = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cell {
    Int(i64),
    Text(String),
}

/// `[tick, kind, ...]`; the layout per kind is in `docs/TELEMETRY.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Event(pub Vec<Cell>);

impl Event {
    fn int(&self, i: usize) -> i64 {
        match self.0.get(i) {
            Some(Cell::Int(v)) => *v,
            _ => 0,
        }
    }
    fn text(&self, i: usize) -> &str {
        match self.0.get(i) {
            Some(Cell::Text(s)) => s,
            _ => "",
        }
    }
    fn tick(&self) -> i64 {
        self.int(0)
    }
    fn kind(&self) -> &str {
        self.text(1)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StartFacts {
    pub tiles: i64,
    pub troops: i64,
    pub gold: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateFacts {
    pub tiles: Vec<i64>,
    pub tiles_max: Vec<i64>,
    pub troops: Vec<i64>,
    pub max: Vec<i64>,
    pub gold: Vec<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerFacts {
    /// Actor index; other players' events refer to it.
    pub i: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub public_id: String,
    pub start: StartFacts,
    /// `[tick, killer actor]`
    pub death: Option<(i64, i64)>,
    pub flows: BTreeMap<String, Vec<i64>>,
    pub state: StateFacts,
    pub fill: String,
    pub eff: String,
    pub flags: String,
    pub ev: Vec<Event>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NationFacts {
    pub i: i64,
    pub name: String,
    pub death: Option<(i64, i64)>,
    /// `[human actor, troops killed attacking, defending, by nukes]`
    pub dmg: Vec<(i64, i64, i64, i64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MatchFacts {
    pub v: i64,
    pub game_id: String,
    pub num_turns: i64,
    pub duration_secs: i64,
    pub start_tick: i64,
    pub immunity: i64,
    pub bucket: i64,
    pub sample: i64,
    pub land_tiles: i64,
    pub actors: String,
    pub nations: Vec<NationFacts>,
    pub global: BTreeMap<String, Vec<i64>>,
    #[serde(default)]
    pub players: Vec<PlayerFacts>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Derived {
    pub spawn_phase_end: i64,
    pub garbage_time_tick: i64,
    pub features: Vec<PlayerFeatureRow>,
}

/// Gzip a value as JSON for storage.
pub fn pack<T: Serialize>(value: &T) -> std::io::Result<Vec<u8>> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
    enc.write_all(&serde_json::to_vec(value)?)?;
    enc.finish()
}

pub fn unpack<T: for<'de> Deserialize<'de>>(data: &[u8]) -> std::io::Result<T> {
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(data).read_to_end(&mut raw)?;
    Ok(serde_json::from_slice(&raw)?)
}

fn bytes(b64: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("bad sample bytes: {e}"))
}

fn total(col: Option<&Vec<i64>>) -> i64 {
    col.map_or(0, |c| c.iter().sum())
}

impl PlayerFacts {
    fn flow(&self, name: &str) -> i64 {
        total(self.flows.get(name))
    }
}

/// Server-side integrity checks. The worker already compared the facts with the engine's own
/// counters; this catches a broken, truncated or tampered submission before it is stored.
pub fn validate(f: &MatchFacts, game_id: &str) -> Result<(), String> {
    if f.v != TELEMETRY_VERSION {
        return Err(format!("facts version {} is not {TELEMETRY_VERSION}", f.v));
    }
    if f.game_id != game_id {
        return Err("facts belong to another match".into());
    }
    if f.bucket != BUCKET || f.sample != SAMPLE || f.num_turns <= 0 || f.duration_secs < 0 {
        return Err("bad facts header".into());
    }
    if f.players.is_empty() {
        return Err("no players".into());
    }
    let n = f.actors.len() as i64;
    let mut ids: Vec<&str> = f.players.iter().map(|p| p.public_id.as_str()).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) || ids[0].is_empty() {
        return Err("missing or duplicate player id".into());
    }
    let buckets = f.players[0].state.troops.len();
    if buckets as i64 > f.num_turns / BUCKET + 1 {
        return Err("more buckets than turns".into());
    }
    if f.global.values().any(|c| c.len() != buckets) {
        return Err("global columns have different lengths".into());
    }
    for p in &f.players {
        let who = p.i;
        let is_human = usize::try_from(p.i)
            .ok()
            .and_then(|i| f.actors.as_bytes().get(i))
            .is_some_and(|c| *c == b'H');
        if p.i < 0 || p.i >= n || !is_human {
            return Err(format!("p{who}: not a human actor"));
        }
        if p.death.is_some_and(|(t, _)| t < 0 || t > f.num_turns) {
            return Err(format!("p{who}: death outside the match"));
        }
        let s = &p.state;
        if [&s.tiles, &s.tiles_max, &s.troops, &s.max, &s.gold]
            .iter()
            .any(|c| c.len() != buckets)
        {
            return Err(format!("p{who}: state columns have different lengths"));
        }
        for (name, col) in &p.flows {
            if col.len() > buckets || col.iter().any(|v| *v < 0) {
                return Err(format!("p{who}: bad flow {name}"));
            }
        }
        let samples = bytes(&p.fill)?.len();
        if bytes(&p.eff)?.len() != samples || bytes(&p.flags)?.len() != samples {
            return Err(format!("p{who}: sample columns have different lengths"));
        }
        if buckets == 0 {
            continue; // ended during the spawn phase
        }
        // Books must balance. Every column is rounded once, so allow one unit per term.
        let troops = p.start.troops + p.flow("regen") + p.flow("trRecv") + p.flow("returned")
            - p.flow("regenNeg")
            - p.flow("trSent")
            - p.flow("lossDefN")
            - p.flow("lossDefB")
            - p.flow("lossDefH")
            - p.flow("atkOut")
            - p.flow("boatOut")
            - p.flow("lossNuke")
            - p.flow("lossDrain");
        if (troops - s.troops[buckets - 1]).abs() > 16 {
            return Err(format!(
                "p{who}: troops do not balance ({troops} vs {})",
                s.troops[buckets - 1]
            ));
        }
        let gold = p.start.gold + p.flow("goldEarned")
            - p.flow("goldSent")
            - p.flow("goldSpent")
            - p.flow("goldLost");
        if (gold - s.gold[buckets - 1]).abs() > 8 {
            return Err(format!(
                "p{who}: gold does not balance ({gold} vs {})",
                s.gold[buckets - 1]
            ));
        }
        let sources: i64 = [
            "goldWork",
            "goldWar",
            "goldTrade",
            "goldSteal",
            "goldTrainSelf",
            "goldTrainOther",
            "goldRecv",
        ]
        .iter()
        .map(|k| p.flow(k))
        .sum();
        if sources > p.flow("goldEarned") + 16 {
            return Err(format!("p{who}: gold sources exceed gold earned"));
        }
    }
    // Matches can end during the spawn phase, before anyone has troops to grow.
    // Humans who never spawned have no land, so nothing to grow either.
    let anyone_spawned = f
        .players
        .iter()
        .any(|p| p.state.tiles_max.iter().any(|&t| t > 0));
    if anyone_spawned
        && f.num_turns > f.start_tick + f.bucket
        && f.players.iter().all(|p| p.flow("regen") == 0)
    {
        return Err("no player generated any troops".into());
    }
    Ok(())
}

/// Last tick whose positive stats count: humans hold most of the land, the last nation has fallen
/// (if there ever were two), or 85% of the match has passed. A single nation left does not decide a
/// match: in small lobbies that happens seconds after the start.
fn garbage_time(f: &MatchFacts) -> i64 {
    let limit = (GARBAGE_TIME_FRACTION * f.num_turns as f64 / BUCKET as f64).round() as i64;
    let empty = Vec::new();
    let land = f.global.get("hTiles").unwrap_or(&empty);
    let alive = f.global.get("nAlive").unwrap_or(&empty);
    let mut had_two = false;
    for (b, (&h, &n)) in land.iter().zip(alive.iter()).enumerate() {
        let end = (b as i64 + 1) * BUCKET;
        // `nAlive` is one sample per bucket, so a nation can fall before it is ever counted there.
        let fallen = f
            .nations
            .iter()
            .filter_map(|x| x.death)
            .filter(|&(tick, _)| tick > f.start_tick && tick < end)
            .count() as i64;
        had_two |= n + fallen >= 2;
        if end <= f.start_tick {
            continue;
        }
        let decided = f.land_tiles > 0 && h as f64 >= DECIDED_LAND_SHARE * f.land_tiles as f64;
        if decided || (had_two && n == 0) {
            return end.min(limit.max(1) * BUCKET);
        }
    }
    limit.max(1) * BUCKET
}

fn structure_feed_weight(code: &str) -> Option<f64> {
    match code {
        "ci" | "sa" | "dp" => Some(1.0),
        "po" | "fa" => Some(1.2),
        "si" => Some(1.5),
        _ => None,
    }
}

fn is_structure(code: &str) -> bool {
    structure_feed_weight(code).is_some()
}

/// Per-player view with the decoded samples and offline periods.
struct View<'a> {
    p: &'a PlayerFacts,
    offline: Vec<(i64, i64)>,
    fill: Vec<u8>,
    eff: Vec<u8>,
    flags: Vec<u8>,
}

impl View<'_> {
    fn is_offline(&self, tick: i64) -> bool {
        self.offline.iter().any(|&(a, b)| tick >= a && tick < b)
    }
    /// Sum of a flow before `until`, without the time the player was disconnected.
    fn sum(&self, name: &str, until: i64) -> i64 {
        self.p.flows.get(name).map_or(0, |col| {
            col.iter()
                .enumerate()
                .take_while(|(b, _)| (*b as i64) * BUCKET < until)
                .filter(|(b, _)| !self.is_offline(*b as i64 * BUCKET + BUCKET / 2))
                .map(|(_, v)| *v)
                .sum()
        })
    }
    fn events<'e>(&'e self, kind: &'e str) -> impl Iterator<Item = &'e Event> + 'e {
        self.p.ev.iter().filter(move |e| e.kind() == kind)
    }
    /// Events that may earn credit: before garbage time and while connected.
    fn credited<'e>(&'e self, kind: &'e str, until: i64) -> impl Iterator<Item = &'e Event> + 'e {
        self.events(kind)
            .filter(move |e| e.tick() < until && !self.is_offline(e.tick()))
    }
    fn alive_at(&self, tick: i64) -> bool {
        self.p.death.is_none_or(|(t, _)| t > tick)
    }
}

#[derive(Default, Clone)]
struct Giving {
    troops_raw: f64,
    troops_weighted: f64,
    troops_recv: f64,
    gold_raw: f64,
    gold_weighted: f64,
    gold_recv: f64,
}

/// Donation quality (cap, front, clutch, need, land-share timeliness) and net giving across the whole lobby.
fn donations(
    views: &[View],
    by_actor: &HashMap<i64, usize>,
    until: i64,
    land_tiles: i64,
    h_tiles: &[i64],
) -> (Vec<Giving>, Vec<Vec<i64>>) {
    let mut out = vec![Giving::default(); views.len()];
    let mut received_at: Vec<Vec<i64>> = vec![Vec::new(); views.len()];
    let mut all: Vec<(i64, usize, &Event)> = Vec::new();
    for (d, v) in views.iter().enumerate() {
        all.extend(v.events("t").chain(v.events("g")).map(|e| (e.tick(), d, e)));
    }
    all.sort_by_key(|(t, d, _)| (*t, *d));
    for (tick, d, e) in all {
        let Some(&r) = by_actor.get(&e.int(2)) else {
            continue;
        };
        let amount = e.int(3) as f64;
        let before = e.int(4) as f64;
        let troops = e.kind() == "t";
        if amount <= 0.0 || r == d {
            continue;
        }
        let counts = tick < until && !views[d].is_offline(tick);
        if counts {
            let land_share = if land_tiles <= 0 || tick < BUCKET {
                0.0
            } else {
                let prev_b = usize::try_from(tick / BUCKET - 1).unwrap_or(0);
                let h = h_tiles.get(prev_b).copied().unwrap_or(0).max(0);
                h as f64 / land_tiles as f64
            };
            let land_factor =
                1.0 - 0.75 * ((land_share - 0.30) / (DECIDED_LAND_SHARE - 0.30)).clamp(0.0, 1.0);
            if troops {
                let max = e.int(5) as f64;
                let fill = if max > 0.0 { before / max } else { 0.0 };
                let cap = if fill < 0.75 {
                    1.0
                } else if fill >= 0.95 {
                    0.20
                } else {
                    1.0 - (fill - 0.75) / 0.20 * 0.80
                };
                let flags = e.int(6) as u8;
                let front = if flags & (FLAG_FRONT | FLAG_NAVAL) != 0 {
                    1.20
                } else {
                    1.0
                };
                let mut quality = cap * front;
                if flags & FLAG_FRONT != 0 && fill < 0.25 && views[r].alive_at(tick + CLUTCH_TICKS)
                {
                    quality = cap * 1.50;
                }
                out[d].troops_raw += amount;
                out[d].troops_weighted += amount * quality * land_factor;
                // Passing received troops on is not a gift from the middleman to the last player.
                let relay = received_at[d]
                    .last()
                    .is_some_and(|t| tick - t <= RELAY_TICKS);
                if !relay {
                    out[r].troops_recv += amount;
                }
            } else {
                let need = (e.int(5) as f64 / before.max(1.0)).clamp(0.5, 2.5);
                out[d].gold_raw += amount;
                out[d].gold_weighted += amount * need * land_factor;
                out[r].gold_recv += amount;
            }
        }
        if troops {
            received_at[r].push(tick);
        }
    }
    (out, received_at)
}

/// `(kills, spawnkills)` per player: 60% to the conqueror and 40% by damage, or a fair split of an
/// early kill between everyone who did more than a quarter of the damage.
fn nation_kills(
    f: &MatchFacts,
    by_actor: &HashMap<i64, usize>,
    opening_end: i64,
) -> Vec<(f64, f64)> {
    let mut out = vec![(0.0, 0.0); f.players.len()];
    for n in &f.nations {
        let Some((tick, killer)) = n.death else {
            continue;
        };
        let conqueror = by_actor.get(&killer).copied();
        let dmg: Vec<(Option<usize>, f64)> = n
            .dmg
            .iter()
            .map(|&(who, a, d, nuke)| (by_actor.get(&who).copied(), (a + d + nuke) as f64))
            .filter(|(_, v)| *v > 0.0)
            .collect();
        let sum: f64 = dmg.iter().map(|(_, v)| v).sum();
        if tick <= opening_end {
            let main: Vec<_> = dmg.iter().filter(|(_, v)| v / sum > 0.25).collect();
            if main.len() >= 2 {
                let part: f64 = main.iter().map(|(_, v)| v).sum();
                for (who, v) in main {
                    if let Some(i) = who {
                        out[*i].1 += v / part;
                    }
                }
            } else if let Some(i) = conqueror {
                out[i].1 += 1.0;
            }
        } else if sum > 0.0 {
            if let Some(i) = conqueror {
                out[i].0 += 0.60;
            }
            for (who, v) in dmg {
                if let Some(i) = who {
                    out[i].0 += 0.40 * v / sum;
                }
            }
        } else if let Some(i) = conqueror {
            out[i].0 += 1.0;
        }
    }
    out
}

#[derive(Default, Clone, Copy)]
struct Idle {
    active_ticks: i64,
    cap_ticks: i64,
    regen_waste: f64,
}

/// Troops left at the cap away from any front. Boats, fresh donations, new orders and a front line
/// that is itself full all excuse it, and so does a split start until enough humans have a front.
fn idle_time(
    views: &[View],
    received_at: &[Vec<i64>],
    from: i64,
    until: i64,
    split_start: bool,
) -> Vec<Idle> {
    let mut out = vec![Idle::default(); views.len()];
    let mut streak = vec![0_i64; views.len()];
    let mut order_bucket = vec![-1_i64; views.len()];
    let boats: Vec<Vec<i64>> = views
        .iter()
        .map(|v| {
            v.p.ev
                .iter()
                .filter(|e| e.kind() == "o" || (e.kind() == "b" && e.text(2) == "ws"))
                .map(Event::tick)
                .collect()
        })
        .collect();
    let recent = |ticks: &[i64], now: i64, span: i64| {
        let i = ticks.partition_point(|t| *t <= now);
        i > 0 && now - ticks[i - 1] <= span
    };
    let samples = views.iter().map(|v| v.fill.len()).max().unwrap_or(0) as i64;
    let first = (from + SAMPLE - 1) / SAMPLE;
    for s in first..samples.min((until + SAMPLE - 1) / SAMPLE) {
        let (tick, i) = (s * SAMPLE, s as usize);
        let front: Vec<u8> = views
            .iter()
            .filter(|v| i < v.fill.len() && v.flags[i] & FLAG_FRONT != 0)
            .map(|v| v.fill[i])
            .collect();
        let front_full = !front.is_empty() && front.iter().all(|f| *f >= 190);
        let no_way_to_fight = split_start
            && views
                .iter()
                .filter(|v| {
                    v.flags
                        .get(i)
                        .is_some_and(|x| x & (FLAG_FRONT | FLAG_OFFLINE) == FLAG_FRONT)
                })
                .count()
                < SPLIT_START_MIN_FRONTS;
        for (k, v) in views.iter().enumerate() {
            if i >= v.fill.len() || v.flags[i] & FLAG_OFFLINE != 0 {
                continue;
            }
            out[k].active_ticks += SAMPLE;
            let b = tick / BUCKET;
            if order_bucket[k] != b {
                order_bucket[k] = b;
                if v.p
                    .flows
                    .get("intents")
                    .and_then(|c| c.get(b as usize))
                    .is_some_and(|n| *n > 0)
                {
                    streak[k] = 0;
                }
            }
            if v.flags[i] & (FLAG_FRONT | FLAG_NAVAL) != 0
                || front_full
                || no_way_to_fight
                || recent(&boats[k], tick, NAVAL_TICKS)
                || recent(&received_at[k], tick, RELAY_TICKS)
            {
                streak[k] = 0;
                continue;
            }
            if v.fill[i] >= 190 {
                streak[k] += SAMPLE;
                if streak[k] > CAP_GRACE_TICKS {
                    out[k].cap_ticks += SAMPLE;
                }
            } else {
                streak[k] = 0;
            }
            if v.fill[i] >= 150 {
                let lo = b * BUCKET / SAMPLE;
                let hi = ((b + 1) * BUCKET / SAMPLE).min(v.fill.len() as i64);
                let best =
                    v.p.flows
                        .get("regenOpt")
                        .and_then(|c| c.get(b as usize))
                        .copied()
                        .unwrap_or(0);
                let share = 1.0 - f64::from(v.eff[i].min(100)) / 100.0;
                out[k].regen_waste += best as f64 / (hi - lo).max(1) as f64 * share;
            }
        }
    }
    out
}

/// Derive every `player_features` column. Players keep the order of `f.players`.
pub fn derive(f: &MatchFacts, map: &str) -> Result<Derived, String> {
    let split_start = SPLIT_START_MAPS
        .iter()
        .any(|m| m.eq_ignore_ascii_case(map.trim()));
    let spawn_end = f.start_tick + f.immunity;
    let opening_end = spawn_end + SPAWNKILL_TICKS;
    let until = garbage_time(f);
    let views: Vec<View> = f
        .players
        .iter()
        .map(|p| {
            let mut offline: Vec<(i64, i64)> = Vec::new();
            for e in p.ev.iter().filter(|e| e.kind() == "D") {
                match (e.int(2) == 1, offline.last_mut()) {
                    (true, Some(last)) if last.1 == i64::MAX => {}
                    (true, _) => offline.push((e.tick(), i64::MAX)),
                    (false, Some(last)) => last.1 = last.1.min(e.tick()),
                    (false, None) => {}
                }
            }
            let (fill, eff, flags) = (bytes(&p.fill)?, bytes(&p.eff)?, bytes(&p.flags)?);
            if eff.len() != fill.len() || flags.len() != fill.len() {
                return Err("sample columns have different lengths".to_string());
            }
            Ok(View {
                p,
                offline,
                fill,
                eff,
                flags,
            })
        })
        .collect::<Result<_, String>>()?;
    let by_actor: HashMap<i64, usize> = views.iter().enumerate().map(|(k, v)| (v.p.i, k)).collect();
    let is_nation = |actor: i64| {
        usize::try_from(actor)
            .ok()
            .and_then(|i| f.actors.as_bytes().get(i))
            .is_some_and(|c| *c == b'N')
    };

    let h_tiles = f.global.get("hTiles").map_or(&[][..], Vec::as_slice);
    let (giving, received_at) = donations(&views, &by_actor, until, f.land_tiles, h_tiles);
    let kills = nation_kills(f, &by_actor, opening_end);
    let idle = idle_time(&views, &received_at, opening_end, until, split_start);

    // Structures of teammates destroyed by each player's own bombs.
    let mut friendly_fire: HashMap<i64, i64> = HashMap::new();
    for v in &views {
        for e in v
            .events("l")
            .filter(|e| e.text(4) == "f" && is_structure(e.text(2)))
        {
            *friendly_fire.entry(e.int(5)).or_default() += e.int(3).max(1);
        }
    }

    let features = views
        .iter()
        .enumerate()
        .map(|(k, v)| {
            let p = v.p;
            let sum = |name: &str| v.sum(name, until);

            let empty = Vec::new();
            let intents = p.flows.get("intents").unwrap_or(&empty);
            let orders_after = |tick: i64| {
                let b = usize::try_from((tick + BUCKET - 1) / BUCKET).unwrap_or(0);
                intents.iter().skip(b).any(|n| *n > 0)
            };
            let left_early = v
                .offline
                .iter()
                .any(|&(from, _)| from < 600 && !orders_after(from + 1));
            let is_afk = !orders_after(spawn_end) || left_early;

            let survival_secs = match p.death {
                Some((t, _)) => {
                    (t as f64 / f.num_turns.max(1) as f64 * f.duration_secs as f64).round() as i64
                }
                None => f.duration_secs,
            };
            let fought_back = ["lossDefN", "lossDefB", "clashN", "clashB", "lossNuke"]
                .iter()
                .any(|n| p.flow(n) > 0);

            let g = &giving[k];
            let net = |raw: f64, recv: f64| (raw - recv).max(0.0);
            let quality = |weighted: f64, raw: f64| if raw > 0.0 { weighted / raw } else { 0.0 };
            let troops_net = net(g.troops_raw, g.troops_recv);
            let gold_net = net(g.gold_raw, g.gold_recv);

            let defended = sum("killDefN") as f64;
            let tank_score = defended * (defended / (sum("lossDefN") as f64 + 1.0)).min(2.5);

            // Each destroyed or captured nation unit earns credit in exactly one of these.
            let mut assets = 0_i64;
            let mut naval = 0_i64;
            let mut ship_points = 0.0_f64;
            for e in v.credited("k", until).filter(|e| is_nation(e.int(5))) {
                match e.text(2) {
                    code if is_structure(code) => assets += e.int(3).max(1),
                    "ws" => ship_points += WARSHIP_POINTS,
                    "tr" => ship_points += TRANSPORT_POINTS,
                    "ts" => ship_points += TRADE_SHIP_POINTS,
                    _ => naval += 1,
                }
            }
            for e in v.credited("c", until).filter(|e| is_nation(e.int(4))) {
                match e.text(2) {
                    code if is_structure(code) => assets += e.int(3).max(1),
                    "ts" => ship_points += TRADE_SHIP_POINTS,
                    _ => naval += 1,
                }
            }
            let warships_built = v.events("b").filter(|e| e.text(2) == "ws").count() as i64;
            // Nuked nation troops count as troops killed; only the harm to teammates is left here.
            let nuke = -(p.flow("nukeTroopsH") as f64) / NUKED_TROOPS_PER_ASSET
                - friendly_fire.get(&p.i).copied().unwrap_or(0) as f64;
            let intercepts: f64 = v
                .credited("I", until)
                .filter(|e| {
                    is_nation(e.int(3)) && e.int(4) != p.i && by_actor.contains_key(&e.int(4))
                })
                .map(|e| if e.text(2) == "mw" { 0.1 } else { 1.0 })
                .sum();

            let units_built = v.credited("b", until).count() + v.credited("u", until).count();
            let fed: f64 = v
                .events("p")
                .filter(|e| is_nation(e.int(4)))
                .filter_map(|e| {
                    structure_feed_weight(e.text(2)).map(|w| w * e.int(3).max(1) as f64)
                })
                .sum();
            let peak_tiles = p
                .state
                .tiles_max
                .iter()
                .take(usize::try_from(until / BUCKET).unwrap_or(0))
                .copied()
                .max()
                .unwrap_or(0);

            PlayerFeatureRow {
                external_id: p.public_id.clone(),
                player_id: 0,
                is_afk,
                survival_secs,
                early_death_legit: p.death.is_some_and(|(t, _)| !v.is_offline(t))
                    && !is_afk
                    && fought_back,
                troops_gen: sum("regen"),
                troops_sent_net: troops_net.round() as i64,
                troops_sent_qual: (troops_net * quality(g.troops_weighted, g.troops_raw)).round()
                    as i64,
                troops_recv: g.troops_recv.round() as i64,
                gold_gen: sum("goldWork")
                    + sum("goldTrade")
                    + sum("goldTrainSelf")
                    + sum("goldTrainOther"),
                gold_sent_net: gold_net.round() as i64,
                gold_sent_qual: (gold_net * quality(g.gold_weighted, g.gold_raw)).round() as i64,
                gold_recv: g.gold_recv.round() as i64,
                allied_rail_gold: sum("railAlly") / 2,
                allied_trade_gold: sum("tradeAlly"),
                nation_kills_milli: (kills[k].0 * 1000.0).round() as i64,
                nation_spawnkills_milli: (kills[k].1 * 1000.0).round() as i64,
                bot_kills: sum("botKills"),
                nation_troops_killed: sum("killAtkN")
                    + sum("killDefN")
                    + sum("clashN")
                    + sum("nukeTroopsN"),
                tank_score: tank_score.round() as i64,
                enemy_assets: assets,
                naval_denial: naval,
                warships_built,
                warship_effectiveness: ship_points.round() as i64,
                net_enemy_nuke_dmg: nuke.round() as i64,
                sams_teammate: intercepts.round() as i64,
                units_built: units_built as i64,
                structures_fed_milli: (fed * 1000.0).round() as i64,
                peak_tiles,
                active_ticks: idle[k].active_ticks,
                unbordered_cap_ticks: idle[k].cap_ticks,
                unbordered_regen_waste: idle[k].regen_waste.round() as i64,
                killed_at: p.death.map(|(t, _)| t),
                betrayals: v.events("B").count() as i64,
            }
        })
        .collect();

    Ok(Derived {
        spawn_phase_end: spawn_end,
        garbage_time_tick: until,
        features,
    })
}

/// Valid facts of a 4,000 tick match against three nations, for tests in other modules.
#[cfg(test)]
pub(crate) fn test_facts(game_id: &str, public_ids: &[&str]) -> MatchFacts {
    let mut f = tests::game();
    f.game_id = game_id.into();
    f.players.truncate(public_ids.len());
    for (p, id) in f.players.iter_mut().zip(public_ids) {
        p.public_id = (*id).into();
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BUCKETS: usize = 40;

    fn ev(v: serde_json::Value) -> Event {
        serde_json::from_value(v).unwrap()
    }

    fn b64(v: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(v)
    }

    /// A connected human who sends an order in every bucket and generates 100 troops per bucket.
    fn human(i: i64) -> PlayerFacts {
        let samples = BUCKETS * 10;
        let regen: Vec<i64> = vec![100; BUCKETS];
        PlayerFacts {
            i,
            public_id: format!("pub{i}"),
            start: StartFacts::default(),
            death: None,
            flows: BTreeMap::from([
                ("intents".to_string(), vec![1; BUCKETS]),
                ("regen".to_string(), regen),
            ]),
            state: StateFacts {
                tiles: vec![10; BUCKETS],
                tiles_max: (0..BUCKETS as i64).map(|b| 10 + b).collect(),
                troops: (1..=BUCKETS as i64).map(|b| b * 100).collect(),
                max: vec![100_000; BUCKETS],
                gold: vec![0; BUCKETS],
            },
            fill: b64(&vec![80; samples]),
            eff: b64(&vec![100; samples]),
            flags: b64(&vec![0; samples]),
            ev: Vec::new(),
        }
    }

    /// Three humans (0-2) against three nations (3-5), 4,000 ticks; garbage time starts at 3,400.
    pub(super) fn game() -> MatchFacts {
        MatchFacts {
            v: 3,
            game_id: "g".into(),
            num_turns: 4_000,
            duration_secs: 400,
            start_tick: 200,
            immunity: 50,
            bucket: 100,
            sample: 10,
            land_tiles: 1_000,
            actors: "HHHNNN".into(),
            nations: (3..6)
                .map(|i| NationFacts {
                    i,
                    name: format!("N{i}"),
                    ..Default::default()
                })
                .collect(),
            global: BTreeMap::from([
                ("hTiles".to_string(), vec![100; BUCKETS]),
                ("nAlive".to_string(), vec![3; BUCKETS]),
            ]),
            players: (0..3).map(human).collect(),
        }
    }

    fn row(f: &MatchFacts, i: usize) -> PlayerFeatureRow {
        row_on(f, "World", i)
    }

    fn row_on(f: &MatchFacts, map: &str, i: usize) -> PlayerFeatureRow {
        validate(f, "g").unwrap();
        derive(f, map).unwrap().features[i].clone()
    }

    fn flow(f: &mut MatchFacts, p: usize, name: &str, bucket: usize, v: i64) {
        let col = f.players[p].flows.entry(name.into()).or_default();
        if col.len() <= bucket {
            col.resize(bucket + 1, 0);
        }
        col[bucket] = v;
    }

    #[test]
    fn a_plain_match_has_no_deaths_and_counts_generation_until_garbage_time() {
        let f = game();
        let d = derive(&f, "World").unwrap();
        assert_eq!((d.spawn_phase_end, d.garbage_time_tick), (250, 3_400));
        let r = &d.features[0];
        // Regression: tiles are 0 before the spawn, and that is not a death at tick 0.
        assert_eq!(r.killed_at, None);
        assert_eq!(r.survival_secs, 400);
        assert!(!r.is_afk && !r.early_death_legit);
        assert_eq!(r.troops_gen, 34 * 100);
        assert_eq!(r.peak_tiles, 10 + 33);
    }

    #[test]
    fn a_match_nobody_spawned_in_is_valid_but_missing_growth_is_not() {
        let mut f = game();
        for p in &mut f.players {
            p.flows.clear();
            p.start.troops = 25_000;
            p.state.troops = vec![25_000; BUCKETS];
        }
        assert!(validate(&f, "g").unwrap_err().contains("any troops"));
        for p in &mut f.players {
            p.state.tiles = vec![0; BUCKETS];
            p.state.tiles_max = vec![0; BUCKETS];
        }
        assert!(row(&f, 0).is_afk);
    }

    #[test]
    fn garbage_time_starts_when_the_match_is_decided() {
        let mut f = game();
        f.global.get_mut("hTiles").unwrap()[19] = 700;
        assert_eq!(garbage_time(&f), 2_000);
        let mut f = game();
        for b in 14..BUCKETS {
            f.global.get_mut("nAlive").unwrap()[b] = i64::from(b < 24);
        }
        assert_eq!(garbage_time(&f), 2_500, "the last nation decides it");
        // One nation from the start is a normal match, not a decided one.
        let mut f = game();
        f.global.insert("nAlive".into(), vec![1; BUCKETS]);
        assert_eq!(garbage_time(&f), 3_400);
        // Also when that nation falls, and while nobody has spawned yet.
        f.nations[0].death = Some((1_450, 0));
        let alive = f.global.get_mut("nAlive").unwrap();
        alive[..3].fill(0);
        alive[14..].fill(0);
        assert_eq!(garbage_time(&f), 3_400);
    }

    #[test]
    fn garbage_time_sees_nations_that_fall_before_the_first_count() {
        // Match fwRuhgPKYy: two nations, the first dead before the first sample saw both.
        let mut f = game();
        f.nations.truncate(2);
        f.nations[0].death = Some((376, 1));
        f.nations[1].death = Some((289, 0));
        let mut alive = vec![0; BUCKETS];
        alive[2] = 1;
        f.global.insert("nAlive".into(), alive);
        assert_eq!(garbage_time(&f), 400);
        // Match fcrceDmeW5: three nations, one never spawned, one fell at once, one lived on.
        let mut g = game();
        g.nations[0].death = Some((1_592, 0));
        g.nations[2].death = Some((298, 0));
        let mut alive = vec![0; BUCKETS];
        alive[2..15].fill(1);
        g.global.insert("nAlive".into(), alive);
        assert_eq!(garbage_time(&g), 1_600);
        // Both within one sample.
        f.nations[0].death = Some((295, 1));
        f.global.insert("nAlive".into(), vec![0; BUCKETS]);
        assert_eq!(garbage_time(&f), 300);
    }

    #[test]
    fn early_death_is_legit_only_after_a_fight() {
        let mut f = game();
        f.players[0].death = Some((1_000, 3));
        f.players[1].death = Some((1_000, 3));
        f.players[0].start.troops = 500;
        flow(&mut f, 0, "lossDefN", 9, 500);
        let (a, b) = (row(&f, 0), row(&f, 1));
        assert_eq!(
            (a.killed_at, a.survival_secs, a.early_death_legit),
            (Some(1_000), 100, true)
        );
        assert!(!b.early_death_legit);
        // Leaving the match and being absorbed by a teammate is not a fair death.
        f.players[0].ev.push(ev(json!([900, "D", 1])));
        assert!(!row(&f, 0).early_death_legit);
    }

    #[test]
    fn afk_needs_no_orders_after_the_spawn_or_an_early_exit_for_good() {
        let mut f = game();
        f.players[0].flows.insert("intents".into(), vec![3, 1, 1]);
        f.players[1].ev.push(ev(json!([400, "D", 1])));
        f.players[1].ev.push(ev(json!([450, "D", 0])));
        f.players[2].ev.push(ev(json!([400, "D", 1])));
        f.players[2]
            .flows
            .insert("intents".into(), vec![1, 1, 1, 1]);
        assert!(row(&f, 0).is_afk);
        assert!(!row(&f, 1).is_afk, "a short disconnect is not AFK");
        assert!(row(&f, 2).is_afk);
    }

    #[test]
    fn nothing_is_earned_while_disconnected() {
        let mut f = game();
        f.players[0].ev.push(ev(json!([1_000, "D", 1])));
        f.players[0]
            .ev
            .push(ev(json!([1_500, "k", "ci", 1, "n", 3, 0])));
        f.players[0].ev.push(ev(json!([2_000, "D", 0])));
        let r = row(&f, 0);
        assert_eq!(r.troops_gen, 24 * 100);
        assert_eq!(r.enemy_assets, 0);
    }

    #[test]
    fn gold_gen_leaves_out_gifts_loot_and_piracy() {
        let mut f = game();
        for (k, v) in [
            ("goldWork", 10),
            ("goldTrade", 20),
            ("goldTrainSelf", 30),
            ("goldTrainOther", 40),
            ("goldRecv", 1_000),
            ("goldWar", 2_000),
            ("goldSteal", 4_000),
        ] {
            flow(&mut f, 0, k, 5, v);
        }
        flow(&mut f, 0, "goldEarned", 5, 7_100);
        f.players[0].start.gold = -7_100;
        assert_eq!(row(&f, 0).gold_gen, 100);
    }

    #[test]
    fn nation_damage_is_troops_killed_and_not_troops_sent() {
        let mut f = game();
        flow(&mut f, 0, "atkSentN", 5, 1_000_000);
        flow(&mut f, 0, "killAtkB", 5, 9_999);
        flow(&mut f, 0, "killAtkN", 5, 300);
        flow(&mut f, 0, "killDefN", 5, 200);
        flow(&mut f, 0, "clashN", 5, 50);
        flow(&mut f, 0, "nukeTroopsN", 5, 1_000); // bombs count like armies
        flow(&mut f, 0, "nukeTroopsB", 5, 9_999);
        flow(&mut f, 0, "killAtkN", 39, 777); // after garbage time
        flow(&mut f, 0, "nukeTroopsN", 39, 777);
        assert_eq!(row(&f, 0).nation_troops_killed, 1_550);
    }

    #[test]
    fn tank_score_uses_measured_losses() {
        let mut f = game();
        f.players[0].start.troops = 199;
        flow(&mut f, 0, "killDefN", 5, 300);
        flow(&mut f, 0, "lossDefN", 5, 199);
        assert_eq!(row(&f, 0).tank_score, 450); // 300 * 300 / 200
        let mut f = game();
        flow(&mut f, 0, "killDefN", 5, 300);
        assert_eq!(row(&f, 0).tank_score, 750); // capped at 2.5
    }

    #[test]
    fn conquest_split_and_spawnkill_window() {
        let mut f = game();
        f.nations[0].death = Some((2_000, 0));
        f.nations[0].dmg = vec![(0, 100, 0, 0), (1, 200, 50, 50)];
        f.nations[1].death = Some((550, 1));
        f.nations[1].dmg = vec![(0, 60, 0, 0), (1, 40, 0, 0), (2, 10, 0, 0)];
        f.nations[2].death = Some((2_100, 2));
        let (a, b, c) = (row(&f, 0), row(&f, 1), row(&f, 2));
        assert_eq!(
            (a.nation_kills_milli, a.nation_spawnkills_milli),
            (700, 600)
        );
        assert_eq!(
            (b.nation_kills_milli, b.nation_spawnkills_milli),
            (300, 400)
        );
        assert_eq!(
            (c.nation_kills_milli, c.nation_spawnkills_milli),
            (1_000, 0)
        );
    }

    #[test]
    fn donations_use_the_state_before_the_gift_and_net_out() {
        let mut f = game();
        // To a full player: worth 20%. On the front below 25%: worth 150%.
        f.players[0]
            .ev
            .push(ev(json!([1_000, "t", 1, 1_000, 95, 100, 0])));
        f.players[0]
            .ev
            .push(ev(json!([1_500, "t", 2, 1_000, 10, 100, 1])));
        // Player 2 gives half of it back much later.
        f.players[2]
            .ev
            .push(ev(json!([2_500, "t", 0, 500, 10, 100, 0])));
        let (a, b, c) = (row(&f, 0), row(&f, 1), row(&f, 2));
        assert_eq!(a.troops_sent_net, 1_500);
        assert_eq!(a.troops_sent_qual, 1_275); // 1500 * (200 + 1500) / 2000
        assert_eq!(b.troops_recv, 1_000);
        assert_eq!((c.troops_sent_net, c.troops_recv), (0, 1_000));
    }

    #[test]
    fn a_clutch_gift_needs_the_receiver_to_survive() {
        let mut f = game();
        f.players[0]
            .ev
            .push(ev(json!([1_000, "t", 1, 100, 10, 100, 1])));
        f.players[1].death = Some((1_200, 3));
        assert_eq!(row(&f, 0).troops_sent_qual, 120);
    }

    #[test]
    fn gold_gifts_count_more_for_the_poor() {
        let mut f = game();
        f.players[0]
            .ev
            .push(ev(json!([1_000, "g", 1, 100, 1_000, 2_000])));
        f.players[0]
            .ev
            .push(ev(json!([1_000, "g", 2, 100, 0, 2_000])));
        let r = row(&f, 0);
        assert_eq!((r.gold_sent_net, r.gold_sent_qual), (200, 450));
        assert_eq!(row(&f, 1).gold_recv, 100);
    }

    #[test]
    fn donation_land_share_discounts_late_troops_and_gold() {
        let mut f = game();
        // Bucket 9 closes at tick 999 (used for tick 1_000): 30% land -> factor 1.0.
        // Bucket 19 closes at tick 1999 (used for tick 2_000): 60% land -> factor 0.4375.
        let h_tiles = f.global.get_mut("hTiles").unwrap();
        h_tiles[9] = 300;
        h_tiles[19] = 600;

        // Early donor at 30% human land: neutral quality = 1.0 for troops and gold.
        f.players[0]
            .ev
            .push(ev(json!([1_000, "t", 2, 1_000, 10, 100, 0])));
        f.players[0]
            .ev
            .push(ev(json!([1_000, "g", 2, 1_000, 1_000, 1_000])));

        // Late donor at 60% human land: identical gifts discounted by 1 - 0.75 * (0.30 / 0.40) = 0.4375.
        f.players[1]
            .ev
            .push(ev(json!([2_000, "t", 2, 1_000, 10, 100, 0])));
        f.players[1]
            .ev
            .push(ev(json!([2_000, "g", 2, 1_000, 1_000, 1_000])));

        let (early, late, recv) = (row(&f, 0), row(&f, 1), row(&f, 2));
        assert_eq!(
            (early.troops_sent_net, early.troops_sent_qual),
            (1_000, 1_000)
        );
        assert_eq!((early.gold_sent_net, early.gold_sent_qual), (1_000, 1_000));
        assert_eq!((late.troops_sent_net, late.troops_sent_qual), (1_000, 438));
        assert_eq!((late.gold_sent_net, late.gold_sent_qual), (1_000, 438));
        // Receiver still accounts for full raw troop and gold receipts.
        assert_eq!((recv.troops_recv, recv.gold_recv), (2_000, 2_000));
    }

    #[test]
    fn donation_land_share_defaults_and_preserves_relay_clutch_and_recv() {
        // land_tiles == 0 defaults land_factor to 1.0 even with high hTiles.
        let mut f = game();
        f.land_tiles = 0;
        f.global.insert("hTiles".into(), vec![1_000; BUCKETS]);
        f.players[0]
            .ev
            .push(ev(json!([1_000, "t", 1, 1_000, 10, 100, 0])));
        f.players[0]
            .ev
            .push(ev(json!([1_000, "g", 1, 1_000, 1_000, 1_000])));
        let r0 = row(&f, 0);
        assert_eq!((r0.troops_sent_qual, r0.gold_sent_qual), (1_000, 1_000));

        // tick < BUCKET defaults land_factor to 1.0 regardless of bucket 0 hTiles.
        let mut f = game();
        f.global.get_mut("hTiles").unwrap()[0] = 650;
        f.players[0]
            .ev
            .push(ev(json!([50, "t", 1, 1_000, 10, 100, 0])));
        f.players[0]
            .ev
            .push(ev(json!([50, "g", 1, 1_000, 1_000, 1_000])));
        let r0 = row(&f, 0);
        assert_eq!((r0.troops_sent_qual, r0.gold_sent_qual), (1_000, 1_000));

        // Relay, clutch, and full troops_recv remain intact under 60% land discount (factor 0.4375).
        let mut f = game();
        let h_tiles = f.global.get_mut("hTiles").unwrap();
        h_tiles[19] = 600;
        h_tiles[20] = 600;
        // Clutch gift: front flag + fill 10% < 25% + receiver survives >= CLUTCH_TICKS (300).
        f.players[0]
            .ev
            .push(ev(json!([2_000, "t", 1, 1_000, 10, 100, 1])));
        // Player 1 relays 500 troops to Player 2 within RELAY_TICKS (200).
        f.players[1]
            .ev
            .push(ev(json!([2_100, "t", 2, 500, 10, 100, 0])));
        let (donor, middle, final_recv) = (row(&f, 0), row(&f, 1), row(&f, 2));
        // 1_000 * 1.50 (clutch) * 0.4375 (60% land) = 656.25 -> 656.
        assert_eq!(
            (donor.troops_sent_net, donor.troops_sent_qual),
            (1_000, 656)
        );
        // Full troops_recv funnel accountability is unchanged.
        assert_eq!(middle.troops_recv, 1_000);
        // Relayed gift is not counted as troops_recv on the final recipient.
        assert_eq!(final_recv.troops_recv, 0);

        // If receiver dies within CLUTCH_TICKS, clutch drops to 1.20 * 0.4375 = 0.525 -> 525.
        f.players[1].death = Some((2_200, 3));
        assert_eq!(row(&f, 0).troops_sent_qual, 525);
    }

    #[test]
    fn every_enemy_loss_is_credited_once() {
        let mut f = game();
        let p = &mut f.players[0].ev;
        p.push(ev(json!([900, "b", "ws", 250_000])));
        p.push(ev(json!([1_000, "k", "ws", 1, "c", 3, 0]))); // warship duel
        p.push(ev(json!([1_000, "k", "tr", 1, "c", 3, 500]))); // transport sunk by a warship
        p.push(ev(json!([1_000, "k", "tr", 1, "n", 3, 500]))); // transport caught in a nuke
        p.push(ev(json!([1_000, "k", "ci", 2, "n", 3, 0]))); // level 2 city nuked
        p.push(ev(json!([1_000, "c", "po", 1, 3]))); // port captured from a nation
        p.push(ev(json!([1_000, "c", "ts", 1, 3]))); // trade ship captured
        p.push(ev(json!([1_000, "k", "ci", 1, "n", 1, 0]))); // teammate's city: no credit
        p.push(ev(json!([1_000, "c", "ci", 1, ACTOR_BOT]))); // tribe: no credit
        p.push(ev(json!([3_900, "k", "ci", 1, "n", 3, 0]))); // garbage time
        let r = row(&f, 0);
        assert_eq!(
            (r.enemy_assets, r.naval_denial, r.warships_built),
            (3, 0, 1)
        );
        assert_eq!(r.warship_effectiveness, 2); // 1 + 0.25 + 0.25 + 0.5
    }

    #[test]
    fn a_ship_is_worth_the_same_however_it_is_sunk() {
        let score = |cause: &str, built: usize, lost: usize| {
            let mut f = game();
            let p = &mut f.players[0].ev;
            for _ in 0..built {
                p.push(ev(json!([900, "b", "ws", 250_000])));
            }
            for _ in 0..lost {
                p.push(ev(json!([950, "l", "ws", 1, "c", 3, 0])));
            }
            for _ in 0..4 {
                p.push(ev(json!([1_000, "k", "ws", 1, cause, 3, 0])));
                p.push(ev(json!([1_000, "k", "tr", 1, cause, 3, 500])));
            }
            let r = row(&f, 0);
            (r.warship_effectiveness, r.naval_denial)
        };
        assert_eq!(score("c", 3, 2), (5, 0)); // 4 * 1 + 4 * 0.25
        assert_eq!(score("n", 0, 0), (5, 0));
        // Warships that sink nothing are worth nothing.
        let mut f = game();
        f.players[0].ev.push(ev(json!([900, "b", "ws", 250_000])));
        assert_eq!(row(&f, 0).warship_effectiveness, 0);
    }

    #[test]
    fn nuke_damage_is_real_and_friendly_fire_costs() {
        let mut f = game();
        flow(&mut f, 0, "nukeTroopsN", 10, 1_200_000);
        flow(&mut f, 0, "nukeTroopsH", 10, 300_000);
        f.players[0].ev.push(ev(json!([1_050, "L", "hb", 3])));
        f.players[1]
            .ev
            .push(ev(json!([1_050, "l", "ci", 2, "f", 0, 0])));
        assert_eq!(row(&f, 0).net_enemy_nuke_dmg, -5); // -3 - 2
        assert_eq!(row(&f, 0).nation_troops_killed, 1_200_000);
        assert_eq!(row(&f, 1).net_enemy_nuke_dmg, 0);
    }

    #[test]
    fn only_intercepts_over_a_teammate_count() {
        let mut f = game();
        let p = &mut f.players[0].ev;
        p.push(ev(json!([1_000, "I", "ab", 3, 1]))); // nation bomb over a teammate
        p.push(ev(json!([1_000, "I", "ab", 3, 0]))); // over own land
        p.push(ev(json!([1_000, "I", "ab", 1, 2]))); // a teammate's own bomb
        p.push(ev(json!([1_000, "I", "ab", 3, -2])));
        assert_eq!(row(&f, 0).sams_teammate, 1);
    }

    #[test]
    fn rail_trade_builds_feeding_and_betrayals() {
        let mut f = game();
        flow(&mut f, 0, "railAlly", 5, 1_000);
        flow(&mut f, 0, "tradeAlly", 5, 300);
        let p = &mut f.players[0].ev;
        p.push(ev(json!([500, "b", "ci", 1])));
        p.push(ev(json!([600, "u", "ci", 1])));
        p.push(ev(json!([700, "p", "si", 2, 3]))); // lost to a nation
        p.push(ev(json!([700, "p", "ci", 1, 1]))); // taken over by a teammate
        p.push(ev(json!([800, "B", 1])));
        let r = row(&f, 0);
        assert_eq!((r.allied_rail_gold, r.allied_trade_gold), (500, 300));
        assert_eq!(
            (r.units_built, r.structures_fed_milli, r.betrayals),
            (2, 3_000, 1)
        );
    }

    #[test]
    fn hoarding_counts_only_when_idle_at_the_cap() {
        let mut f = game();
        let samples = BUCKETS * 10;
        for p in &mut f.players {
            p.fill = b64(&vec![200; samples]);
            p.eff = b64(&vec![0; samples]);
            p.flows.insert("regenOpt".into(), vec![1_000; BUCKETS]);
        }
        f.players[0]
            .flows
            .insert("intents".into(), vec![1, 1, 1, 1]); // idle afterwards
        f.players[1].flags = b64(&vec![FLAG_NAVAL; samples]); // excused by boats
        let a = row(&f, 0);
        assert_eq!(a.active_ticks, 3_400 - 550);
        // One order at the start of the window, then the 150 tick grace period.
        assert_eq!(a.unbordered_cap_ticks, 3_400 - 550 - 150);
        assert_eq!(a.unbordered_regen_waste, 285 * 100);
        assert_eq!(row(&f, 1).unbordered_cap_ticks, 0);
        assert_eq!(row(&f, 1).unbordered_regen_waste, 0);
        assert_eq!(
            row(&f, 2).unbordered_cap_ticks,
            0,
            "new orders reset the streak"
        );
    }

    #[test]
    fn a_full_front_line_excuses_everyone() {
        let mut f = game();
        let samples = BUCKETS * 10;
        for p in &mut f.players {
            p.fill = b64(&vec![200; samples]);
            p.flows.insert("intents".into(), vec![1, 1, 1, 1]);
        }
        f.players[1].flags = b64(&vec![FLAG_FRONT; samples]);
        assert_eq!(row(&f, 0).unbordered_cap_ticks, 0);
    }

    #[test]
    fn a_split_start_excuses_full_armies_until_three_humans_have_a_front() {
        // Player 0 idles at the cap; `fronts` others touch a nation from tick 2,000 on.
        let setup = |fronts: usize, offline: bool| {
            let mut f = game();
            f.players.push(human(3));
            f.actors = "HHHHNNN".into();
            for (k, n) in f.nations.iter_mut().enumerate() {
                n.i = 4 + k as i64;
            }
            let samples = BUCKETS * 10;
            f.players[0].fill = b64(&vec![200; samples]);
            f.players[0].eff = b64(&vec![0; samples]);
            f.players[0]
                .flows
                .insert("regenOpt".into(), vec![1_000; BUCKETS]);
            f.players[0]
                .flows
                .insert("intents".into(), vec![1, 1, 1, 1]);
            for (k, p) in f.players.iter_mut().skip(1).take(fronts).enumerate() {
                let mut flags = vec![0; samples];
                let gone = if offline && k == 0 { FLAG_OFFLINE } else { 0 };
                flags[200..].fill(FLAG_FRONT | gone);
                p.flags = b64(&flags);
            }
            f
        };
        let idle = |f: &MatchFacts, map: &str| {
            let r = row_on(f, map, 0);
            assert_eq!(r.active_ticks, 3_400 - 550);
            (r.unbordered_cap_ticks, r.unbordered_regen_waste)
        };
        // Two fronts are not enough, and a disconnected player does not count as one.
        assert_eq!(idle(&setup(2, false), "Baikal Nuke Wars"), (0, 0));
        assert_eq!(idle(&setup(3, true), "Baikal Nuke Wars"), (0, 0));
        // With three, the usual rule starts then, with its full grace period.
        let three = setup(3, false);
        assert_eq!(
            idle(&three, "Baikal Nuke Wars"),
            (3_400 - 2_000 - 150, 140 * 100)
        );
        assert_eq!(idle(&three, "four islands").0, 3_400 - 2_000 - 150);
        // Other maps keep the usual rule from the start.
        assert_eq!(idle(&setup(2, false), "World").0, 3_400 - 550 - 150);
    }

    #[test]
    fn validation_rejects_broken_books() {
        let ok = game();
        assert_eq!(validate(&ok, "g"), Ok(()));
        type Damage = Box<dyn Fn(&mut MatchFacts)>;
        let broken: Vec<(&str, Damage)> = vec![
            ("version", Box::new(|f| f.v = 2)),
            ("another match", Box::new(|f| f.game_id = "x".into())),
            ("no players", Box::new(|f| f.players.clear())),
            (
                "duplicate",
                Box::new(|f| f.players[1].public_id = "pub0".into()),
            ),
            (
                "troops do not balance",
                Box::new(|f| f.players[0].state.troops[39] += 500),
            ),
            (
                "gold does not balance",
                Box::new(|f| f.players[0].state.gold[39] = 500),
            ),
            ("bad flow", Box::new(|f| flow(f, 0, "regen", 3, -1))),
            (
                "death outside",
                Box::new(|f| f.players[0].death = Some((4_001, 3))),
            ),
            ("not a human", Box::new(|f| f.players[0].i = 4)),
            ("different lengths", Box::new(|f| f.players[0].eff.clear())),
        ];
        for (want, change) in broken {
            let mut f = game();
            change(&mut f);
            let err = validate(&f, "g").unwrap_err();
            assert!(err.contains(want), "{want}: {err}");
        }
    }

    #[test]
    fn storage_round_trip() {
        let mut f = game();
        f.players[0]
            .ev
            .push(ev(json!([1_000, "k", "ws", 1, "c", 3, 0])));
        let packed = pack(&f).unwrap();
        assert_eq!(unpack::<MatchFacts>(&packed).unwrap(), f);
    }

    /// Runs real audit results (`HVN_FACTS_DIR`, one JSON file per match) through the same checks
    /// and formulas as the server: `cargo test --lib real_facts -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs recorded facts"]
    fn real_facts() {
        let dir = std::env::var("HVN_FACTS_DIR").expect("HVN_FACTS_DIR");
        let (mut matches, mut bad) = (0, Vec::new());
        let mut rows = Vec::new();
        for file in std::fs::read_dir(dir).unwrap() {
            let raw = std::fs::read(file.unwrap().path()).unwrap();
            let mut v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            let f: MatchFacts = serde_json::from_value(v["facts"].take()).unwrap();
            matches += 1;
            let id = f.game_id.clone();
            let map = v["map"].as_str().unwrap_or_default();
            match validate(&f, &id).and_then(|()| derive(&f, map)) {
                Ok(d) => rows.extend(d.features.into_iter().map(|r| (id.clone(), r))),
                Err(why) => bad.push(format!("{id}: {why}")),
            }
        }
        println!("{matches} matches, {} rows", rows.len());
        if let Ok(out) = std::env::var("HVN_FEATURES_OUT") {
            std::fs::write(out, serde_json::to_vec(&rows).unwrap()).unwrap();
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }
}
