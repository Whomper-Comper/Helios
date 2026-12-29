# Replay telemetry v3

A worker replays a match with the original game engine and records **facts**: what happened, when, and to whom. It never calculates a rating value. The server turns facts into **features** (`src/replay_facts.rs`, `derive`), and `src/elo_v2.rs` turns features into ratings.

| Change | What it needs |
| :--- | :--- |
| A weight | `hvn-elo --replay` |
| A formula in `derive` | `hvn-elo --rederive-features` (add match IDs to limit it), then `--replay` |
| A fact that was never recorded | A new telemetry version and a new simulation of every match |

Facts live in `hvn-elo-facts.db` beside the main database, compressed, one row per match and one per player. Deleting an account deletes its rows there too.

## What makes a match count as verified

1. The engine's state hashes match the hashes recorded in the replay.
2. The recorder's own cross-check against the engine's end-of-game stats finds no difference (`crossCheck` in `worker/replay-facts.ts`).
3. The server's `validate` accepts the facts. For every player, troops and gold in minus out must equal the final balance. Otherwise the match is stored as `failed` with a `quarantined:` reason, never as verified.

A hook that throws fails the match. It never becomes a silent zero.

Matches nobody played:

- **OpenFront's engine crashed.** If the engine throws and the replay holds no state hash at all, it crashed for the players too. The match becomes `unsupported` with the reason `never played: ...` and is not retried. Known cause: New Zealand's team spawn area ends two columns outside the map (`Invalid coordinates`).
- **No human ever spawned.** The match is verified, every player counts as AFK, and it is not rated.

## Features

Unless noted, only events before **garbage time** count: from the point where humans hold 70% of the land, or the last nation has fallen (if there ever were two, counting nations that already fell), and at the latest at 85% of the match. "Nation" never includes tribes (bots). A human's **front** means touching a living nation.

| Feature | Meaning | Source in the engine |
| :--- | :--- | :--- |
| `is_afk` | No order after spawn immunity, or left in the first 600 ticks for good | Intents, disconnects |
| `killed_at` | Tick of elimination, empty for survivors. Whole match | Last tile conquered, after the player spawned |
| `survival_secs` | `killed_at` scaled to the match length | Same |
| `early_death_legit` | Died while connected, was not AFK, and had fought a nation or tribe or been nuked | Deaths, losses |
| `troops_gen` | Troops grown | Balance change in the engine's growth step |
| `troops_recv` | Troops received, without troops passed on within 200 ticks | Donation events |
| `troops_sent_net` | Troops given minus received, at least 0 | Donation events |
| `troops_sent_qual` | The same, weighted: less to an almost full player, more to one at the front or in danger, and discounted smoothly by human land share (`1.0` up to 30% of map land held by humans, falling linearly to `0.25` at 70%) | Donation events with the receiver's state |
| `gold_gen` | Workers, own trade, own and other players' trains. No donations, no captured gold | The engine's gold sources |
| `gold_recv`, `gold_sent_net`, `gold_sent_qual` | As for troops; weighted by how poor the receiver was and discounted smoothly by human land share (`1.0` up to 30%, falling linearly to `0.25` at 70%) | Donation events |
| `allied_rail_gold` | Half of what teammates earned at this player's stations | Train payouts |
| `allied_trade_gold` | What teammates earned from trade with this player's ports | Trade ship arrivals |
| `nation_kills_milli` | Nations eliminated ×1000: 60% to the conqueror, 40% by troops killed | Deaths, troops killed |
| `nation_spawnkills_milli` | The same within 300 ticks after immunity; shared only between players with over 25% of the damage each | Same |
| `bot_kills` | Tribes eliminated | Deaths |
| `nation_troops_killed` | Nation troops killed attacking, defending, when attacks meet and by bombs | Losses applied by the attack logic, bomb impacts |
| `tank_score` | Nation troops killed while defending × kill/loss ratio (at most 2.5) | Same |
| `enemy_assets` | Levels of nation structures destroyed or captured | Unit removals and captures |
| `warship_effectiveness` | Points for nation ships, the same whether shells or bombs sank them: warship 1, transport 0.25, trade ship 0.5 (sunk or captured). Building or losing own warships changes nothing | Same |
| `naval_denial` | Any other nation unit destroyed or captured (rare) | Same |
| `net_enemy_nuke_dmg` | Harm done to teammates by own bombs, 0 or less: their troops per 100,000 (whole match) and structure levels. Nuked nation troops are in `nation_troops_killed` | Bomb impacts |
| `sams_teammate` | Nation bombs aimed at a teammate and shot down; a MIRV warhead counts 0.1 | Interceptions |
| `units_built` | Units built and upgraded | Construction |
| `warships_built` | Warships built. Whole match | Construction |
| `structures_fed_milli` | Structure levels lost to nations by capture ×1000, weighted by type. Whole match | Captures |
| `peak_tiles` | Most land held | Every tick |
| `active_ticks` | Connected time after the opening | 10-tick samples |
| `unbordered_cap_ticks` | Time at an almost full army with nothing to do for over 150 ticks | 10-tick samples |
| `unbordered_regen_waste` | Troop growth lost in that situation | Growth against the best possible growth |
| `betrayals` | Alliances broken. Whole match | Alliance events |

