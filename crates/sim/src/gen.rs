//! World generation.
//!
//! Generation and the in-game editor must produce the *same* `World`
//! schema (one of the design pillars): gen builds a `World` value through
//! the same constructors the editor commands use (found settlement, create
//! person, set buildings), so a hand-made world and a generated world are
//! indistinguishable to the simulation.
//!
//! Climate model (smooth continent-wide fields, all integer math):
//! * temperature: south (+33 °C) → north (−22 °C) gradient, minus an
//!   altitude lapse of ≈6.2 °C/km, plus low-amplitude noise;
//! * moisture: value-noise FBM + distance-to-sea bonus + a prevailing
//!   west wind (drier towards the east);
//! * biome: [`classify_biome`] from (temperature, moisture, elevation);
//! * fertility: temperature suitability × moisture × per-cell jitter.
//!
//! The temperature field is stored twice (`base_temperature_c` and the
//! drifted `temperature_c`) because the slow climate drift re-derives
//! biome/fertility from the base field every few years.

use crate::calendar::*;
use crate::model::*;
use crate::names;
use crate::rng::{hash_at, splitmix64, Rng};

const CH_ELEV: u64 = 100;
const CH_MOIST: u64 = 101;
const CH_TEMP: u64 = 102;
const CH_LATTICE: u64 = 103;
pub(crate) const CH_FERT: u64 = 104;

// ---------------------------------------------------------------------------
// Integer value noise (deterministic on every platform; no floats).
// Coordinates are in cell units; noise returns 0..=1024.
// ---------------------------------------------------------------------------
fn lattice(seed: u64, lx: i64, ly: i64, ch: u64) -> i64 {
    (hash_at(seed, lx as u64, ly as u64, ch + CH_LATTICE) % 1025) as i64
}

fn smoothstep(t: i64) -> i64 {
    // t in 0..=1024 -> t*t*(3-2t) in 0..=1024, integer fixed point.
    (t * t * (3072 - 2 * t)) >> 20
}

fn value_noise(seed: u64, x: i64, y: i64, cell_size: i64, ch: u64) -> i64 {
    let size = cell_size.max(1);
    let lx = x.div_euclid(size);
    let ly = y.div_euclid(size);
    let tx = ((x - lx * size) * 1024) / size;
    let ty = ((y - ly * size) * 1024) / size;
    let sx = smoothstep(tx);
    let sy = smoothstep(ty);
    let v00 = lattice(seed, lx, ly, ch);
    let v10 = lattice(seed, lx + 1, ly, ch);
    let v01 = lattice(seed, lx, ly + 1, ch);
    let v11 = lattice(seed, lx + 1, ly + 1, ch);
    let top = v00 + (v10 - v00) * sx / 1024;
    let bottom = v01 + (v11 - v01) * sx / 1024;
    top + (bottom - top) * sy / 1024
}

fn fbm(seed: u64, x: i64, y: i64, base_size: i64, ch: u64) -> i64 {
    let mut sum: i64 = 0;
    let mut weight_sum: i64 = 0;
    let mut size = base_size.max(1);
    let mut weight: i64 = 512;
    for _ in 0..4 {
        sum += value_noise(seed, x, y, size, ch) * weight;
        weight_sum += weight;
        size = (size / 2).max(1);
        weight /= 2;
    }
    sum / weight_sum.max(1)
}

/// Agricultural suitability 0..=1000 from climate. Used at generation and
/// re-applied when the climate drift changes a cell's temperature.
pub fn compute_fertility(temp_c: i32, moisture: u16, elevation_m: i16, jitter_permille: u32) -> u16 {
    if elevation_m < 0 || elevation_m > 1200 {
        return 0;
    }
    // Temperature suitability peaks around +20 °C.
    let temp_factor = (1000 - ((temp_c - 2000).abs() / 4).min(1000)).max(0) as i64;
    // Moisture: too dry is bad, too wet is slightly bad (waterlogging).
    let moist = moisture as i64;
    let moist_factor: i64 = if moist < 120 {
        200 + moist
    } else if moist <= 650 {
        320 + (moist - 120) * 680 / 530
    } else {
        1000 - (moist - 650) / 2
    };
    let value = temp_factor * moist_factor.clamp(0, 1000) / 1000;
    let value = value * jitter_permille as i64 / 1000;
    value.clamp(0, 1000) as u16
}

