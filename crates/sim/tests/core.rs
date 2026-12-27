//! Integration tests for the deterministic core.
//!
//! These encode the design contract:
//! * same seed + same commands + same time mode => same world hash;
//! * save/load is transparent (continue after load == uninterrupted run);
//! * a sparse frontier world visibly develops over centuries: population
//!   grows, new settlements are founded, the chronicle records causal
//!   chains (an event record pointing at the record that caused it);
//! * the climate drifts: biomes change over long horizons;
//! * commands validate and mutate state through the one command interface.

use gg_sim::calendar::TICKS_PER_HOUR;
use gg_sim::model::*;
use gg_sim::{generate, World};

fn small_world(seed: u64) -> World {
    generate(seed, 64, 64, 24)
}

#[test]
fn generation_is_deterministic() {
    let a = small_world(42);
    let b = small_world(42);
    assert_eq!(a.world_hash(), b.world_hash());
    assert_eq!(a.settlements.len(), b.settlements.len());
    assert!(a.settlements.len() >= 20, "expected a populated frontier");
    assert!(a.alive_count() > 1000);
    // Every settlement cell knows its occupant; every person has traits.
    for s in &a.settlements {
        assert_eq!(a.cells[s.cell as usize].settlement, s.id);
    }
    for p in &a.persons {
        assert!(p.traits.count_ones() >= 1, "person {} has no character", p.id);
        assert!(p.favorite_food < FOOD_COUNT);
    }
}

#[test]
fn fast_forward_is_deterministic() {
    let mut a = small_world(7);
    let mut b = small_world(7);
    a.fast_forward_years(50);
    b.fast_forward_years(50);
    assert_eq!(a.world_hash(), b.world_hash());
    assert_eq!(a.tick, 50 * gg_sim::calendar::TICKS_PER_YEAR);
}

#[test]
fn world_develops_over_centuries() {
    let mut w = small_world(99);
    let pop0 = w.alive_count();
    let towns0 = w.settlements.iter().filter(|s| s.active).count();
    let hash0 = w.world_hash();

    w.fast_forward_years(200);

    let pop1 = w.alive_count();
    let towns1 = w.settlements.iter().filter(|s| s.active).count();
    assert_ne!(w.world_hash(), hash0, "200 years must change the world");
    assert!(
        pop1 > pop0,
        "population should grow on a fed frontier: {} -> {}",
        pop0,
        pop1
    );
    assert!(
        towns1 >= towns0,
        "settlements should be founded over time: {} -> {}",
        towns0,
        towns1
    );
    // The chronicle must contain causal chains: events caused by events.
    let chained = w
        .chronicle
        .iter()
        .filter(|r| r.caused_by != NONE_ID)
        .count();
    assert!(chained >= 3, "expected causal chains, found {}", chained);
    assert!(w.chronicle.len() > 100, "chronicle should record history");
}

#[test]
fn save_load_roundtrip_preserves_future() {
    let mut w = small_world(1234);
    w.fast_forward_years(30);
    let hash_before = w.world_hash();
    let bytes = w.save_bytes();
    let mut loaded = World::load_bytes(&bytes).expect("load own save");
    assert_eq!(loaded.world_hash(), hash_before);

    // Continuing after load must match an uninterrupted run bit-for-bit.
    loaded.fast_forward_years(20);
    let mut straight = small_world(1234);
    straight.fast_forward_years(50);
    assert_eq!(loaded.world_hash(), straight.world_hash());
}

#[test]
fn climate_drift_changes_biomes() {
    let mut w = small_world(555);
    let biomes0: Vec<u8> = w.cells.iter().map(|c| c.biome).collect();
    w.fast_forward_years(400);
    let changed = biomes0
        .iter()
        .zip(w.cells.iter())
        .filter(|(a, c)| **a != c.biome)
        .count();
    assert!(changed > 0, "400 years of climate drift must move biomes");
}

#[test]
fn commands_validate_and_apply() {
    let mut w = small_world(2024);
    let capital = w.factions[w.player_faction as usize].capital;
    assert_ne!(capital, NONE_ID);
    let goods0 = w.settlements[capital as usize].goods;

    // Build something the capital does not have yet.
    let missing = [BLD_GRANARY, BLD_FARM, BLD_DOCK, BLD_MARKET]
        .into_iter()
        .find(|&b| !w.settlements[capital as usize].has(b))
        .expect("capital misses some building");
    // Market/Wall need leadership 1; use a level-0 building if possible.
    let bit = if building_min_leadership(missing) == 0 {
        missing
    } else {
        BLD_GRANARY
    };
    if w.settlements[capital as usize].has(bit) {
        // Already built: building again must be rejected.
        let res = w.apply_command(Command {
            tick: 0,
            seq: 0,
            faction: w.player_faction,
            kind: CommandKind::Build {
                settlement: capital,
                building: bit,
            },
        });
        assert!(res.is_err());
        return;
    }
    w.settlements[capital as usize].goods = goods0.max(building_cost(bit) + 50);
    let res = w.apply_command(Command {
        tick: 0,
        seq: 0,
        faction: w.player_faction,
        kind: CommandKind::Build {
            settlement: capital,
            building: bit,
        },
    });
    assert!(res.is_ok(), "build rejected: {:?}", res.err());
    assert!(w.settlements[capital as usize].has(bit));
    assert!(w.settlements[capital as usize].goods < goods0.max(building_cost(bit) + 50));
    // A command record exists and XP was granted.
    assert!(w.chronicle.iter().any(|r| r.kind == REC_COMMAND));
    assert!(w.player_xp > 0);
    // Building twice is rejected.
    let res2 = w.apply_command(Command {
        tick: 0,
        seq: 0,
        faction: w.player_faction,
        kind: CommandKind::Build {
            settlement: capital,
            building: bit,
        },
    });
    assert!(res2.is_err());
}