**Split-start maps** (often called Nuke Wars maps): on the 27 maps where OpenFront gives two teams their own spawn areas (`SPLIT_START_MAPS` in `src/replay_facts.rs`, for example Baikal Nuke Wars, Four Islands and Taiwan Strait), `unbordered_cap_ticks` and `unbordered_regen_waste` only count while at least 3 connected humans have a front. Until then armies wait behind water with nobody to attack or feed. A lobby with fewer than 3 humans never gets this penalty there. When OpenFront adds such a map, add its name to the list, then run `--rederive-features` for its matches and `--replay`.

Each destroyed or captured unit earns credit in exactly one of `enemy_assets`, `warship_effectiveness` and `naval_denial`.

## Where this differs from OpenFront's own stats on purpose

- **Tribe kills:** OpenFront counts every time a player takes a tribe's last tile on a landmass, even if it survives on an island. We count eliminations.
- **Conquered humans:** OpenFront leaves out players who never attacked. We record every elimination.
- **Final tiles:** OpenFront writes them in the middle of a tick, so the last value can differ slightly.

## Facts

Actors are numbered per match: `actors[i]` is `H` (human) or `N` (nation). `-1` is a tribe or unowned land, `-2` means none.

- **`flows`**: sums per 100 ticks. Suffix `N` nation, `B` tribe, `H` human, `T` unowned land. The full list with groups is `FLOWS` in `worker/replay-facts.ts`.
- **`state`**: tiles, most tiles, troops, troop limit and gold at the end of every 100 ticks.
- **`fill`, `eff`, `flags`**: one byte every 10 ticks: army fill (200 = full), growth efficiency in percent, and bits 1 front, 2 boats against nations, 4 offline.
- **`global`**: land, troops and living players per side, and the median human gold.
- **`ev`**: events `[tick, kind, ...]`:

| Kind | Fields | Meaning |
| :--- | :--- | :--- |
| `t` | receiver, amount, receiver's troops before, their limit, their flags | Troops given |
| `g` | receiver, amount, receiver's gold before, median human gold | Gold given |
| `b` | unit, cost | Built |
| `u` | unit, cost | Upgraded |
| `o` | troops, target | Transport sent |
| `l` | unit, level, cause, destroyer, troops aboard | Own unit lost |
| `k` | unit, level, cause, owner, troops aboard | Unit of another player destroyed |
| `c` | unit, level, previous owner | Captured |
| `p` | unit, level, new owner | Lost by capture |
| `N` | bomb, target | Bomb launched |
| `L` | bomb, target | Bomb landed |
| `I` | bomb, owner, player it was aimed at | Bomb shot down |
| `B` | partner | Alliance broken |
| `Q` | player | Player conquered |
| `D` | 1 offline, 0 back | Connection |

Units: `tr` transport, `ws` warship, `ts` trade ship, `po` port, `si` silo, `dp` defense post, `sa` SAM, `ci` city, `fa` factory, `ab` atom bomb, `hb` hydrogen bomb, `mi` MIRV, `mw` warhead.
Causes: `c` shells, `n` other attacker, `q` defense post lost with its land, `f` friendly bomb, `x` other.

## Checks

| Check | Command |
| :--- | :--- |
| Formulas and balance rules | `cargo test` |
| Recorder, worker and bundle | `node --test "worker/*.test.mjs"` |
| Stored facts against the current formulas | `HVN_FACTS_DIR=<folder> cargo test real_facts -- --ignored` |
| Real matches: hashes, cross-check, OpenFront's stats | `node worker/audit-facts.mjs --out <folder>` |
| Fast loop against the engine's normal loop | `node worker/audit-facts.mjs --parity` |

### Audit of 2026-12-26

133 real matches from all 31 engine versions in use and 124 maps, with 3,578 players:

- Every state hash matched, and every match passed the cross-check and the balance rules.
- For 48 matches OpenFront's stored stats were taken at the same tick as ours: 1,014 players, 16,224 counters, no difference.
- For the others OpenFront's stats were taken earlier in the match. No counter of ours was ever lower.
- In 6 matches from 6 engine versions the fast loop and the engine's normal loop gave byte-identical facts.

This proves the counters the engine also keeps. Those it does not keep, such as front contact, idle growth and donation quality, rest on the balance rules and the unit tests. If one of their formulas turns out to be wrong, `--rederive-features` corrects it from the stored facts.
