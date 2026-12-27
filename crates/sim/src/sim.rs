//! Simulation runtime: calendar synchronisation, monthly economy, yearly
//! demography/events, the detailed per-tick cohort, player commands, and
//! the world hash used for determinism tests (and later LAN checks).
//!
//! Two time granularities share one state:
//!
//! * **Detailed** (`step_tick`, 10 game-minutes): only the focused
//!   settlement's people run routines/needs. Everything else is untouched.
//! * **Historical** (`fast_forward_years`): months and years are processed
//!   in bulk with no per-tick work. This is what makes "skip 200 years"
//!   cheap: a year costs O(settlements + persons) aggregate updates, not
//!   51_840 ticks × persons.
//!
//! Determinism rules enforced throughout:
//! * all rolls come from the counter-based RNG keyed by stable ids;
//! * iteration is always over `Vec` order (= id order); no hash maps;
//! * all math is integer math (permille), so results are platform-stable;
//! * `sync_calendar` processes each month/year exactly once, whether time
//!   passed in Detailed or Historical mode.

use crate::calendar::*;
use crate::gen::{compute_fertility, make_person, CH_FERT};
use crate::model::*;
use crate::names;
use crate::rng::{hash_at, hash_keys, roll_permille, Rng};

/// Seasonal share of the annual food production, per month-in-year
/// (0=Spring start). Sums to 1200 so an average month is `annual/12`
/// scaled by `weight/100`... precisely: monthly = annual × w / 1200.
const MONTH_WEIGHTS: [i64; 12] = [30, 40, 50, 70, 90, 110, 180, 200, 170, 110, 80, 70];

/// Cap on people simulated per-tick in Detailed mode (focused cohort).
pub const DETAILED_CAP: u32 = 2000;

struct RoleCtx {
    coastal: bool,
    biome: u8,
    has_mine: bool,
    mineral: u16,
    policy: u8,
    buildings: u32,
    population: u32,
    at_war: bool,
}

impl World {
    // ------------------------------------------------------------------
    // Small helpers
    // ------------------------------------------------------------------
    pub fn xy_of(&self, idx: u32) -> (u32, u32) {
        (idx % self.width, idx / self.width)
    }

    pub fn manhattan(&self, a: u32, b: u32) -> i64 {
        let (ax, ay) = self.xy_of(a);
        let (bx, by) = self.xy_of(b);
        (ax as i64 - bx as i64).abs() + (ay as i64 - by as i64).abs()
    }