#[test]
fn detailed_ticks_run_routines() {
    let mut w = small_world(31337);
    w.focus_settlement = w.factions[w.player_faction as usize].capital;
    for _ in 0..24 * TICKS_PER_HOUR {
        w.step_tick();
    }
    // After a full day, focused people must have worked/slept/eaten.
    let focus = w.focus_settlement;
    let mut saw_work = false;
    let mut saw_sleep_or_eat = false;
    for p in &w.persons {
        if p.alive && p.home == focus {
            if p.activity == ACT_WORK {
                saw_work = true;
            }
            if p.activity == ACT_SLEEP || p.activity == ACT_EAT {
                saw_sleep_or_eat = true;
            }
        }
    }
    assert!(saw_work, "someone should be working during the day");
    assert!(saw_sleep_or_eat);
    assert_eq!(w.tick, 24 * TICKS_PER_HOUR);
}


#[test]
fn diag_dynamics() {
    // TEMPORARY diagnostic (removed once dynamics are understood):
    // prints per-year population/food/deaths and save-load divergence.
    let mut w = small_world(99);
    let report = |w: &World, y: i32| {
        let pop = w.alive_count();
        let towns = w.settlements.iter().filter(|s| s.active).count();
        let mut fd_sum = 0i64;
        let mut fd_n = 0i64;
        let mut hungry_towns = 0;
        for s in &w.settlements {
            if !s.active { continue; }
            let p = w.population_of(s.id).max(1) as i64;
            fd_sum += s.food / p;
            fd_n += 1;
            if s.months_hungry > 0 { hungry_towns += 1; }
        }
        let deaths = w.persons.iter().filter(|p| p.death_year == y - 1).count();
        let births = w.persons.iter().filter(|p| p.birth_year == y - 1).count();
        let cap_sum: u32 = w.settlements.iter().filter(|s| s.active).map(|s| s.capacity).sum();
        let towns_full = w.settlements.iter().filter(|s| s.active && w.population_of(s.id) >= s.capacity).count();
        let farmers: u32 = w.settlements.iter().map(|s| s.occ_counts[OCC_FARMER as usize]).sum();
        let wars: usize = w.factions.iter().map(|f| f.wars.len()).sum::<usize>() / 2;
        let wars_ever = w.chronicle.iter().filter(|r| r.kind == REC_WAR).count();
        let peace_ever = w.chronicle.iter().filter(|r| r.kind == REC_PEACE).count();
        let min_rel = w.factions.iter().flat_map(|f| f.relations.iter()).copied().min().unwrap_or(0);
        let plague_towns = w.settlements.iter().filter(|s| s.active && y - 1 <= s.plague_until).count();
        let abandoned = w.settlements.iter().filter(|s| !s.active).count();
        let (m_sum, m_n) = w.settlements.iter().filter(|s| s.active).fold((0i64, 0i64), |(a, b), s| (a + s.morale as i64, b + 1));
        let avg_morale = if m_n > 0 { m_sum / m_n } else { -1 };
        println!(
            "DIAG y={} pop={} towns={} aband={} wars={} wars_ever={} peace={} min_rel={} plague={} morale={} cap_sum={} towns_full={} avg_food_days={} hungry_towns={} farmers={} deaths={} births={} chron={}",
            y, pop, towns, abandoned, wars, wars_ever, peace_ever, min_rel, plague_towns, avg_morale, cap_sum, towns_full, if fd_n>0 {fd_sum/fd_n} else {-1}, hungry_towns, farmers, deaths, births, w.chronicle.len()
        );
    };
    report(&w, 0);
    for y in 1..=200 {
        w.fast_forward_years(1);
        if y % 10 == 0 || [1,2,3,4,5,7,15,25].contains(&y) { report(&w, y); }
    }
    // save/load divergence per year
    let mut a = small_world(1234);
    a.fast_forward_years(30);
    let bytes = a.save_bytes();
    let mut b = World::load_bytes(&bytes).expect("load");
    println!("DIAG load-hash equal={}", a.world_hash() == b.world_hash());
    for yy in 31..=50 {
        a.fast_forward_years(1);
        b.fast_forward_years(1);
        println!("DIAG y={} straight={} loaded={} equal={} popA={} popB={} chronA={} chronB={}",
            yy, a.world_hash(), b.world_hash(), a.world_hash()==b.world_hash(), a.alive_count(), b.alive_count(), a.chronicle.len(), b.chronicle.len());
    }
    panic!("diag-dump");
}