fn cell_index(width: u32, x: i32, y: i32) -> usize {
    (y as u32 * width + x as u32) as usize
}

/// Generate a continent of `width`×`height` locations.
/// `settlement_target` is a soft goal; placement stops when no suitable
/// cell remains. Default world for the game: 250×250 with ~140 settlements.
pub fn generate(seed: u64, width: u32, height: u32, settlement_target: usize) -> World {
    let width = width.max(8);
    let height = height.max(8);
    let w = width as i64;
    let h = height as i64;
    let n = (width * height) as usize;

    // --- elevation field -------------------------------------------------
    let mut height_field: Vec<i64> = Vec::with_capacity(n);
    for y in 0..h {
        for x in 0..w {
            let dx = (x * 2000 / (w - 1)) - 1000;
            let dy = (y * 2000 / (h - 1)) - 1000;
            let radial = (dx * dx + dy * dy) / 1000; // 0 centre .. 2000 corners
            let land_bias = 640 - radial * 62 / 100;
            let base_scale = (w / 6).max(4);
            let f = fbm(seed, x, y, base_scale, CH_ELEV);
            height_field.push(f + land_bias);
        }
    }
    // Sea level at the ~47th percentile so roughly half the map is land.
    let mut sorted = height_field.clone();
    sorted.sort_unstable();
    let sea_level = sorted[(n as f64 * 0.47) as usize];
    let mut elevation: Vec<i16> = Vec::with_capacity(n);
    for &v in &height_field {
        elevation.push(((v - sea_level) * 3).clamp(-350, 3200) as i16);
    }

    // --- coastal flags ---------------------------------------------------
    let mut coastal = vec![false; n];
    for y in 0..h {
        for x in 0..w {
            if elevation[cell_index(width, x as i32, y as i32)] < 0 {
                continue;
            }
            let mut near_sea = false;
            for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                if nx >= 0 && ny >= 0 && nx < w && ny < h
                    && elevation[cell_index(width, nx as i32, ny as i32)] < 0 {
                    near_sea = true;
                    break;
                }
            }
            coastal[cell_index(width, x as i32, y as i32)] = near_sea;
        }
    }

    // --- climate fields + cells ------------------------------------------
    let base_scale = (w / 6).max(4);
    let mut cells: Vec<Cell> = Vec::with_capacity(n);
    for y in 0..h {
        for x in 0..w {
            let idx = cell_index(width, x as i32, y as i32);
            let elev = elevation[idx];

            let mut moisture = fbm(seed ^ 0x5EED_u64, x, y, base_scale, CH_MOIST) * 900 / 1024;
            moisture += (1000 - x * 1000 / w) / 8; // prevailing west wind
            if coastal[idx] {
                moisture += 160;
            }
            if elev < 0 {
                moisture = 1000;
            }
            let moisture = moisture.clamp(0, 1000) as u16;

            let lat_temp = -2200 + (y * 5500 / (h - 1)) as i32; // north -22C .. south +33C
            let lapse = if elev > 0 { (elev as i32) * 62 / 100 } else { 0 };
            let noise = fbm(seed ^ 0x7E57_u64, x, y, base_scale, CH_TEMP) - 512;
            let base_temp = lat_temp - lapse + (noise * 18 / 50) as i32;

            let biome = classify_biome(base_temp, moisture, elev, coastal[idx]);
            let jitter = 700 + (hash_at(seed, idx as u64, 0, CH_FERT) % 300) as u32;
            let fertility = compute_fertility(base_temp, moisture, elev, jitter);

            let depth_layers: u8 = if biome == BIOME_OCEAN {
                1
            } else if elev > 1500 {
                7 + (hash_at(seed, idx as u64, 1, CH_LAYER) % 5) as u8
            } else if elev > 1200 {
                8 + (hash_at(seed, idx as u64, 1, CH_LAYER) % 4) as u8
            } else if biome == BIOME_MOUNTAINS {
                5 + (hash_at(seed, idx as u64, 1, CH_LAYER) % 5) as u8
            } else if elev > 600 {
                3 + (hash_at(seed, idx as u64, 1, CH_LAYER) % 3) as u8
            } else {
                1 + (hash_at(seed, idx as u64, 1, CH_LAYER) % 2) as u8
            };
            let mineral_roll = hash_at(seed, idx as u64, 2, CH_LAYER) % 1000;
            let mineral: u16 = if biome == BIOME_OCEAN {
                0
            } else if elev > 950 {
                (350 + mineral_roll % 650) as u16
            } else if elev > 500 {
                (150 + mineral_roll % 450) as u16
            } else {
                (mineral_roll % 350) as u16
            };

            cells.push(Cell {
                elevation_m: elev,
                moisture,
                temperature_c: base_temp,
                base_temperature_c: base_temp,
                biome,
                fertility,
                depth_layers,
                mineral,
                settlement: NONE_ID,
                owner_faction: NONE_ID,
            });
        }
    }

    // --- settlement site scoring ------------------------------------------
    let score_of = |idx: usize, cells: &[Cell]| -> i32 {
        let c = &cells[idx];
        if c.biome == BIOME_OCEAN || c.biome == BIOME_ALPINE {
            return i32::MIN / 2;
        }
        let mut s = c.fertility as i32 / 3;
        s += match c.biome {
            BIOME_PLAINS | BIOME_COAST | BIOME_FOREST => 150,
            BIOME_JUNGLE => 90,
            BIOME_SAVANNA => 60,
            BIOME_DESERT | BIOME_TUNDRA => -160,
            _ => -60,
        };
        if coastal[idx] || c.biome == BIOME_COAST {
            s += 140;
        }
        s
    };

    let mut rng = Rng::new(splitmix64(seed ^ 0xC0FF_EE00_1234_5678));

    // --- factions (4, one per culture, capitals spread over the map) -----
    let mut factions: Vec<Faction> = Vec::new();
    let mut capital_cells: Vec<usize> = Vec::new();
    for f in 0..4u32 {
        let culture = f as u8;
        let (x0, x1, y0, y1) = match f {
            0 => (0, w / 2, 0, h / 2),
            1 => (w / 2, w, 0, h / 2),
            2 => (0, w / 2, h / 2, h),
            _ => (w / 2, w, h / 2, h),
        };
        let mut best: Option<(i32, usize)> = None;
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = cell_index(width, x as i32, y as i32);
                let s = score_of(idx, &cells);
                let far_enough = capital_cells.iter().all(|&c| {
                    let cx = (c as u32 % width) as i64;
                    let cy = (c as u32 / width) as i64;
                    (cx - x).abs() + (cy - y).abs() >= w / 5
                });
                if s > i32::MIN / 4 && far_enough {
                    if best.map_or(true, |(bs, _)| s > bs) {
                        best = Some((s, idx));
                    }
                }
            }
        }
        let capital_cell = best.map(|(_, i)| i).unwrap_or_else(|| {
            // Fallback: best cell anywhere.
            let mut b = (i32::MIN, 0usize);
            for (i, c) in cells.iter().enumerate() {
                let s = score_of(i, &cells);
                if s > b.0 {
                    b = (s, i);
                }
            }
            b.1
        });
        capital_cells.push(capital_cell);
        factions.push(Faction {
            id: f,
            name: names::faction_name(&mut rng, culture, f),
            color: culture,
            power: 0,
            relations: vec![0; 4],
            wars: Vec::new(),
            capital: NONE_ID,
        });
    }

    // --- place settlements (capitals first, then greedy by score) -------
    let mut candidates: Vec<(i32, u32)> = (0..n as u32)
        .map(|i| (score_of(i as usize, &cells), i))
        .filter(|&(s, _)| s > 0)
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

    let min_dist = 3i64;
    let mut chosen: Vec<usize> = Vec::new();
    let mut is_chosen = vec![false; n];
    for &cap in &capital_cells {
        chosen.push(cap);
        is_chosen[cap] = true;
    }
    for &(_, idx) in &candidates {
        if chosen.len() >= settlement_target {
            break;
        }
        let idx = idx as usize;
        if is_chosen[idx] {
            continue;
        }
        let x = (idx as i64) % w;
        let y = (idx as i64) / w;
        let ok = chosen.iter().all(|&c| {
            let cx = (c as i64) % w;
            let cy = (c as i64) / w;
            (cx - x).abs() + (cy - y).abs() >= min_dist
        });
        if ok {
            chosen.push(idx);
            is_chosen[idx] = true;
        }
    }

    // --- build the World skeleton ----------------------------------------
    let mut world = World {
        seed,
        width,
        height,
        tick: 0,
        cells,
        settlements: Vec::new(),
        persons: Vec::new(),
        factions,
        chronicle: Vec::new(),
        command_log: Vec::new(),
        player_faction: 0,
        player_xp: 0,
        focus_settlement: 0,
        last_month_done: 0,
        last_year_done: 0,
        next_seq: 1,
        settlements_version: 0,
        biomes_version: 0,
    };

    let capital_set = |idx: usize| capital_cells.contains(&idx);
    let mut next_person_id: u32 = 0;

    for &idx in &chosen {
        let (x, y) = ((idx as i64) % w, (idx as i64) / w);
        // Faction: nearest capital.
        let mut best_f = 0u32;
        let mut best_d = i64::MAX;
        for (f, &cap) in capital_cells.iter().enumerate() {
            let cx = (cap as i64) % w;
            let cy = (cap as i64) / w;
            let d = (cx - x).abs() + (cy - y).abs();
            if d < best_d {
                best_d = d;
                best_f = f as u32;
            }
        }
        let is_capital = capital_set(idx);
        let sid = world.settlements.len() as u32;
        let score = score_of(idx, &world.cells).max(0) as u64;
        let base_pop = 45 + (score / 12).min(105) as u32 + rng.next_range(if is_capital { 90 } else { 40 }) as u32;
        let pop = base_pop.max(30);

        let mut buildings = 0u32;
        let cell = &world.cells[idx];
        if cell.biome == BIOME_COAST {
            if rng.chance_permille(550) {
                buildings |= BLD_DOCK;
            }
        }
        if cell.fertility > 450 && rng.chance_permille(450) {
            buildings |= BLD_GRANARY;
        }
        if cell.mineral > 420 && rng.chance_permille(600) {
            buildings |= BLD_MINE;
        }
        if is_capital {
            buildings |= BLD_MARKET;
            if cell.biome == BIOME_COAST {
                buildings |= BLD_DOCK;
            }
        }

        let settlement = Settlement {
            id: sid,
            name: names::settlement_name(&mut rng, (best_f % 4) as u8),
            cell: idx as u32,
            faction: best_f,
            food: pop as i64 * (150 + rng.next_range(120) as i64),
            goods: pop as i64 * (6 + rng.next_range(18) as i64),
            morale: 520,
            founded_year: 0,
            active: true,
            buildings,
            policy: POLICY_BALANCED,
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
        world.settlements.push(settlement);
        world.cells[idx].settlement = sid;
        if is_capital {
            world.factions[best_f as usize].capital = sid;
        }
        world.chronicle.push(ChronicleRecord {
            tick: 0,
            kind: REC_FOUNDED,
            a: sid,
            b: best_f,
            c: NONE_ID,
            x: pop as i64,
            y: 0,
            caused_by: NONE_ID,
        });

        // Founding population (individual records; aggregates mirror them).
        for _ in 0..pop {
            let person = make_person(&mut rng, next_person_id, idx as u32, sid, (best_f % 4) as u8, i32::MIN, &world.cells);
            next_person_id += 1;
            world.persons.push(person);
        }
    }

    // Territory: nearest settlement's faction (Voronoi over land cells).
    for idx in 0..n {
        if world.cells[idx].biome == BIOME_OCEAN {
            continue;
        }
        let x = (idx as i64) % w;
        let y = (idx as i64) / w;
        let mut best: Option<(i64, u32)> = None;
        for s in &world.settlements {
            let sx = (s.cell as i64) % w;
            let sy = (s.cell as i64) / w;
            let d = (sx - x).abs() + (sy - y).abs();
            if best.map_or(true, |(bd, _)| d < bd) {
                best = Some((d, s.faction));
            }
        }
        if let Some((_, f)) = best {
            world.cells[idx].owner_faction = f;
        }
    }

    // Focus = player faction capital; capacities; initial rosters.
    world.focus_settlement = world.factions[0].capital;
    for sid in 0..world.settlements.len() as u32 {
        world.recompute_capacity(sid);
    }
    world.refresh_roster(0);
    world.recompute_faction_power();
    world
}