    /// Is this cell on/adjacent to ocean?
    pub fn is_coastal(&self, idx: u32) -> bool {
        let (x, y) = self.xy_of(idx);
        let w = self.width as i32;
        let h = self.height as i32;
        for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let (nx, ny) = (x as i32 + dx, y as i32 + dy);
            if nx >= 0 && ny >= 0 && nx < w && ny < h {
                let n = (ny as u32 * self.width + nx as u32) as usize;
                if self.cells[n].biome == BIOME_OCEAN {
                    return true;
                }
            }
        }
        self.cells[idx as usize].biome == BIOME_COAST
    }

    /// Cached population (occupation headcounts sum; refreshed yearly and
    /// after structural changes such as founding).
    pub fn population_of(&self, sid: u32) -> u32 {
        self.settlements
            .get(sid as usize)
            .map(|s| s.occ_counts.iter().sum())
            .unwrap_or(0)
    }

    pub fn alive_count(&self) -> u32 {
        self.persons.iter().filter(|p| p.alive).count() as u32
    }

    pub fn year(&self) -> i32 {
        year_of(self.tick)
    }

    fn push_record(
        &mut self,
        kind: u8,
        a: u32,
        b: u32,
        c: u32,
        x: i64,
        y: i64,
        caused_by: u32,
    ) -> u32 {
        let id = self.chronicle.len() as u32;
        let tick = self.tick;
        self.chronicle.push(ChronicleRecord {
            tick,
            kind,
            a,
            b,
            c,
            x,
            y,
            caused_by,
        });
        id
    }

    /// Foods available in a settlement's region: its own biome basket plus
    /// neighbouring biomes (radius 1) plus fish if it has a Dock/coast.
    pub fn settlement_basket(&self, sid: u32) -> Vec<u8> {
        let s = &self.settlements[sid as usize];
        let mut out: Vec<u8> = Vec::new();
        let push_biome = |biome: u8, out: &mut Vec<u8>| {
            for &f in biome_foods(biome) {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        };
        push_biome(self.cells[s.cell as usize].biome, &mut out);
        let (x, y) = self.xy_of(s.cell);
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx >= 0 && ny >= 0 && nx < self.width as i32 && ny < self.height as i32 {
                    let n = (ny as u32 * self.width + nx as u32) as usize;
                    push_biome(self.cells[n].biome, &mut out);
                }
            }
        }
        if s.has(BLD_DOCK) && !out.contains(&FOOD_FISH) {
            out.push(FOOD_FISH);
        }
        out
    }

    pub fn recompute_capacity(&mut self, sid: u32) {
        let s = &self.settlements[sid as usize];
        let cell = &self.cells[s.cell as usize];
        if cell.biome == BIOME_OCEAN {
            self.settlements[sid as usize].capacity = 0;
            return;
        }
        let mut cap: i64 = 36 + (cell.fertility as i64) / 8;
        if self.is_coastal(s.cell) {
            cap += 25;
        }
        if s.has(BLD_MARKET) {
            cap += 45;
        }
        if s.has(BLD_WALL) {
            cap += 15;
        }
        if s.has(BLD_GRANARY) {
            cap += 10;
        }
        cap += s.mine_depth as i64 * 25;
        self.settlements[sid as usize].capacity = cap.clamp(10, 50_000) as u32;
    }

    pub fn recompute_faction_power(&mut self) {
        let mut power = vec![0i64; self.factions.len()];
        for s in &self.settlements {
            if !s.active {
                continue;
            }
            let pop = s.occ_counts.iter().sum::<u32>() as i64;
            power[s.faction as usize] += pop + 100 + s.goods / 10;
        }
        for (i, f) in self.factions.iter_mut().enumerate() {
            f.power = power.get(i).copied().unwrap_or(0);
        }
    }

    // ------------------------------------------------------------------
    // Roster: headcounts, favourite-food share, trait composition,
    // role assignment for new adults, leader succession.
    // ------------------------------------------------------------------
    pub fn refresh_roster(&mut self, year: i32) {
        let n_s = self.settlements.len();
        if n_s == 0 {
            return;
        }
        // Phase A (immutable): contexts, baskets, leader election scan.
        let mut ctxs: Vec<RoleCtx> = Vec::with_capacity(n_s);
        let mut baskets: Vec<Vec<u8>> = Vec::with_capacity(n_s);
        for sid in 0..n_s as u32 {
            let s = &self.settlements[sid as usize];
            ctxs.push(RoleCtx {
                coastal: self.is_coastal(s.cell),
                biome: self.cells[s.cell as usize].biome,
                has_mine: s.has(BLD_MINE),
                mineral: self.cells[s.cell as usize].mineral,
                policy: s.policy,
                buildings: s.buildings,
                population: 0,
                at_war: !self.factions[s.faction as usize].wars.is_empty(),
            });
            baskets.push(self.settlement_basket(sid));
        }

        // Leader election: track best candidate per settlement + existence.
        let mut has_leader = vec![false; n_s];
        let mut best_candidate: Vec<Option<(i64, u32)>> = vec![None; n_s];
        let mut counts: Vec<[u32; OCC_COUNT]> = vec![[0; OCC_COUNT]; n_s];
        let mut big_eaters: Vec<u32> = vec![0; n_s];
        let mut fav_ok: Vec<u32> = vec![0; n_s];
        let mut diligent_w: Vec<u32> = vec![0; n_s];
        let mut lazy_w: Vec<u32> = vec![0; n_s];
        let mut kind_w: Vec<u32> = vec![0; n_s];
        let mut cruel_w: Vec<u32> = vec![0; n_s];
        let mut generous_w: Vec<u32> = vec![0; n_s];
        let mut workers: Vec<u32> = vec![0; n_s];

        for p in &self.persons {
            if !p.alive || (p.home as usize) >= n_s {
                continue;
            }
            let h = p.home as usize;
            counts[h][p.occupation as usize] += 1;
            if has_trait(p.traits, TRAIT_BIG_EATER) {
                big_eaters[h] += 1;
            }
            if baskets[h].contains(&p.favorite_food) {
                fav_ok[h] += 1;
            }
            let age = p.age_at(year);
            if p.is_adult(year) {
                if p.occupation != OCC_LEADER {
                    workers[h] += 1;
                    if has_trait(p.traits, TRAIT_DILIGENT) {
                        diligent_w[h] += 1;
                    }
                    if has_trait(p.traits, TRAIT_LAZY) {
                        lazy_w[h] += 1;
                    }
                }
                if has_trait(p.traits, TRAIT_KIND) {
                    kind_w[h] += 1;
                }
                if has_trait(p.traits, TRAIT_GENEROUS) {
                    generous_w[h] += 1;
                }
                if has_trait(p.traits, TRAIT_CRUEL) {
                    cruel_w[h] += 1;
                }
                if p.leader_of == p.home {
                    has_leader[h] = true;
                } else {
                    let mut score = p.skills[SKILL_DIPLOMACY] as i64 * 3
                        + (age as i64) / 3
                        + (hash_at(self.seed, p.id as u64, year as u64, CH_LIFE) % 20) as i64;
                    if has_trait(p.traits, TRAIT_AMBITIOUS) {
                        score += 40;
                    }
                    if has_trait(p.traits, TRAIT_STUBBORN) {
                        score += 10; // stubborn elders make stubborn rulers
                    }
                    let better = match best_candidate[h] {
                        None => true,
                        Some((bs, _)) => score > bs,
                    };
                    if better {
                        best_candidate[h] = Some((score, p.id));
                    }
                }
            }
        }
        for (i, c) in ctxs.iter_mut().enumerate() {
            c.population = counts[i].iter().sum();
        }

        // Phase B (mutable): apply leaders, then role assignments.
        for sid in 0..n_s {
            if !has_leader[sid] && self.settlements[sid].active {
                if let Some((_, pid)) = best_candidate[sid] {
                    let p = &mut self.persons[pid as usize];
                    p.occupation = OCC_LEADER;
                    p.leader_of = sid as u32;
                }
            }
        }

        let seed = self.seed;
        for p in self.persons.iter_mut() {
            if !p.alive || (p.home as usize) >= n_s {
                continue;
            }
            let sid = p.home as usize;
            if p.occupation == OCC_LEADER && p.leader_of == p.home {
                continue;
            }
            let age = p.age_at(year);
            if age < 16 {
                p.occupation = OCC_CHILD;
                continue;
            }
            if age >= 70 {
                p.occupation = if p.skills[SKILL_DIPLOMACY] >= 4 {
                    OCC_SCHOLAR
                } else {
                    OCC_CRAFTER
                };
                continue;
            }
            let ctx = &ctxs[sid];
            let needs_role = p.occupation == OCC_CHILD
                || (p.occupation == OCC_LEADER && p.leader_of == NONE_ID)
                || (p.occupation == OCC_MINER && !ctx.has_mine)
                || (p.occupation == OCC_FISHER && !ctx.coastal);
            if needs_role {
                p.occupation = assign_role(seed, p, ctx, year as u64);
            }
        }

        // Phase C: write aggregates back.
        for sid in 0..n_s {
            let pop: u32 = counts[sid].iter().sum();
            let s = &mut self.settlements[sid];
            // Recompute counts after reassignment (cheap: recount now).
            s.big_eater_permille = if pop > 0 {
                1000 + 600 * big_eaters[sid] / pop.max(1)
            } else {
                1000
            };
            s.fav_share = if pop > 0 { 1000 * fav_ok[sid] / pop } else { 500 };
            let w = workers[sid].max(1);
            s.work_permille = (1000 + 300 * diligent_w[sid] / w - 250 * lazy_w[sid] / w)
                .clamp(500, 1600);
            let adults = counts[sid].iter().sum::<u32>().max(1) as i64;
            let kindish = (kind_w[sid] + generous_w[sid]) as i64;
            s.morale_drift =
                ((kindish - cruel_w[sid] as i64) * 1000 / adults / 25).clamp(-40, 40) as i32;
        }
        // Final recount of occupations after assignments.
        let mut final_counts: Vec<[u32; OCC_COUNT]> = vec![[0; OCC_COUNT]; n_s];
        for p in &self.persons {
            if p.alive && (p.home as usize) < n_s {
                final_counts[p.home as usize][p.occupation as usize] += 1;
            }
        }
        for sid in 0..n_s {
            self.settlements[sid].occ_counts = final_counts[sid];
        }
    }

    // ------------------------------------------------------------------
    // Calendar synchronisation (months & years exactly once)
    // ------------------------------------------------------------------
    pub fn sync_calendar(&mut self) {
        loop {
            let next_month_tick = (self.last_month_done + 1) * TICKS_PER_MONTH;
            if self.tick < next_month_tick {
                break;
            }
            let m = self.last_month_done;
            self.process_month(m);
            self.last_month_done += 1;
            if self.last_month_done % MONTHS_PER_YEAR == 0 {
                let y = self.last_year_done;
                self.process_year(y);
                self.last_year_done += 1;
            }
        }
    }

    /// Advance time in Historical mode: `years` whole years, no detailed
    /// per-tick work. This is the "fast-forward through centuries" path.
    pub fn fast_forward_years(&mut self, years: i32) {
        if years <= 0 {
            return;
        }
        self.tick += years as u64 * TICKS_PER_YEAR;
        self.sync_calendar();
    }

    // ------------------------------------------------------------------
    // Monthly step: production, consumption, mining, trade income, morale
    // ------------------------------------------------------------------
    fn process_month(&mut self, month_abs: u64) {
        let year = (month_abs / MONTHS_PER_YEAR) as i32;
        let mi = (month_abs % MONTHS_PER_YEAR) as usize;
        let weight = MONTH_WEIGHTS[mi];

        // Immutable snapshot of per-settlement monthly context.
        struct MCtx {
            cell: u32,
            fertility: u16,
            biome: u8,
            coastal: bool,
            depth_layers: u8,
            mineral_before: u16,
            weather: i64,
            layer_mineral_now: u16,
            pop: u32,
        }
        let mut ctxs: Vec<MCtx> = Vec::with_capacity(self.settlements.len());
        for (sid, s) in self.settlements.iter().enumerate() {
            let cell = &self.cells[s.cell as usize];
            let depth = if s.has(BLD_MINE) {
                s.mine_depth.min(cell.depth_layers.saturating_sub(1))
            } else {
                0
            };
            ctxs.push(MCtx {
                cell: s.cell,
                fertility: cell.fertility,
                biome: cell.biome,
                coastal: self.is_coastal(s.cell),
                depth_layers: cell.depth_layers,
                mineral_before: cell.mineral,
                weather: 600 + (hash_at(self.seed, month_abs, sid as u64, CH_WEATHER) % 800) as i64,
                layer_mineral_now: layer_mineral(self.seed, s.cell, depth, cell.mineral),
                pop: s.occ_counts.iter().sum(),
            });
        }

        let mut mineral_deplete: Vec<(u32, u16)> = Vec::new();
        let mut exhausted_notes: Vec<u32> = Vec::new();

        for (sid, s) in self.settlements.iter_mut().enumerate() {
            if !s.active {
                continue;
            }
            let ctx = &ctxs[sid];
            let pop = ctx.pop.max(1) as i64;
            let work = s.work_permille as i64;

            let farmers = s.occ_counts[OCC_FARMER as usize] as i64;
            let fishers = s.occ_counts[OCC_FISHER as usize] as i64;
            let hunters = s.occ_counts[OCC_HUNTER as usize] as i64;
            let miners = s.occ_counts[OCC_MINER as usize] as i64;
            let traders = s.occ_counts[OCC_TRADER as usize] as i64;

            let farm_bld: i64 = if s.has(BLD_FARM) { 1500 } else { 1000 };
            let annual_farm = farmers * 950 * (400 + ctx.fertility as i64) / 1000 * farm_bld
                / 1000 * work / 1000;
            let annual_fish = if ctx.coastal { fishers * 900 * work / 1000 } else { 0 };
            let hunter_base: i64 = match ctx.biome {
                BIOME_FOREST | BIOME_JUNGLE | BIOME_TAIGA => 550,
                BIOME_SAVANNA | BIOME_PLAINS => 200,
                _ => 60,
            };
            let annual_hunt = hunters * hunter_base * work / 1000;
            let annual_food = annual_farm + annual_fish + annual_hunt;

            let prod = annual_food * weight * ctx.weather / 1_200_000;
            let cons = pop * 30 * s.big_eater_permille as i64 / 1000;
            s.food += prod - cons;

            // Mining income + depletion of the surface deposit estimate.
            if s.has(BLD_MINE) && miners > 0 && !s.mine_exhausted {
                s.goods += miners * ctx.layer_mineral_now as i64 / 300;
                let deplete = ((miners / 8) as u16).max(0);
                mineral_deplete.push((ctx.cell, deplete));
                if ctx.mineral_before < 90 {
                    s.mine_exhausted = true;
                    exhausted_notes.push(sid as u32);
                }
            }
            // Trade income (abstract market throughput).
            if traders > 0 {
                let rate: i64 = if s.has(BLD_MARKET) { 9 } else { 5 };
                let pol: i64 = if s.policy == POLICY_TRADE { 1300 } else { 1000 };
                s.goods += traders * rate * pol / 1000 * work / 1000;
            }

            // Spoilage.
            if s.food > 0 {
                let divisor: i64 = if s.has(BLD_GRANARY) { 200 } else { 50 };
                s.food -= s.food / divisor;
            }
            if s.food < 0 {
                s.food = 0;
            }

            let need30 = pop * 30;
            if s.food < need30 {
                s.months_hungry += 1;
                s.hungry_this_year = true;
            } else {
                s.months_hungry = 0;
            }

            // Morale drifts towards a target built from lived conditions.
            let food_days = (s.food / pop).min(400) as i32;
            let mut target: i32 = 520;
            target += ((food_days - 90) / 2).clamp(-280, 180);
            target += (s.fav_share as i32 - 500) / 5;
            target += s.morale_drift;
            if s.has(BLD_MARKET) {
                target += 45;
            }
            if self.factions[s.faction as usize].wars.is_empty() == false {
                target -= 70;
            }
            if year <= s.plague_until {
                target -= 160;
            }
            if ctx.pop > s.capacity {
                target -= 120;
            }
            let diff = target - s.morale;
            s.morale = (s.morale + (diff / 5).clamp(-25, 25)).clamp(0, 1000);
            let _ = ctx.depth_layers;
        }

        for (cell, amount) in mineral_deplete {
            let c = &mut self.cells[cell as usize];
            c.mineral = c.mineral.saturating_sub(amount);
        }
        for sid in exhausted_notes {
            let depth = self.settlements[sid as usize].mine_depth as i64;
            self.push_record(REC_MINE_EXHAUSTED, sid, NONE_ID, NONE_ID, 0, depth, NONE_ID);
        }
    }

    // ------------------------------------------------------------------
    // Yearly step: climate, deaths, births, founding, migration, trade,
    // wars, plague, abandonment.
    // ------------------------------------------------------------------
    fn process_year(&mut self, year: i32) {
        if year % 5 == 0 {
            self.apply_climate(year);
        }

        let n_s = self.settlements.len();
        // Snapshots used by later phases (avoid borrow tangles).
        let hungry_snap: Vec<bool> = self
            .settlements
            .iter()
            .map(|s| s.months_hungry >= 2 || s.hungry_this_year)
            .collect();
        let plague_snap: Vec<bool> =
            self.settlements.iter().map(|s| year <= s.plague_until).collect();

        // --- deaths -------------------------------------------------------
        let mut deaths_per: Vec<u32> = vec![0; n_s];
        let mut leader_deaths: Vec<(u32, u32)> = Vec::new(); // (person, settlement)
        for p in self.persons.iter_mut() {
            if !p.alive {
                continue;
            }
            let age = p.age_at(year);
            let mut mort: i64 = match age {
                i32::MIN..=5 => 6,
                6..=15 => 2,
                16..=45 => 3,
                46..=60 => 6,
                61..=75 => 18,
                76..=90 => 45,
                _ => 110,
            };
            if has_trait(p.traits, TRAIT_SICKLY) {
                mort *= 2;
            }
            if has_trait(p.traits, TRAIT_HARDY) {
                mort = mort * 6 / 10;
            }
            let home = p.home as usize;
            if home < n_s {
                if hungry_snap[home] {
                    mort += 40;
                }
                if plague_snap[home] {
                    mort += 120;
                }
            }
            let mut roll = (hash_at(self.seed, year as u64, p.id as u64, CH_DEATH) % 1000) as i64;
            if has_trait(p.traits, TRAIT_LUCKY) && roll >= mort {
                let reroll =
                    (hash_at(self.seed, year as u64, p.id as u64, CH_DEATH + 77) % 1000) as i64;
                roll = reroll.min(roll);
            }
            if has_trait(p.traits, TRAIT_UNLUCKY) {
                mort += 5;
            }
            if roll < mort {
                p.alive = false;
                p.death_year = year;
                if home < n_s {
                    deaths_per[home] += 1;
                }
                if p.leader_of != NONE_ID {
                    leader_deaths.push((p.id, p.leader_of));
                    p.leader_of = NONE_ID;
                    p.occupation = OCC_CRAFTER;
                }
            }
        }
        for (pid, sid) in leader_deaths {
            let age = year - self.persons[pid as usize].birth_year;
            self.push_record(REC_LEADER_DIED, sid, pid, NONE_ID, age as i64, 0, NONE_ID);
        }
        // Famine records (once per hungry year per settlement with deaths).
        for sid in 0..n_s {
            if hungry_snap[sid] && deaths_per[sid] > 2 && self.settlements[sid].active {
                let rec = self.push_record(
                    REC_FAMINE,
                    sid as u32,
                    NONE_ID,
                    NONE_ID,
                    deaths_per[sid] as i64,
                    0,
                    NONE_ID,
                );
                self.settlements[sid].last_crisis_record = rec;
            }
        }

        // --- births -------------------------------------------------------
        let births_plan: Vec<(u32, u32)> = (0..n_s as u32)
            .filter_map(|sid| {
                let s = &self.settlements[sid as usize];
                if !s.active {
                    return None;
                }
                let pop = s.occ_counts.iter().sum::<u32>();
                if pop == 0 {
                    return None;
                }
                let mut rate: i64 = 14 + (s.morale.max(0) / 110) as i64; // 14..23 per mille
                if hungry_snap[sid as usize] {
                    rate = rate * 2 / 5;
                }
                // Stochastic rounding: per-town integer flooring would
                // otherwise eat ~40% of all births in small towns.
                let raw = pop as i64 * rate;
                let mut births = raw / 1000;
                if (hash_at(self.seed, year as u64, sid as u64, CH_LIFE + 55) % 1000) < (raw % 1000) as u64 {
                    births += 1;
                }
                births = births.max(0);
                let headroom = s.capacity.saturating_sub(pop) as i64;
                births = births.min(headroom.max(0)).min(400);
                if births > 0 {
                    Some((sid, births as u32))
                } else {
                    None
                }
            })
            .collect();
        for (sid, count) in births_plan {
            let s = &self.settlements[sid as usize];
            let (home_cell, faction_id) = (s.cell, s.faction);
            let mut rng = Rng::new(hash_keys(self.seed, year as u64, sid as u64, CH_LIFE));
            for _ in 0..count {
                let id = self.persons.len() as u32;
                let p = make_person(&mut rng, id, home_cell, sid, (faction_id % 4) as u8, year, &self.cells);
                self.persons.push(p);
            }
        }

        // Refresh headcounts/roles/succession before decisions that need pop.
        self.refresh_roster(year);

        // --- founding expeditions -----------------------------------------
        let founding_candidates: Vec<u32> = (0..n_s as u32)
            .filter(|&sid| {
                let s = &self.settlements[sid as usize];
                if !s.active || hungry_snap[sid as usize] {
                    return false;
                }
                let pop = s.occ_counts.iter().sum::<u32>();
                pop > (s.capacity as u64 * 85 / 100) as u32 && pop >= 40
            })
            .collect();
        for sid in founding_candidates {
            let chance: u32 = if self.settlements[sid as usize].policy == POLICY_EXPANSIONIST {
                800
            } else {
                500
            };
            if !roll_permille(self.seed, year as u64, sid as u64, CH_LIFE, chance) {
                continue;
            }
            if let Some(cell) = self.find_expansion_cell(sid) {
                let faction = self.settlements[sid as usize].faction;
                self.found_settlement_at(cell, faction, sid, NONE_ID, year);
            }
        }

        // --- individual migration ------------------------------------------
        self.yearly_migration(year, &hungry_snap);

        // --- trade caravans -------------------------------------------------
        self.yearly_trade(year);

        // --- wars ------------------------------------------------------------
        self.yearly_wars(year);

        // --- plague spread/start/end -----------------------------------------
        for sid in 0..n_s as u32 {
            let s = &self.settlements[sid as usize];
            if s.plague_record != NONE_ID && s.plague_until == year - 1 {
                let rec = s.plague_record;
                self.push_record(REC_PLAGUE_END, sid, NONE_ID, NONE_ID, 0, 0, rec);
                self.settlements[sid as usize].plague_record = NONE_ID;
            }
        }
        let plague_starts: Vec<u32> = (0..n_s as u32)
            .filter(|&sid| {
                let s = &self.settlements[sid as usize];
                s.active
                    && year > s.plague_until
                    && s.occ_counts.iter().sum::<u32>() > 80
                    && roll_permille(self.seed, year as u64, sid as u64, CH_PLAGUE, 12)
            })
            .collect();
        for sid in plague_starts {
            let dur = 1 + (hash_at(self.seed, year as u64, sid as u64, CH_PLAGUE + 5) % 3) as i32;
            let rec = self.push_record(REC_PLAGUE_START, sid, NONE_ID, NONE_ID, dur as i64, 0, NONE_ID);
            let s = &mut self.settlements[sid as usize];
            s.plague_until = year + dur;
            s.plague_record = rec;
        }
        // Spread along neighbour links.
        let plague_sources: Vec<u32> = (0..n_s as u32)
            .filter(|&sid| {
                let s = &self.settlements[sid as usize];
                s.active && year <= s.plague_until && s.plague_record != NONE_ID
            })
            .collect();
        for src in plague_sources {
            if !roll_permille(self.seed, year as u64, src as u64 + 1000, CH_PLAGUE, 300) {
                continue;
            }
            let src_cell = self.settlements[src as usize].cell;
            let mut targets: Vec<u32> = Vec::new();
            for (tsid, ts) in self.settlements.iter().enumerate() {
                if tsid as u32 == src || !ts.active || year <= ts.plague_until {
                    continue;
                }
                if ts.occ_counts.iter().sum::<u32>() <= 40 {
                    continue;
                }
                if self.manhattan(src_cell, ts.cell) <= 14 {
                    targets.push(tsid as u32);
                }
            }
            if targets.is_empty() {
                continue;
            }
            let pick = (hash_at(self.seed, year as u64, src as u64, CH_PLAGUE + 9)
                % targets.len() as u64) as usize;
            let dst = targets[pick];
            let dur = 1 + (hash_at(self.seed, year as u64, dst as u64, CH_PLAGUE + 5) % 2) as i32;
            let cause = self.settlements[src as usize].plague_record;
            let rec = self.push_record(REC_PLAGUE_START, dst, src, NONE_ID, dur as i64, 0, cause);
            let s = &mut self.settlements[dst as usize];
            s.plague_until = year + dur;
            s.plague_record = rec;
        }

        // --- abandonment of dying settlements --------------------------------
        let mut abandon: Vec<u32> = Vec::new();
        for sid in 0..n_s as u32 {
            let s = &mut self.settlements[sid as usize];
            if !s.active {
                continue;
            }
            let pop = s.occ_counts.iter().sum::<u32>();
            if pop < 8 {
                s.low_years += 1;
                if s.low_years >= 3 {
                    abandon.push(sid);
                }
            } else {
                s.low_years = 0;
            }
        }
        for sid in abandon {
            self.settlements[sid as usize].active = false;
            self.settlements[sid as usize].buildings = 0;
            let cell = self.settlements[sid as usize].cell;
            self.cells[cell as usize].settlement = NONE_ID;
            self.settlements_version += 1;
            self.push_record(REC_ABANDONED, sid, NONE_ID, NONE_ID, 0, 0, NONE_ID);
            // Remaining residents drift to the nearest living town.
            let mut best: Option<(i64, u32)> = None;
            for (oid, o) in self.settlements.iter().enumerate() {
                if oid as u32 == sid || !o.active {
                    continue;
                }
                let d = self.manhattan(cell, o.cell);
                if best.map_or(true, |(bd, _)| d < bd) {
                    best = Some((d, oid as u32));
                }
            }
            if let Some((_, dest)) = best {
                let dest_cell = self.settlements[dest as usize].cell;
                for p in self.persons.iter_mut() {
                    if p.alive && p.home == sid {
                        p.home = dest;
                        p.cell = dest_cell;
                        p.layer = 0;
                        if p.leader_of == sid {
                            p.leader_of = NONE_ID;
                        }
                    }
                }
            }
        }

        if year % 25 == 0 {
            self.recompute_territory_all();
        }
        self.recompute_faction_power();
        for s in self.settlements.iter_mut() {
            s.hungry_this_year = false;
        }
        // Dynasties need re-election after abandonment moves.
        self.refresh_roster(year);
    }

    fn yearly_migration(&mut self, year: i32, hungry_snap: &[bool]) {
        let n_s = self.settlements.len();
        let attract: Vec<i32> = (0..n_s as u32).map(|sid| self.attractiveness(sid, year)).collect();
        let total_pop: u32 = self.settlements.iter().map(|s| s.occ_counts.iter().sum::<u32>()).sum();
        let max_moves = (total_pop / 20 + 10) as usize;
        let mut moves: Vec<(u32, u32)> = Vec::new();

        // Immutable relation snapshot.
        let relations: Vec<Vec<i32>> =
            self.factions.iter().map(|f| f.relations.clone()).collect();
        let factions_of: Vec<u32> = self.settlements.iter().map(|s| s.faction).collect();

        for p in self.persons.iter_mut() {
            if moves.len() >= max_moves {
                break;
            }
            if !p.alive || !p.is_adult(year) {
                continue;
            }
            let home = p.home as usize;
            if home >= n_s {
                continue;
            }
            let home_attr = attract[home];
            let mut desire: i64 = 25;
            if hungry_snap.get(home).copied().unwrap_or(false) {
                desire += 190;
            }
            if (p.satisfaction as i64) < 350 {
                desire += 120;
            }
            if home_attr < 350 {
                desire += 120;
            }
            if has_trait(p.traits, TRAIT_AMBITIOUS) {
                desire += 70;
            }
            if has_trait(p.traits, TRAIT_CURIOUS) {
                desire += 90;
            }
            if has_trait(p.traits, TRAIT_FLEXIBLE) {
                desire += 50;
            }
            if has_trait(p.traits, TRAIT_LONER) {
                desire += 45;
            }
            if has_trait(p.traits, TRAIT_COWARD) && !self.factions[factions_of[home] as usize].wars.is_empty() {
                desire += 100;
            }
            if has_trait(p.traits, TRAIT_STUBBORN) {
                desire -= 130;
            }
            if has_trait(p.traits, TRAIT_SOCIABLE) {
                desire -= 60;
            }
            if has_trait(p.traits, TRAIT_BRAVE) && !self.factions[factions_of[home] as usize].wars.is_empty() {
                desire -= 50;
            }
            if desire <= 0 {
                continue;
            }
            let mut roll = (hash_at(self.seed, year as u64, p.id as u64, CH_MIGRATION) % 1000) as i64;
            if has_trait(p.traits, TRAIT_LUCKY) && roll >= desire {
                let reroll =
                    (hash_at(self.seed, year as u64, p.id as u64, CH_MIGRATION + 31) % 1000) as i64;
                roll = roll.min(reroll);
            }
            if roll >= desire {
                continue;
            }
            // Choose the most attractive reachable settlement.
            let home_cell = self.settlements[home].cell;
            let home_faction = factions_of[home] as usize;
            let mut best: Option<(i64, u32)> = None;
            for (dsid, ds) in self.settlements.iter().enumerate() {
                if dsid == home || !ds.active {
                    continue;
                }
                let df = ds.faction as usize;
                if df != home_faction && relations[home_faction].get(df).copied().unwrap_or(0) <= -400 {
                    continue;
                }
                let dist = {
                    let (ax, ay) = (home_cell % self.width, home_cell / self.width);
                    let (bx, by) = (ds.cell % self.width, ds.cell / self.width);
                    (ax as i64 - bx as i64).abs() + (ay as i64 - by as i64).abs()
                };
                if dist > 16 {
                    continue;
                }
                let mut score = attract[dsid] as i64;
                let dpop = ds.occ_counts.iter().sum::<u32>();
                if has_trait(p.traits, TRAIT_LONER) && dpop < 60 {
                    score += 50;
                }
                if has_trait(p.traits, TRAIT_CURIOUS) && dpop < 90 {
                    score += 40;
                }
                if score <= home_attr as i64 + 60 {
                    continue;
                }
                if best.map_or(true, |(bs, _)| score > bs) {
                    best = Some((score, dsid as u32));
                }
            }
            if let Some((_, dest)) = best {
                p.home = dest;
                p.cell = self.settlements[dest as usize].cell;
                p.layer = 0;
                if p.leader_of == home as u32 {
                    p.leader_of = NONE_ID;
                    if p.occupation == OCC_LEADER {
                        p.occupation = OCC_CRAFTER;
                    }
                }
                moves.push((home as u32, dest));
            }
        }

        if moves.is_empty() {
            return;
        }
        moves.sort_unstable();
        let mut i = 0;
        while i < moves.len() {
            let mut j = i + 1;
            while j < moves.len() && moves[j] == moves[i] {
                j += 1;
            }
            let count = (j - i) as i64;
            if count >= 6 {
                let (from, to) = moves[i];
                let cause = self.settlements[from as usize].last_crisis_record;
                self.push_record(REC_MIGRATION, from, to, NONE_ID, count, 0, cause);
            }
            i = j;
        }
    }

    /// Settlement attractiveness for migration (higher = people move here).
    pub fn attractiveness(&self, sid: u32, year: i32) -> i32 {
        let s = &self.settlements[sid as usize];
        if !s.active {
            return -5000;
        }
        let pop = self.population_of(sid).max(1) as i64;
        let food_days = (s.food / pop).min(365);
        let mut score: i64 = 400 + ((food_days - 90) / 2) + (s.morale as i64) / 4;
        if pop as u32 > s.capacity {
            score -= 150;
        }
        score += (s.goods / pop).clamp(-60, 60);
        if s.has(BLD_MARKET) {
            score += 30;
        }
        if year <= s.plague_until {
            score -= 120;
        }
        if !self.factions[s.faction as usize].wars.is_empty() {
            score -= 50;
        }
        score as i32
    }

    fn yearly_trade(&mut self, _year: i32) {
        let n_s = self.settlements.len();
        for from in 0..n_s as u32 {
            let (f_faction, f_cell, f_policy, f_has_dock) = {
                let s = &self.settlements[from as usize];
                (s.faction, s.cell, s.policy, s.has(BLD_DOCK))
            };
            let (from_pop, from_food) = {
                let s = &self.settlements[from as usize];
                (s.occ_counts.iter().sum::<u32>() as i64, s.food)
            };
            if from_pop == 0 {
                continue;
            }
            let surplus_days = from_food / from_pop;
            let threshold = if f_policy == POLICY_FOOD_FIRST { 400 } else { 270 };
            if surplus_days <= threshold {
                continue;
            }
            let range = if f_has_dock { 18 } else { 10 };
            let rel_row = self.factions[f_faction as usize].relations.clone();
            let mut best: Option<(i64, u32)> = None;
            for to in 0..n_s as u32 {
                if to == from {
                    continue;
                }
                let t = &self.settlements[to as usize];
                if !t.active {
                    continue;
                }
                let tpop = t.occ_counts.iter().sum::<u32>() as i64;
                if tpop == 0 || t.food / tpop >= 60 {
                    continue;
                }
                if t.faction != f_faction
                    && rel_row.get(t.faction as usize).copied().unwrap_or(0) <= -400
                {
                    continue;
                }
                let d = self.manhattan(f_cell, t.cell);
                if d > range || d == 0 {
                    continue;
                }
                if best.map_or(true, |(bd, _)| d < bd) {
                    best = Some((d, to));
                }
            }
            if let Some((_, to)) = best {
                let live_from_food = self.settlements[from as usize].food;
                let live_to_pop =
                    self.settlements[to as usize].occ_counts.iter().sum::<u32>() as i64;
                let live_to_food = self.settlements[to as usize].food;
                let available = live_from_food - from_pop * 240;
                let need = live_to_pop * 120 - live_to_food;
                let transfer = available.min(need);
                if transfer <= 0 {
                    continue;
                }
                self.settlements[from as usize].food -= transfer;
                self.settlements[to as usize].food += transfer;
                let payment = transfer / 15;
                self.settlements[to as usize].goods =
                    (self.settlements[to as usize].goods - payment).max(0);
                self.settlements[from as usize].goods += payment / 10;
                if transfer >= 4000 {
                    self.push_record(REC_TRADE, from, to, NONE_ID, transfer, 0, NONE_ID);
                }
            }
        }
    }

    fn yearly_wars(&mut self, year: i32) {
        let n_s = self.settlements.len();
        let n_f = self.factions.len();
        if n_f < 2 {
            return;
        }
        // Border length per faction pair from territory adjacency: how
        // many cell edges touch between the two factions' lands. Real
        // neighbours always have a border; this (not town distance) is
        // what creates lasting friction.
        let mut border: Vec<Vec<i64>> = vec![vec![0; n_f]; n_f];
        {
            let w = self.width as usize;
            let h = self.height as usize;
            for y in 0..h {
                for x in 0..w {
                    let idx = y * w + x;
                    let f = self.cells[idx].owner_faction;
                    if f == NONE_ID || (f as usize) >= n_f {
                        continue;
                    }
                    if x + 1 < w {
                        let g = self.cells[idx + 1].owner_faction;
                        if g != NONE_ID && g != f && (g as usize) < n_f {
                            border[f as usize][g as usize] += 1;
                            border[g as usize][f as usize] += 1;
                        }
                    }
                    if y + 1 < h {
                        let g = self.cells[idx + w].owner_faction;
                        if g != NONE_ID && g != f && (g as usize) < n_f {
                            border[f as usize][g as usize] += 1;
                            border[g as usize][f as usize] += 1;
                        }
                    }
                }
            }
        }

        // Relations drift + new war declarations.
        let mut new_wars: Vec<(u32, u32)> = Vec::new();
        for f1 in 0..n_f as u32 {
            for f2 in (f1 + 1)..n_f as u32 {
                let blen = border[f1 as usize][f2 as usize];
                let key = f1 as u64 * 31 + f2 as u64;
                let jitter = (hash_at(self.seed, year as u64, key, CH_WAR) % 11) as i64 - 5;
                // Long borders cool steadily; short borders mostly wander.
                let drift = 3 - (blen / 4).min(24) + jitter;
                // Border incidents: the sparks that eventually start wars.
                let mut incident = 0i64;
                if blen >= 6
                    && roll_permille(self.seed, year as u64, key, CH_WAR + 23, (blen * 2).min(120) as u32)
                {
                    incident = 25 + (hash_at(self.seed, year as u64, key, CH_WAR + 29) % 40) as i64;
                }
                for (x, y) in [(f1, f2), (f2, f1)] {
                    let rel = &mut self.factions[x as usize].relations[y as usize];
                    *rel = (*rel + drift as i32 - incident as i32).clamp(-1000, 1000);
                }
                if incident > 0 {
                    self.push_record(REC_BORDER, f1, f2, NONE_ID, incident, blen, NONE_ID);
                }
                let at_war = self.factions[f1 as usize].war_with(f2).is_some();
                let rel = self.factions[f1 as usize].relation_to(f2);
                let power_ok = {
                    let p1 = self.factions[f1 as usize].power.max(1) as f64;
                    let p2 = self.factions[f2 as usize].power.max(1) as f64;
                    (p1 / p2).min(p2 / p1) > 0.35
                };
                let chance = (blen * 8).min(500) as u32;
                if !at_war && blen >= 6 && rel < -320 && power_ok
                    && roll_permille(self.seed, year as u64, key, CH_WAR + 3, chance)
                {
                    new_wars.push((f1, f2));
                }
            }
        }
        for (f1, f2) in new_wars {
            let rec = self.push_record(REC_WAR, f1, f2, NONE_ID, 0, 0, NONE_ID);
            self.factions[f1 as usize].wars.push((f2, rec, 0));
            self.factions[f2 as usize].wars.push((f1, rec, 0));
            for (x, y) in [(f1, f2), (f2, f1)] {
                self.factions[x as usize].relations[y as usize] = -700;
            }
        }

        // Ongoing wars: raids and exhaustion-driven peace.
        let powers: Vec<i64> = self.factions.iter().map(|f| f.power).collect();
        let mut war_pairs: Vec<(u32, u32, u32)> = Vec::new(); // (f1, f2, record)
        for f in &self.factions {
            for &(enemy, rec, _) in &f.wars {
                if f.id < enemy {
                    war_pairs.push((f.id, enemy, rec));
                }
            }
        }
        let mut to_peace: Vec<(u32, u32, u32)> = Vec::new();
        for &(f1, f2, rec) in &war_pairs {
            // Age the war on both sides.
            for f in [f1, f2] {
                let other = if f == f1 { f2 } else { f1 };
                for w in self.factions[f as usize].wars.iter_mut() {
                    if w.0 == other {
                        w.2 += 1;
                    }
                }
            }
            // Raids along the border.
            let attacker = if powers[f1 as usize] >= powers[f2 as usize] { f1 } else { f2 };
            let victim_faction = if attacker == f1 { f2 } else { f1 };
            let mut raid_pairs: Vec<(u32, u32)> = Vec::new(); // (attacker_sid, victim_sid)
            for (i, a) in self.settlements.iter().enumerate() {
                if !a.active || a.faction != attacker {
                    continue;
                }
                for (j, b) in self.settlements.iter().enumerate() {
                    if !b.active || b.faction != victim_faction {
                        continue;
                    }
                    if self.manhattan(a.cell, b.cell) <= 6 {
                        raid_pairs.push((i as u32, j as u32));
                    }
                }
            }
            for (a_sid, v_sid) in raid_pairs {
                if !roll_permille(self.seed, year as u64, a_sid as u64 * 131 + v_sid as u64, CH_WAR + 11, 350) {
                    continue;
                }
                let wall_factor: i64 = if self.settlements[v_sid as usize].has(BLD_WALL) { 40 } else { 100 };
                // Victim adults available to harm (deterministic picks).
                let mut victims: Vec<u32> = Vec::new();
                for p in &self.persons {
                    if p.alive && p.home == v_sid && p.is_adult(year) {
                        victims.push(p.id);
                    }
                }
                let want = (((victims.len() as i64) * 2 / 100).max(1) * wall_factor / 100)
                    .clamp(1, 40) as usize;
                let had_guards = self.settlements[v_sid as usize]
                    .occ_counts
                    .get(OCC_GUARD as usize)
                    .copied()
                    .unwrap_or(0)
                    > 0;
                let mut killed = 0usize;
                for k in 0..want.min(victims.len()) {
                    let pick = (hash_at(self.seed, year as u64, (a_sid as u64) * 977 + k as u64, CH_WAR + 13)
                        % victims.len() as u64) as usize;
                    let pid = victims[pick];
                    let p = &mut self.persons[pid as usize];
                    if p.alive {
                        p.alive = false;
                        p.death_year = year;
                        if p.leader_of != NONE_ID {
                            p.leader_of = NONE_ID;
                        }
                        killed += 1;
                    }
                }
                let loot = self.settlements[v_sid as usize].food / 5;
                self.settlements[v_sid as usize].food -= loot;
                self.settlements[a_sid as usize].food += loot / 2;
                let vs = &mut self.settlements[v_sid as usize];
                vs.morale = (vs.morale - 60).clamp(0, 1000);
                let kind = if had_guards { REC_BATTLE } else { REC_RAID };
                self.push_record(kind, a_sid, v_sid, NONE_ID, killed as i64, loot, rec);
            }
            // Peace when exhausted or hopeless.
            let years_at_war = self.factions[f1 as usize]
                .war_with(f2)
                .map(|(_, y)| y)
                .unwrap_or(0);
            let patience = 4 + (hash_at(self.seed, f1 as u64, f2 as u64, CH_WAR + 17) % 5) as i32;
            let weaker = powers[f1 as usize].min(powers[f2 as usize]).max(1) as f64;
            let stronger = powers[f1 as usize].max(powers[f2 as usize]).max(1) as f64;
            if years_at_war > patience || weaker / stronger < 0.35 {
                to_peace.push((f1, f2, rec));
            }
        }
        for (f1, f2, rec) in to_peace {
            self.push_record(REC_PEACE, f1, f2, NONE_ID, 0, 0, rec);
            self.factions[f1 as usize].wars.retain(|w| w.0 != f2);
            self.factions[f2 as usize].wars.retain(|w| w.0 != f1);
            self.factions[f1 as usize].relations[f2 as usize] = -150;
            self.factions[f2 as usize].relations[f1 as usize] = -150;
        }
    }

    // ------------------------------------------------------------------
    // Climate drift & territory
    // ------------------------------------------------------------------
    fn climate_raw(&self, year: i32) -> i32 {
        let block = year.div_euclid(20) as u64;
        let a = (hash_at(self.seed, block, 0, CH_CLIMATE) % 1000) as i64;
        let b = (hash_at(self.seed, block + 1, 0, CH_CLIMATE) % 1000) as i64;
        let t = ((year.rem_euclid(20)) as i64) * 1024 / 20;
        let s = (t * t * (3072 - 2 * t)) >> 20;
        let v = a + (b - a) * s / 1024;
        (-220 + v * 440 / 1000) as i32
    }

    pub fn climate_offset_at(&self, year: i32) -> i32 {
        // Zero at world creation so the generated climate is the baseline.
        (self.climate_raw(year) - self.climate_raw(0)).clamp(-260, 260)
    }

    fn apply_climate(&mut self, year: i32) {
        let offset = self.climate_offset_at(year);
        let n = self.cells.len();
        // Phase 1 (immutable): new biome/fertility per cell.
        let mut updates: Vec<(u8, u16, i32)> = Vec::with_capacity(n);
        for (idx, cell) in self.cells.iter().enumerate() {
            if cell.biome == BIOME_OCEAN {
                updates.push((BIOME_OCEAN, 0, cell.temperature_c));
                continue;
            }
            let temp = cell.base_temperature_c + offset;
            let biome = classify_biome(temp, cell.moisture, cell.elevation_m, self.is_coastal(idx as u32));
            let jitter = 700 + (hash_at(self.seed, idx as u64, 0, CH_FERT) % 300) as u32;
            let fertility = compute_fertility(temp, cell.moisture, cell.elevation_m, jitter);
            updates.push((biome, fertility, temp));
        }
        let mut changed = 0u32;
        for (idx, cell) in self.cells.iter_mut().enumerate() {
            let (biome, fertility, temp) = updates[idx];
            if biome != cell.biome {
                changed += 1;
                cell.biome = biome;
            }
            cell.fertility = fertility;
            cell.temperature_c = temp;
            if cell.settlement != NONE_ID {
                // Capacity follows the land.
                let sid = cell.settlement;
                let _ = sid;
            }
        }
        if changed > 0 {
            self.biomes_version += 1;
            if (changed as usize) > n / 500 {
                self.push_record(REC_CLIMATE, NONE_ID, NONE_ID, NONE_ID, changed as i64, offset as i64, NONE_ID);
            }
        }
        // Capacities follow fertility changes.
        for sid in 0..self.settlements.len() as u32 {
            if self.settlements[sid as usize].active {
                self.recompute_capacity(sid);
            }
        }
    }

    pub fn recompute_territory_all(&mut self) {
        let w = self.width as i64;
        let positions: Vec<(i64, i64, u32)> = self
            .settlements
            .iter()
            .filter(|s| s.active)
            .map(|s| {
                (
                    (s.cell as i64) % w,
                    (s.cell as i64) / w,
                    s.faction,
                )
            })
            .collect();
        if positions.is_empty() {
            return;
        }
        for idx in 0..self.cells.len() {
            if self.cells[idx].biome == BIOME_OCEAN {
                self.cells[idx].owner_faction = NONE_ID;
                continue;
            }
            let x = (idx as i64) % w;
            let y = (idx as i64) / w;
            let mut best: Option<(i64, u32)> = None;
            for &(sx, sy, f) in &positions {
                let d = (sx - x).abs() + (sy - y).abs();
                if best.map_or(true, |(bd, _)| d < bd) {
                    best = Some((d, f));
                }
            }
            if let Some((_, f)) = best {
                self.cells[idx].owner_faction = f;
            }
        }
    }

    fn recompute_territory_around(&mut self, center: u32, radius: i32) {
        let (cx, cy) = (center % self.width, center / self.width);
        let positions: Vec<(i64, i64, u32)> = self
            .settlements
            .iter()
            .filter(|s| s.active)
            .map(|s| ((s.cell as i64) % self.width as i64, (s.cell as i64) / self.width as i64, s.faction))
            .collect();
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                let (nx, ny) = (cx as i32 + dx, cy as i32 + dy);
                if nx < 0 || ny < 0 || nx >= self.width as i32 || ny >= self.height as i32 {
                    continue;
                }
                let idx = (ny as u32 * self.width + nx as u32) as usize;
                if self.cells[idx].biome == BIOME_OCEAN {
                    continue;
                }
                let mut best: Option<(i64, u32)> = None;
                for &(sx, sy, f) in &positions {
                    let d = (sx - nx as i64).abs() + (sy - ny as i64).abs();
                    if best.map_or(true, |(bd, _)| d < bd) {
                        best = Some((d, f));
                    }
                }
                if let Some((_, f)) = best {
                    self.cells[idx].owner_faction = f;
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Founding shared helpers
    // ------------------------------------------------------------------
    fn find_expansion_cell(&self, parent_sid: u32) -> Option<u32> {
        let parent = &self.settlements[parent_sid as usize];
        let (px, py) = (parent.cell % self.width, parent.cell / self.width);
        let miners = parent.occ_counts[OCC_MINER as usize];
        let mut best: Option<(i64, u32)> = None;
        for r in 2..=8i32 {
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs() + dy.abs() != r {
                        continue;
                    }
                    let (nx, ny) = (px as i32 + dx, py as i32 + dy);
                    if nx < 0 || ny < 0 || nx >= self.width as i32 || ny >= self.height as i32 {
                        continue;
                    }
                    let idx = ny as u32 * self.width + nx as u32;
                    let cell = &self.cells[idx as usize];
                    if cell.settlement != NONE_ID {
                        continue;
                    }
                    if cell.biome == BIOME_OCEAN || cell.biome == BIOME_ALPINE {
                        continue;
                    }
                    // Viability: enough fertility to feed a town, or coast
                    // (fish), or a mining site worth the hunger.
                    let viable = cell.fertility >= 350
                        || self.is_coastal(idx)
                        || (miners > 10 && cell.mineral >= 300);
                    if !viable {
                        continue;
                    }
                    let mut score = cell.fertility as i64 + if self.is_coastal(idx) { 150 } else { 0 };
                    if miners > 10 {
                        score += cell.mineral as i64;
                    }
                    score -= r as i64 * 10;
                    if best.map_or(true, |(bs, _)| score > bs) {
                        best = Some((score, idx));
                    }
                }
            }
            if best.is_some() {
                break;
            }
        }
        best.map(|(_, idx)| idx)
    }

    /// Create a settlement at `cell` and move a founder group from
    /// `parent_sid`. Returns the new settlement id. Used by yearly
    /// expansion and by the player FoundExpedition command, so both paths
    /// produce identical structure and chronicle chains.
    pub fn found_settlement_at(
        &mut self,
        cell: u32,
        faction: u32,
        parent_sid: u32,
        command_record: u32,
        year: i32,
    ) -> Option<u32> {
        if self.cells[cell as usize].settlement != NONE_ID {
            return None;
        }
        let culture = (faction % 4) as u8;
        let mut rng = Rng::new(hash_keys(self.seed, cell as u64, parent_sid as u64, CH_LIFE));
        let sid = self.settlements.len() as u32;
        let parent_has_granary = self.settlements[parent_sid as usize].has(BLD_GRANARY);
        let parent_has_dock = self.settlements[parent_sid as usize].has(BLD_DOCK);
        let mut buildings = 0u32;
        if parent_has_granary && rng.chance_permille(500) {
            buildings |= BLD_GRANARY;
        }
        if parent_has_dock && cell_shape_is_coast(self, cell) && rng.chance_permille(400) {
            buildings |= BLD_DOCK;
        }
        let food_share = self.settlements[parent_sid as usize].food / 6;
        let goods_share = self.settlements[parent_sid as usize].goods / 8;
        self.settlements[parent_sid as usize].food -= food_share;
        self.settlements[parent_sid as usize].goods -= goods_share;

        let settlement = Settlement {
            id: sid,
            name: names::settlement_name(&mut rng, culture),
            cell,
            faction,
            food: food_share.max(0),
            goods: goods_share.max(0),
            morale: 540,
            founded_year: year,
            active: true,
            buildings,
            policy: self.settlements[parent_sid as usize].policy,
            mine_depth: 0,
            mine_exhausted: false,
            capacity: 0,
            months_hungry: 0,
            hungry_this_year: false,
            last_crisis_record: NONE_ID,
            low_years: 0,
            plague_until: -1,
            plague_record: NONE_ID,
            occ_counts: [0; OCC_COUNT],
            big_eater_permille: 1000,
            fav_share: 500,
            work_permille: 1000,
            morale_drift: 0,
        };
        self.settlements.push(settlement);
        self.cells[cell as usize].settlement = sid;
        self.recompute_capacity(sid);

        // Pick the founder group: young, willing adults first.
        let parent_pop = self.population_of(parent_sid);
        let want = ((parent_pop / 3).clamp(24, 140)) as usize;
        let mut candidates: Vec<(i64, u32)> = Vec::new(); // (score, person id)
        for p in &self.persons {
            if !p.alive || p.home != parent_sid || !p.is_adult(year) || p.leader_of == parent_sid {
                continue;
            }
            let age = p.age_at(year);
            let mut score: i64 = hash_at(self.seed, p.id as u64, cell as u64, CH_LIFE) as i64 % 20;
            if (18..=40).contains(&age) {
                score += 20;
            } else {
                score -= 10;
            }
            if has_trait(p.traits, TRAIT_AMBITIOUS) {
                score += 30;
            }
            if has_trait(p.traits, TRAIT_CURIOUS) {
                score += 25;
            }
            if has_trait(p.traits, TRAIT_FLEXIBLE) {
                score += 15;
            }
            if has_trait(p.traits, TRAIT_STUBBORN) {
                score -= 40;
            }
            if has_trait(p.traits, TRAIT_SOCIABLE) {
                score -= 15;
            }
            candidates.push((score, p.id));
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        // Never strip the parent bare.
        let keep = candidates.len().saturating_sub(10);
        let take = want.min(keep);
        let mut moved: Vec<u32> = Vec::new();
        for &(_, pid) in candidates.iter().take(take) {
            let p = &mut self.persons[pid as usize];
            p.home = sid;
            p.cell = cell;
            p.layer = 0;
            moved.push(pid);
        }
        // The most leaderly founder rules the new town.
        let mut leader: Option<(i64, u32)> = None;
        for &pid in &moved {
            let p = &self.persons[pid as usize];
            let mut score = p.skills[SKILL_DIPLOMACY] as i64 * 3 + p.age_at(year) as i64 / 3;
            if has_trait(p.traits, TRAIT_AMBITIOUS) {
                score += 40;
            }
            if leader.map_or(true, |(bs, _)| score > bs) {
                leader = Some((score, pid));
            }
        }
        let mut moved_count = moved.len() as i64;
        if let Some((_, pid)) = leader {
            let p = &mut self.persons[pid as usize];
            p.occupation = OCC_LEADER;
            p.leader_of = sid;
        } else {
            moved_count = 0;
        }
        let exp_rec = self.push_record(
            REC_EXPEDITION,
            parent_sid,
            sid,
            NONE_ID,
            moved_count,
            0,
            command_record,
        );
        self.push_record(REC_FOUNDED, sid, faction, NONE_ID, moved_count, 0, exp_rec);
        self.settlements_version += 1;
        self.recompute_territory_around(cell, 10);
        self.refresh_roster(year);
        Some(sid)
    }

    // ------------------------------------------------------------------
    // Detailed per-tick cohort (focused settlement)
    // ------------------------------------------------------------------
    pub fn step_tick(&mut self) {
        self.tick += 1;
        self.update_detailed_cohort();
        self.sync_calendar();
    }

    fn update_detailed_cohort(&mut self) {
        let focus = self.focus_settlement;
        if focus as usize >= self.settlements.len() || !self.settlements[focus as usize].active {
            return;
        }
        let basket = self.settlement_basket(focus);
        let hour = hour_of(self.tick);
        let seed = self.seed;
        let tick = self.tick;
        let mut processed = 0u32;
        for p in self.persons.iter_mut() {
            if processed >= DETAILED_CAP {
                break;
            }
            if !p.alive || p.home != focus {
                continue;
            }
            processed += 1;
            let mut shift: i32 = 0;
            if has_trait(p.traits, TRAIT_NIGHTOWL) {
                shift += 8;
            }
            if has_trait(p.traits, TRAIT_EARLYBIRD) {
                shift -= 2;
            }
            let lh = (hour as i32 + shift).rem_euclid(24) as u32;
            let mut act = schedule_activity(p.occupation, lh, tick);
            // Needs override routines.
            if p.hunger > 650 {
                act = ACT_EAT;
            } else if p.energy < 130 {
                act = ACT_SLEEP;
            }
            if act != p.activity {
                p.activity = act;
                p.activity_since = tick;
            }
            p.activity_until = tick + TICKS_PER_HOUR;
            let _ = seed;
            match act {
                ACT_WORK => {
                    p.hunger += if has_trait(p.traits, TRAIT_BIG_EATER) { 3 } else { 2 };
                    p.energy -= 3;
                    if has_trait(p.traits, TRAIT_LAZY) {
                        p.energy -= 1;
                    }
                    if has_trait(p.traits, TRAIT_DILIGENT) {
                        p.satisfaction = (p.satisfaction + 1).min(1000);
                    }
                }
                ACT_EAT => {
                    p.hunger = (p.hunger - 55).max(0);
                    p.energy = (p.energy + 3).min(1000);
                    let fav = basket.contains(&p.favorite_food);
                    let gain: i16 = if fav {
                        if has_trait(p.traits, TRAIT_FOODIE) { 14 } else { 6 }
                    } else {
                        5
                    };
                    p.satisfaction = (p.satisfaction + gain).min(1000);
                }
                ACT_SLEEP => {
                    p.energy = (p.energy + 13).min(1000);
                    p.hunger += 1;
                }
                ACT_SOCIAL => {
                    p.hunger += 2;
                    p.energy -= 1;
                    let gain: i16 = if has_trait(p.traits, TRAIT_SOCIABLE) { 3 } else { 1 };
                    p.satisfaction = (p.satisfaction + gain).min(1000);
                    if has_trait(p.traits, TRAIT_KIND) {
                        p.satisfaction = (p.satisfaction + 1).min(1000);
                    }
                }
                _ => {
                    p.hunger += 2;
                    p.energy -= 1;
                    if p.hunger > 700 {
                        p.satisfaction = (p.satisfaction - 2).max(0);
                    }
                }
            }
            p.hunger = p.hunger.clamp(0, 1000);
            p.energy = p.energy.clamp(0, 1000);
            p.satisfaction = p.satisfaction.clamp(0, 1000);
            // Miners descend during work; everyone else stays on surface.
            p.layer = 0;
        }
        // Miners' layer needs settlement/cell data: adjust in a second pass.
        let focus_cell = self.settlements[focus as usize].cell;
        let mine_depth = self.settlements[focus as usize].mine_depth;
        let depth_layers = self.cells[focus_cell as usize].depth_layers;
        let has_mine = self.settlements[focus as usize].has(BLD_MINE);
        if has_mine {
            for p in self.persons.iter_mut() {
                if p.alive && p.home == focus && p.occupation == OCC_MINER && p.activity == ACT_WORK {
                    p.layer = mine_depth.min(depth_layers.saturating_sub(1));
                } else if p.alive && p.home == focus {
                    p.layer = 0;
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Player/AI commands
    // ------------------------------------------------------------------
    pub fn apply_command(&mut self, mut cmd: Command) -> Result<u32, String> {
        cmd.tick = self.tick;
        cmd.seq = self.next_seq;
        self.next_seq += 1;
        let faction = cmd.faction;
        let player_is_actor = faction == self.player_faction;
        let level = leadership_level(self.player_xp);

        let owned = |w: &World, sid: u32| -> Result<(), String> {
            match w.settlements.get(sid as usize) {
                Some(s) if s.active && s.faction == faction => Ok(()),
                Some(_) => Err("settlement is not yours".to_string()),
                None => Err("no such settlement".to_string()),
            }
        };

        // Clone the kind so the original `cmd` can be moved into the log
        // at the end of each arm without borrow conflicts.
        let kind_snapshot = cmd.kind.clone();
        match &kind_snapshot {
            CommandKind::Build { settlement, building } => {
                owned(self, *settlement)?;
                let bit = *building;
                if !matches!(bit, BLD_GRANARY | BLD_FARM | BLD_MINE | BLD_DOCK | BLD_WALL | BLD_MARKET) {
                    return Err("unknown building".to_string());
                }
                if self.settlements[*settlement as usize].has(bit) {
                    return Err("already built".to_string());
                }
                if player_is_actor && level < building_min_leadership(bit) {
                    return Err(format!(
                        "requires leadership level {}",
                        building_min_leadership(bit)
                    ));
                }
                let cost = building_cost(bit);
                let s = &mut self.settlements[*settlement as usize];
                if s.goods < cost {
                    return Err(format!("needs {} goods", cost));
                }
                s.goods -= cost;
                s.buildings |= bit;
                if bit == BLD_MINE {
                    s.mine_exhausted = false;
                }
                let rec = self.push_record(
                    REC_COMMAND,
                    *settlement,
                    faction,
                    NONE_ID,
                    cmd.kind.tag(),
                    bit as i64,
                    NONE_ID,
                );
                self.recompute_capacity(*settlement);
                if player_is_actor {
                    self.player_xp += 15;
                }
                self.command_log.push(cmd);
                Ok(rec)
            }
            CommandKind::SetPolicy { settlement, policy } => {
                owned(self, *settlement)?;
                if *policy > POLICY_TRADE {
                    return Err("unknown policy".to_string());
                }
                self.settlements[*settlement as usize].policy = *policy;
                let rec = self.push_record(
                    REC_COMMAND,
                    *settlement,
                    faction,
                    NONE_ID,
                    cmd.kind.tag(),
                    *policy as i64,
                    NONE_ID,
                );
                if player_is_actor {
                    self.player_xp += 5;
                }
                self.command_log.push(cmd);
                Ok(rec)
            }
            CommandKind::SendCaravan { from, to, food } => {
                owned(self, *from)?;
                let (from_f, to_f, to_active) = {
                    let t = self.settlements.get(*to as usize).ok_or("no destination")?;
                    (self.settlements[*from as usize].faction, t.faction, t.active)
                };
                if !to_active {
                    return Err("destination inactive".to_string());
                }
                if *from == *to {
                    return Err("source equals destination".to_string());
                }
                if to_f != from_f
                    && self.factions[from_f as usize].relation_to(to_f) <= -500
                {
                    return Err("relations too hostile for a caravan".to_string());
                }
                if *food <= 0 {
                    return Err("food amount must be positive".to_string());
                }
                let reserve = self.population_of(*from) as i64 * 10;
                if self.settlements[*from as usize].food < *food + reserve {
                    return Err("not enough surplus food".to_string());
                }
                let rec = self.push_record(
                    REC_COMMAND,
                    *from,
                    *to,
                    NONE_ID,
                    cmd.kind.tag(),
                    *food,
                    NONE_ID,
                );
                self.settlements[*from as usize].food -= *food;
                self.settlements[*to as usize].food += *food;
                let pay = (*food / 25).min(self.settlements[*to as usize].goods.max(0));
                self.settlements[*to as usize].goods -= pay;
                self.settlements[*from as usize].goods += pay;
                self.push_record(REC_TRADE, *from, *to, NONE_ID, *food, 0, rec);
                if player_is_actor {
                    self.player_xp += 10;
                }
                self.command_log.push(cmd);
                Ok(rec)
            }
            CommandKind::FoundExpedition { cell } => {
                let cell_idx = *cell as usize;
                if cell_idx >= self.cells.len() {
                    return Err("cell out of bounds".to_string());
                }
                let c = &self.cells[cell_idx];
                if c.settlement != NONE_ID {
                    return Err("location already settled".to_string());
                }
                if c.biome == BIOME_OCEAN || c.biome == BIOME_ALPINE {
                    return Err("cannot settle this terrain".to_string());
                }
                // Nearest own settlement within reach, at least 3 cells away.
                let mut parent: Option<(i64, u32)> = None;
                for s in &self.settlements {
                    if !s.active {
                        continue;
                    }
                    let d = self.manhattan(s.cell, *cell);
                    if d < 3 {
                        return Err("too close to an existing settlement".to_string());
                    }
                    if s.faction == faction && (d <= 12) {
                        if parent.map_or(true, |(bd, _)| d < bd) {
                            parent = Some((d, s.id));
                        }
                    }
                }
                let (_, parent_sid) = parent.ok_or("no own settlement within reach")?;
                let s = &self.settlements[parent_sid as usize];
                if s.goods < 150 || s.food < 1500 {
                    return Err("expedition needs 150 goods and 1500 food at the parent town".to_string());
                }
                self.settlements[parent_sid as usize].goods -= 150;
                self.settlements[parent_sid as usize].food -= 1500;
                let rec = self.push_record(
                    REC_COMMAND,
                    parent_sid,
                    *cell,
                    NONE_ID,
                    cmd.kind.tag(),
                    0,
                    NONE_ID,
                );
                match self.found_settlement_at(*cell, faction, parent_sid, rec, self.year()) {
                    Some(_) => {
                        if player_is_actor {
                            self.player_xp += 30;
                        }
                        self.command_log.push(cmd);
                        Ok(rec)
                    }
                    None => Err("founding failed".to_string()),
                }
            }
            CommandKind::DeclareWar { faction: target } => {
                if *target == faction || (*target as usize) >= self.factions.len() {
                    return Err("invalid war target".to_string());
                }
                if player_is_actor && level < 2 {
                    return Err("declaring war requires leadership level 2".to_string());
                }
                if self.factions[faction as usize].war_with(*target).is_some() {
                    return Err("already at war".to_string());
                }
                let rec = self.push_record(
                    REC_COMMAND,
                    self.factions[faction as usize].capital,
                    *target,
                    NONE_ID,
                    cmd.kind.tag(),
                    0,
                    NONE_ID,
                );
                let war_rec = self.push_record(REC_WAR, faction, *target, NONE_ID, 0, 0, rec);
                self.factions[faction as usize].wars.push((*target, war_rec, 0));
                self.factions[*target as usize].wars.push((faction, war_rec, 0));
                self.factions[faction as usize].relations[*target as usize] = -700;
                self.factions[*target as usize].relations[faction as usize] = -700;
                if player_is_actor {
                    self.player_xp += 20;
                }
                self.command_log.push(cmd);
                Ok(rec)
            }
            CommandKind::MakePeace { faction: target } => {
                let war_rec = self.factions[faction as usize]
                    .war_with(*target)
                    .map(|(r, _)| r)
                    .ok_or("not at war with that faction")?;
                let rec = self.push_record(
                    REC_COMMAND,
                    self.factions[faction as usize].capital,
                    *target,
                    NONE_ID,
                    cmd.kind.tag(),
                    0,
                    NONE_ID,
                );
                self.push_record(REC_PEACE, faction, *target, NONE_ID, 0, 0, war_rec);
                self.factions[faction as usize].wars.retain(|w| w.0 != *target);
                self.factions[*target as usize].wars.retain(|w| w.0 != faction);
                self.factions[faction as usize].relations[*target as usize] = -150;
                self.factions[*target as usize].relations[faction as usize] = -150;
                if player_is_actor {
                    self.player_xp += 15;
                }
                self.command_log.push(cmd);
                Ok(rec)
            }
            CommandKind::DeepenMine { settlement } => {
                owned(self, *settlement)?;
                let s = &self.settlements[*settlement as usize];
                if !s.has(BLD_MINE) {
                    return Err("no mine here".to_string());
                }
                if player_is_actor && level < 1 {
                    return Err("deepening a mine requires leadership level 1".to_string());
                }
                let cell_idx = s.cell;
                let depth_layers = self.cells[cell_idx as usize].depth_layers;
                if s.mine_depth + 1 >= depth_layers {
                    return Err("already at the deepest layer".to_string());
                }
                if s.goods < 100 {
                    return Err("needs 100 goods".to_string());
                }
                let new_depth = s.mine_depth + 1;
                let bonus = layer_mineral(self.seed, cell_idx, new_depth, self.cells[cell_idx as usize].mineral);
                self.settlements[*settlement as usize].goods -= 100;
                self.settlements[*settlement as usize].mine_depth = new_depth;
                self.settlements[*settlement as usize].mine_exhausted = false;
                let c = &mut self.cells[cell_idx as usize];
                c.mineral = (c.mineral as u32 + (bonus as u32) / 2 + 60).min(1000) as u16;
                let rec = self.push_record(
                    REC_COMMAND,
                    *settlement,
                    faction,
                    NONE_ID,
                    cmd.kind.tag(),
                    new_depth as i64,
                    NONE_ID,
                );
                self.recompute_capacity(*settlement);
                if player_is_actor {
                    self.player_xp += 20;
                }
                self.command_log.push(cmd);
                Ok(rec)
            }
        }
    }

    // ------------------------------------------------------------------
    // Hash (determinism checks, tests, future LAN sync)
    // ------------------------------------------------------------------
    pub fn world_hash(&self) -> u64 {
        fn mix(mut h: u64, v: u64) -> u64 {
            h ^= v.wrapping_add(0x9E37_79B9_7F4A_7C15);
            h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h ^ (h >> 29)
        }
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        h = mix(h, self.seed);
        h = mix(h, self.tick);
        h = mix(h, self.width as u64 * 1_000_003 + self.height as u64);
        for c in &self.cells {
            h = mix(h, c.biome as u64);
            h = mix(h, c.fertility as u64);
            h = mix(h, c.mineral as u64);
            h = mix(h, c.settlement as u64 + 1);
        }
        for s in &self.settlements {
            h = mix(h, s.id as u64 + 1);
            h = mix(h, s.cell as u64 + 1);
            h = mix(h, s.food as u64);
            h = mix(h, s.goods as u64);
            h = mix(h, s.morale as u64);
            h = mix(h, s.buildings as u64);
            h = mix(h, s.active as u64);
        }
        for p in &self.persons {
            h = mix(h, p.id as u64 + 1);
            h = mix(h, p.alive as u64);
            h = mix(h, p.home as u64 + 1);
            h = mix(h, p.traits as u64);
            h = mix(h, p.occupation as u64);
            h = mix(h, p.satisfaction as u64);
            h = mix(h, p.birth_year as u64);
            h = mix(h, p.death_year as u64);
        }
        h = mix(h, self.chronicle.len() as u64);
        for r in &self.chronicle {
            h = mix(h, r.kind as u64);
            h = mix(h, r.a as u64 + 1);
            h = mix(h, r.x as u64);
        }
        h = mix(h, self.player_xp as u64);
        h
    }
}

fn cell_shape_is_coast(world: &World, cell: u32) -> bool {
    world.is_coastal(cell)
}

/// Deterministic role choice for a person who needs a (new) occupation.
/// Score = regional need weight × trait/skill affinity × hash jitter.
fn assign_role(seed: u64, p: &Person, ctx: &RoleCtx, year_or_tick: u64) -> u8 {
    let mut weights: [(u8, i64); 10] = [
        (OCC_FARMER, 330),
        (OCC_MINER, 0),
        (OCC_FISHER, 0),
        (OCC_HUNTER, 0),
        (OCC_TRADER, 110),
        (OCC_GUARD, 90),
        (OCC_BUILDER, 100),
        (OCC_CRAFTER, 120),
        (OCC_SCHOLAR, 60),
        (OCC_LEADER, 0),
    ];
    let set_w = |ws: &mut [(u8, i64); 10], occ: u8, v: i64| {
        for e in ws.iter_mut() {
            if e.0 == occ {
                e.1 = v;
            }
        }
    };
    if ctx.coastal {
        set_w(&mut weights, OCC_FISHER, 170);
        set_w(&mut weights, OCC_FARMER, 360);
    }
    if ctx.has_mine && ctx.mineral > 150 {
        set_w(&mut weights, OCC_MINER, 190);
        set_w(&mut weights, OCC_FARMER, 360);
    }
    if matches!(ctx.biome, BIOME_FOREST | BIOME_JUNGLE | BIOME_TAIGA) {
        set_w(&mut weights, OCC_HUNTER, 110);
    }
    if ctx.buildings & BLD_MARKET != 0 {
        set_w(&mut weights, OCC_TRADER, 150);
    }
    if ctx.policy == POLICY_TRADE {
        set_w(&mut weights, OCC_TRADER, 170);
    }
    if ctx.at_war {
        set_w(&mut weights, OCC_GUARD, 170);
    }
    if ctx.population < 150 {
        set_w(&mut weights, OCC_SCHOLAR, 0);
    }
    if ctx.policy == POLICY_FOOD_FIRST {
        set_w(&mut weights, OCC_FARMER, 520);
    }

    let skill_of = |s: usize| p.skills[s] as i64;
    let mut best: Option<(i64, u8)> = None;
    for &(occ, base) in weights.iter() {
        if base <= 0 {
            continue;
        }
        let mut factor: i64 = 1000;
        match occ {
            OCC_FARMER => {
                factor += skill_of(SKILL_FARMING) * 60;
                if has_trait(p.traits, TRAIT_DILIGENT) { factor += 300; }
                if has_trait(p.traits, TRAIT_LAZY) { factor -= 350; }
            }
            OCC_MINER => {
                factor += skill_of(SKILL_MINING) * 60;
                if has_trait(p.traits, TRAIT_GREEDY) { factor += 500; }
                if has_trait(p.traits, TRAIT_DILIGENT) { factor += 250; }
                if has_trait(p.traits, TRAIT_LAZY) { factor -= 400; }
            }
            OCC_FISHER => {
                factor += skill_of(SKILL_FARMING) * 30;
                if has_trait(p.traits, TRAIT_CURIOUS) { factor += 250; }
                if has_trait(p.traits, TRAIT_LAZY) { factor -= 200; }
            }
            OCC_HUNTER => {
                factor += skill_of(SKILL_COMBAT) * 40;
                if has_trait(p.traits, TRAIT_CURIOUS) { factor += 300; }
                if has_trait(p.traits, TRAIT_LONER) { factor += 250; }
            }
            OCC_TRADER => {
                factor += skill_of(SKILL_TRADE) * 70;
                if has_trait(p.traits, TRAIT_GREEDY) { factor += 600; }
                if has_trait(p.traits, TRAIT_GENEROUS) { factor += 100; }
                if has_trait(p.traits, TRAIT_KIND) { factor += 150; }
            }
            OCC_GUARD => {
                factor += skill_of(SKILL_COMBAT) * 70;
                if has_trait(p.traits, TRAIT_BRAVE) { factor += 600; }
                if has_trait(p.traits, TRAIT_WARLIKE) { factor += 700; }
                if has_trait(p.traits, TRAIT_COWARD) { factor -= 700; }
                if has_trait(p.traits, TRAIT_PEACEFUL) { factor -= 800; }
            }
            OCC_BUILDER => {
                factor += skill_of(SKILL_CRAFT) * 50;
                if has_trait(p.traits, TRAIT_DILIGENT) { factor += 250; }
                if has_trait(p.traits, TRAIT_LAZY) { factor -= 300; }
            }
            OCC_CRAFTER => {
                factor += skill_of(SKILL_CRAFT) * 70;
                if has_trait(p.traits, TRAIT_KIND) { factor += 100; }
            }
            OCC_SCHOLAR => {
                factor += skill_of(SKILL_DIPLOMACY) * 60;
                if has_trait(p.traits, TRAIT_CURIOUS) { factor += 200; }
            }
            _ => {}
        }
        factor = factor.max(80);
        let jitter = 60 + (hash_at(seed, p.id as u64, year_or_tick, CH_LIFE + occ as u64) % 2900) as i64;
        let score = base * factor * jitter / 1_000_000;
        if best.map_or(true, |(bs, _)| score > bs) {
            best = Some((score, occ));
        }
    }
    best.map(|(_, o)| o).unwrap_or(OCC_FARMER)
}

/// Daily routine used by the detailed cohort. Returns the primary activity
/// for occupation `occ` at shifted local hour `lh` (0..24).
fn schedule_activity(occ: u8, lh: u32, tick: u64) -> u8 {
    let work_window: (u32, u32) = match occ {
        OCC_FARMER => (6, 18),
        OCC_MINER => (6, 16),
        OCC_FISHER => (5, 13),
        OCC_HUNTER => (5, 17),
        OCC_TRADER => (8, 18),
        OCC_GUARD => (6, 18),
        OCC_BUILDER => (7, 17),
        OCC_CRAFTER => (8, 17),
        OCC_SCHOLAR => (8, 16),
        OCC_LEADER => (8, 20),
        _ => (8, 18),
    };
    let (ws, we) = work_window;
    let is_work = if occ == OCC_GUARD {
        // Guards alternate day/night shifts by day parity.
        let day = (tick / TICKS_PER_DAY) % 2;
        if day == 0 {
            (6..18).contains(&lh)
        } else {
            lh >= 18 || lh < 6
        }
    } else {
        lh >= ws && lh < we
    };
    if is_work {
        // Lunch hour for field/workshop occupations.
        if lh == 12 && matches!(occ, OCC_FARMER | OCC_MINER | OCC_BUILDER | OCC_HUNTER) {
            return ACT_EAT;
        }
        return ACT_WORK;
    }
    // Sleep windows.
    let sleep = match occ {
        OCC_CHILD => lh >= 21 || lh < 7,
        OCC_LEADER => lh >= 22 || lh < 6,
        OCC_SCHOLAR => lh >= 22 || lh < 7,
        _ => lh >= 22 || lh < 6,
    };
    if sleep {
        return ACT_SLEEP;
    }
    if lh == 12 || lh == 13 {
        return ACT_EAT;
    }
    match occ {
        OCC_TRADER | OCC_SCHOLAR | OCC_LEADER => ACT_SOCIAL,
        OCC_CHILD => ACT_SOCIAL,
        _ => ACT_IDLE,
    }
}