// Invalid placeholder replaced below (kept out of compilation by cfg).
#[allow(dead_code)]
const BIOME_STEPPE_PLACEHOLDER: u8 = 0;

// ---------------------------------------------------------------------------
// Person factory (shared by generation and yearly births)
// ---------------------------------------------------------------------------
/// Roll 2–4 traits with conflict rejection.
pub fn roll_traits(rng: &mut Rng) -> u32 {
    let count = 2 + rng.next_range(3) as u32;
    let mut traits: u32 = 0;
    let mut tries = 0;
    while traits.count_ones() < count && tries < 16 {
        tries += 1;
        let idx = rng.next_range(TRAIT_COUNT as u64) as u32;
        let bit = 1u32 << idx;
        if traits & bit != 0 {
            continue;
        }
        let conflict = TRAIT_CONFLICTS
            .iter()
            .any(|&(a, b)| (a == bit && traits & b != 0) || (b == bit && traits & a != 0));
        if conflict {
            continue;
        }
        traits |= bit;
    }
    traits
}

fn roll_skill(rng: &mut Rng) -> u16 {
    let r = rng.next_range(100);
    match r {
        0..=54 => (rng.next_range(2)) as u16,
        55..=79 => (2 + rng.next_range(2)) as u16,
        80..=94 => (4 + rng.next_range(3)) as u16,
        _ => (7 + rng.next_range(3)) as u16,
    }
}

/// Pick a favourite food from what the home biome produces (plus fish on
/// any coast-adjacent location).
pub fn pick_favorite_food(rng: &mut Rng, biome: u8) -> u8 {
    let foods = biome_foods(biome);
    if foods.is_empty() {
        return FOOD_BREAD;
    }
    foods[(rng.next_range(foods.len() as u64)) as usize]
}

/// Create one person. `birth_year` may be negative for founding population
/// (age distribution is decided here from the rng stream).
pub fn make_person(
    rng: &mut Rng,
    id: u32,
    cell: u32,
    home: u32,
    culture: u8,
    birth_year: i32,
    cells: &[Cell],
) -> Person {
    let roll = rng.next_range(1000);
    let age: i32 = if roll < 300 {
        rng.next_range(16) as i32
    } else if roll < 800 {
        16 + rng.next_range(40) as i32
    } else {
        56 + rng.next_range(20) as i32
    };
    let by = if birth_year == i32::MIN { -age } else { birth_year };
    let biome = cells.get(cell as usize).map(|c| c.biome).unwrap_or(BIOME_PLAINS);
    let mut skills = [0u16; SKILL_COUNT];
    for s in skills.iter_mut() {
        *s = roll_skill(rng);
    }
    Person {
        id,
        name: names::person_name(rng, culture),
        sex: rng.next_range(2) as u8,
        birth_year: by,
        death_year: -1,
        alive: true,
        home,
        cell,
        layer: 0,
        occupation: OCC_CHILD,
        traits: roll_traits(rng),
        favorite_food: pick_favorite_food(rng, biome),
        skills,
        satisfaction: 500,
        hunger: 0,
        energy: 800,
        activity: ACT_IDLE,
        activity_since: 0,
        activity_until: 0,
        leader_of: NONE_ID,
        spouse: NONE_ID,
    }
}

/// The tick at the start of the first year (convenience for callers).
pub fn ticks_per_year() -> u64 {
    TICKS_PER_YEAR
}
