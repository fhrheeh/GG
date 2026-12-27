//! Core data model of the world.
//!
//! Everything is plain data with stable integer ids (index into a `Vec`).
//! The simulation never stores logic in these structs; behaviour lives in
//! `sim.rs`, generation in `gen.rs`, serialisation in `save.rs`.
//!
//! Design notes tied to the world concept:
//!
//! * A map *cell* is a **location**. The continent is a grid of locations
//!   (default 250×250). A location has a vertical stack of *layers*
//!   (surface + underground). Layer 0 is the surface; a mine can descend
//!   through `depth_layers` levels, the deepest one up to 10 levels down.
//! * Climate is a smooth field over the continent: temperature falls from
//!   south (+33 °C) to north (−22 °C) and with altitude; moisture comes from
//!   noise, distance to sea and a prevailing west wind. Biome is derived
//!   from (temperature, moisture, elevation) and re-derived as the climate
//!   slowly drifts over centuries, so the map visibly changes.
//! * A *person* is an individual with character traits (a `u32` bitset) and
//!   a favourite food. Traits change behaviour numbers: migration desire,
//!   work output, schedule, faction loyalty, war participation, mortality.
//! * Population is two-tier: settlement aggregates (`food`, `goods`,
//!   `population` is derived from person records) are always simulated;
//!   individual persons are updated every game-year in Historical mode and
//!   per-tick only for the focused settlement's cohort in Detailed mode.

use crate::rng::hash_at;

// ---------------------------------------------------------------------------
// Roll channels: independent families of the counter-based RNG.
// ---------------------------------------------------------------------------
pub const CH_DEATH: u64 = 1;
pub const CH_LIFE: u64 = 2;
pub const CH_WEATHER: u64 = 3;
pub const CH_CLIMATE: u64 = 4;
pub const CH_MIGRATION: u64 = 5;
pub const CH_PLAGUE: u64 = 6;
pub const CH_WAR: u64 = 7;
pub const CH_TRADE: u64 = 8;
pub const CH_LAYER: u64 = 9;

pub const NONE_ID: u32 = u32::MAX;

// ---------------------------------------------------------------------------
// Biomes
// ---------------------------------------------------------------------------
pub const BIOME_OCEAN: u8 = 0;
pub const BIOME_COAST: u8 = 1;
pub const BIOME_PLAINS: u8 = 2;
pub const BIOME_FOREST: u8 = 3;
pub const BIOME_DESERT: u8 = 4;
pub const BIOME_SAVANNA: u8 = 5;
pub const BIOME_TUNDRA: u8 = 6;
pub const BIOME_TAIGA: u8 = 7;
pub const BIOME_MOUNTAINS: u8 = 8;
pub const BIOME_ALPINE: u8 = 9;
pub const BIOME_JUNGLE: u8 = 10;
pub const BIOME_COUNT: u8 = 11;

pub fn biome_name(b: u8) -> &'static str {
    match b {
        BIOME_OCEAN => "Ocean",
        BIOME_COAST => "Coast",
        BIOME_PLAINS => "Plains",
        BIOME_FOREST => "Forest",
        BIOME_DESERT => "Desert",
        BIOME_SAVANNA => "Savanna",
        BIOME_TUNDRA => "Tundra",
        BIOME_TAIGA => "Taiga",
        BIOME_MOUNTAINS => "Mountains",
        BIOME_ALPINE => "Alpine",
        BIOME_JUNGLE => "Jungle",
        _ => "Unknown",
    }
}

/// Base RGB for rendering (the app layer tints from this table).
pub fn biome_color(b: u8) -> (u8, u8, u8) {
    match b {
        BIOME_OCEAN => (34, 70, 138),
        BIOME_COAST => (198, 180, 128),
        BIOME_PLAINS => (112, 164, 86),
        BIOME_FOREST => (50, 104, 58),
        BIOME_DESERT => (220, 180, 92),
        BIOME_SAVANNA => (182, 170, 86),
        BIOME_TUNDRA => (154, 162, 144),
        BIOME_TAIGA => (74, 98, 76),
        BIOME_MOUNTAINS => (130, 120, 106),
        BIOME_ALPINE => (236, 236, 240),
        BIOME_JUNGLE => (28, 122, 64),
        _ => (255, 0, 255),
    }
}

/// Foods this biome naturally produces. A person's favourite food is picked
/// from the foods their home region can produce (plus imports later).
pub fn biome_foods(b: u8) -> &'static [u8] {
    match b {
        BIOME_OCEAN => &[FOOD_FISH],
        BIOME_COAST => &[FOOD_FISH, FOOD_BREAD, FOOD_MEAT],
        BIOME_PLAINS => &[FOOD_BREAD, FOOD_MEAT, FOOD_CHEESE, FOOD_PORRIDGE],
        BIOME_FOREST => &[FOOD_BERRIES, FOOD_MUSHROOM, FOOD_MEAT, FOOD_HONEY],
        BIOME_DESERT => &[FOOD_DATES, FOOD_ROOTS],
        BIOME_SAVANNA => &[FOOD_MEAT, FOOD_PORRIDGE, FOOD_DATES],
        BIOME_TUNDRA => &[FOOD_ROOTS, FOOD_FISH, FOOD_MEAT],
        BIOME_TAIGA => &[FOOD_MEAT, FOOD_MUSHROOM, FOOD_BERRIES],
        BIOME_MOUNTAINS => &[FOOD_CHEESE, FOOD_MEAT, FOOD_ROOTS],
        BIOME_ALPINE => &[FOOD_CHEESE, FOOD_ROOTS],
        BIOME_JUNGLE => &[FOOD_SPICE, FOOD_BERRIES, FOOD_HONEY, FOOD_MEAT],
        _ => &[FOOD_BREAD],
    }
}

/// Classify a biome from climate. `temp_c` is centi-degrees Celsius,
/// `moisture` and `elevation` are in the model's native units.
pub fn classify_biome(temp_c: i32, moisture: u16, elevation_m: i16, coastal: bool) -> u8 {
    if elevation_m < 0 {
        return BIOME_OCEAN;
    }
    if elevation_m > 1500 || (elevation_m > 1100 && temp_c < 0) {
        return BIOME_ALPINE;
    }
    if coastal && elevation_m < 60 {
        return BIOME_COAST;
    }
    if elevation_m > 950 {
        return BIOME_MOUNTAINS;
    }
    if temp_c < -1500 {
        return BIOME_TUNDRA;
    }
    if temp_c < -400 {
        return if moisture >= 320 { BIOME_TAIGA } else { BIOME_TUNDRA };
    }
    if temp_c > 2300 && moisture > 620 {
        return BIOME_JUNGLE;
    }
    if temp_c > 1200 && moisture < 220 {
        return BIOME_DESERT;
    }
    if temp_c > 1700 && moisture < 420 {
        return BIOME_SAVANNA;
    }
    if temp_c < 500 && moisture < 300 {
        return BIOME_SAVANNA;
    }
    if moisture >= 450 {
        BIOME_FOREST
    } else {
        BIOME_PLAINS
    }
}

// ---------------------------------------------------------------------------
// Foods
// ---------------------------------------------------------------------------
pub const FOOD_BREAD: u8 = 0;
pub const FOOD_MEAT: u8 = 1;
pub const FOOD_FISH: u8 = 2;
pub const FOOD_CHEESE: u8 = 3;
pub const FOOD_BERRIES: u8 = 4;
pub const FOOD_MUSHROOM: u8 = 5;
pub const FOOD_HONEY: u8 = 6;
pub const FOOD_DATES: u8 = 7;
pub const FOOD_ROOTS: u8 = 8;
pub const FOOD_PORRIDGE: u8 = 9;
pub const FOOD_SPICE: u8 = 10;
pub const FOOD_COUNT: u8 = 11;

pub fn food_name(f: u8) -> &'static str {
    match f {
        FOOD_BREAD => "Bread",
        FOOD_MEAT => "Meat",
        FOOD_FISH => "Fish",
        FOOD_CHEESE => "Cheese",
        FOOD_BERRIES => "Berries",
        FOOD_MUSHROOM => "Mushroom",
        FOOD_HONEY => "Honey",
        FOOD_DATES => "Dates",
        FOOD_ROOTS => "Roots",
        FOOD_PORRIDGE => "Grain porridge",
        FOOD_SPICE => "Spice stew",
        _ => "?",
    }
}

// ---------------------------------------------------------------------------
// Occupations, skills, activities
// ---------------------------------------------------------------------------
pub const OCC_CHILD: u8 = 0;
pub const OCC_FARMER: u8 = 1;
pub const OCC_MINER: u8 = 2;
pub const OCC_FISHER: u8 = 3;
pub const OCC_HUNTER: u8 = 4;
pub const OCC_TRADER: u8 = 5;
pub const OCC_GUARD: u8 = 6;
pub const OCC_BUILDER: u8 = 7;
pub const OCC_CRAFTER: u8 = 8;
pub const OCC_SCHOLAR: u8 = 9;
pub const OCC_LEADER: u8 = 10;
pub const OCC_COUNT: usize = 11;

pub fn occupation_name(o: u8) -> &'static str {
    match o {
        OCC_CHILD => "Child",
        OCC_FARMER => "Farmer",
        OCC_MINER => "Miner",
        OCC_FISHER => "Fisher",
        OCC_HUNTER => "Hunter",
        OCC_TRADER => "Trader",
        OCC_GUARD => "Guard",
        OCC_BUILDER => "Builder",
        OCC_CRAFTER => "Crafter",
        OCC_SCHOLAR => "Scholar",
        OCC_LEADER => "Leader",
        _ => "?",
    }
}

pub const SKILL_FARMING: usize = 0;
pub const SKILL_MINING: usize = 1;
pub const SKILL_TRADE: usize = 2;
pub const SKILL_COMBAT: usize = 3;
pub const SKILL_DIPLOMACY: usize = 4;
pub const SKILL_CRAFT: usize = 5;
pub const SKILL_COUNT: usize = 6;

pub fn skill_name(s: usize) -> &'static str {
    match s {
        SKILL_FARMING => "Farming",
        SKILL_MINING => "Mining",
        SKILL_TRADE => "Trade",
        SKILL_COMBAT => "Combat",
        SKILL_DIPLOMACY => "Diplomacy",
        SKILL_CRAFT => "Crafting",
        _ => "?",
    }
}

/// Leadership level from XP: level = floor(sqrt(xp / 100)).
/// Thresholds: 0, 100, 400, 900, 1600, ... for levels 0, 1, 2, 3, 4...
pub fn leadership_level(xp: u32) -> u32 {
    let mut level = 0u32;
    while (level + 1) * (level + 1) * 100 <= xp {
        level += 1;
    }
    level
}

pub const ACT_IDLE: u8 = 0;
pub const ACT_WORK: u8 = 1;
pub const ACT_EAT: u8 = 2;
pub const ACT_SLEEP: u8 = 3;
pub const ACT_SOCIAL: u8 = 4;
pub const ACT_TRAVEL: u8 = 5;

pub fn activity_name(a: u8) -> &'static str {
    match a {
        ACT_IDLE => "idle",
        ACT_WORK => "working",
        ACT_EAT => "eating",
        ACT_SLEEP => "sleeping",
        ACT_SOCIAL => "socialising",
        ACT_TRAVEL => "travelling",
        _ => "?",
    }
}

// ---------------------------------------------------------------------------
// Character traits (bitset on Person::traits)
// ---------------------------------------------------------------------------
// Traits are not flavour text: every trait has at least one numeric hook in
// sim.rs (migration desire, work output, daily schedule, mortality, war
// behaviour, food consumption, satisfaction). The table is kept here so the
// app layer can display a person's character.
pub const TRAIT_AMBITIOUS: u32 = 1 << 0; // seeks promotion, migrates to opportunity, founds expeditions
pub const TRAIT_DILIGENT: u32 = 1 << 1; // +work output
pub const TRAIT_LAZY: u32 = 1 << 2; // -work output, more idle time
pub const TRAIT_BRAVE: u32 = 1 << 3; // joins guards, stands in raids
pub const TRAIT_COWARD: u32 = 1 << 4; // avoids danger, flees to safer towns under threat
pub const TRAIT_KIND: u32 = 1 << 5; // +settlement morale drift, shares food
pub const TRAIT_CRUEL: u32 = 1 << 6; // -settlement morale drift
pub const TRAIT_GREEDY: u32 = 1 << 7; // prefers Trader/Miner, works harder when goods are valuable
pub const TRAIT_GENEROUS: u32 = 1 << 8; // +morale, donates food in shortages
pub const TRAIT_CURIOUS: u32 = 1 << 9; // travels, migrates to unknown/edge settlements
pub const TRAIT_STUBBORN: u32 = 1 << 10; // resists migration and policy change
pub const TRAIT_FLEXIBLE: u32 = 1 << 11; // migrates easily, adapts occupation
pub const TRAIT_NIGHTOWL: u32 = 1 << 12; // daily schedule shifted +8h
pub const TRAIT_EARLYBIRD: u32 = 1 << 13; // daily schedule shifted -2h
pub const TRAIT_BIG_EATER: u32 = 1 << 14; // consumes ~60% more food
pub const TRAIT_FOODIE: u32 = 1 << 15; // favourite-food satisfaction x3
pub const TRAIT_SICKLY: u32 = 1 << 16; // mortality x2
pub const TRAIT_HARDY: u32 = 1 << 17; // mortality x0.6
pub const TRAIT_LUCKY: u32 = 1 << 18; // favourable rolls slightly rerolled (migration/death checks)
pub const TRAIT_UNLUCKY: u32 = 1 << 19; // adverse rolls slightly more likely
pub const TRAIT_PEACEFUL: u32 = 1 << 20; // refuses guard duty, morale falls in war
pub const TRAIT_WARLIKE: u32 = 1 << 21; // prefers guard, +combat skill growth, supports war
pub const TRAIT_LONER: u32 = 1 << 22; // drifts to edge/wilderness settlements, avoids dense towns
pub const TRAIT_SOCIABLE: u32 = 1 << 23; // stays put, +morale in dense settlements

pub const TRAIT_COUNT: u32 = 24;

pub fn trait_name(bit_index: u32) -> &'static str {
    match bit_index {
        0 => "Ambitious",
        1 => "Diligent",
        2 => "Lazy",
        3 => "Brave",
        4 => "Coward",
        5 => "Kind",
        6 => "Cruel",
        7 => "Greedy",
        8 => "Generous",
        9 => "Curious",
        10 => "Stubborn",
        11 => "Flexible",
        12 => "Night Owl",
        13 => "Early Bird",
        14 => "Big Eater",
        15 => "Foodie",
        16 => "Sickly",
        17 => "Hardy",
        18 => "Lucky",
        19 => "Unlucky",
        20 => "Peaceful",
        21 => "Warlike",
        22 => "Loner",
        23 => "Sociable",
        _ => "?",
    }
}

pub fn has_trait(traits: u32, bit: u32) -> bool {
    traits & bit != 0
}

/// Display names of all set traits, in bit order.
pub fn trait_list(traits: u32) -> Vec<&'static str> {
    let mut out = Vec::new();
    for i in 0..TRAIT_COUNT {
        if traits & (1u32 << i) != 0 {
            out.push(trait_name(i));
        }
    }
    out
}

/// Pairs of traits that must never co-occur on one person.
pub const TRAIT_CONFLICTS: [(u32, u32); 8] = [
    (TRAIT_DILIGENT, TRAIT_LAZY),
    (TRAIT_BRAVE, TRAIT_COWARD),
    (TRAIT_KIND, TRAIT_CRUEL),
    (TRAIT_GREEDY, TRAIT_GENEROUS),
    (TRAIT_NIGHTOWL, TRAIT_EARLYBIRD),
    (TRAIT_SICKLY, TRAIT_HARDY),
    (TRAIT_LUCKY, TRAIT_UNLUCKY),
    (TRAIT_PEACEFUL, TRAIT_WARLIKE),
];

// ---------------------------------------------------------------------------
// Buildings and settlement policies
// ---------------------------------------------------------------------------
pub const BLD_GRANARY: u32 = 1 << 0; // food spoilage /20 instead of /50, +capacity
pub const BLD_FARM: u32 = 1 << 1; // farm yield x1.5
pub const BLD_MINE: u32 = 1 << 2; // enables mining down to mine_depth layers
pub const BLD_DOCK: u32 = 1 << 3; // fish food available, trade range x2
pub const BLD_WALL: u32 = 1 << 4; // raid losses reduced, +capacity
pub const BLD_MARKET: u32 = 1 << 5; // trader income x1.6, +morale, +capacity

pub fn building_name(bit: u32) -> &'static str {
    match bit {
        BLD_GRANARY => "Granary",
        BLD_FARM => "Farm",
        BLD_MINE => "Mine",
        BLD_DOCK => "Dock",
        BLD_WALL => "Wall",
        BLD_MARKET => "Market",
        _ => "?",
    }
}

/// Goods cost of a building.
pub fn building_cost(bit: u32) -> i64 {
    match bit {
        BLD_GRANARY => 40,
        BLD_FARM => 60,
        BLD_MINE => 80,
        BLD_DOCK => 70,
        BLD_WALL => 120,
        BLD_MARKET => 100,
        _ => 0,
    }
}

/// Minimum leadership level required (0 = can be built by anyone in charge).
pub fn building_min_leadership(bit: u32) -> u32 {
    match bit {
        BLD_WALL | BLD_MARKET => 1,
        _ => 0,
    }
}

pub const POLICY_BALANCED: u8 = 0;
pub const POLICY_FOOD_FIRST: u8 = 1;
pub const POLICY_EXPANSIONIST: u8 = 2;
pub const POLICY_TRADE: u8 = 3;

pub fn policy_name(p: u8) -> &'static str {
    match p {
        POLICY_BALANCED => "Balanced",
        POLICY_FOOD_FIRST => "Food first",
        POLICY_EXPANSIONIST => "Expansionist",
        POLICY_TRADE => "Trade focused",
        _ => "?",
    }
}

// ---------------------------------------------------------------------------
// Map cell = location with vertical layers
// ---------------------------------------------------------------------------
#[derive(Debug, Clone)]
pub struct Cell {
    /// Height in metres. Negative = below sea level (ocean floor).
    pub elevation_m: i16,
    /// 0..1000, mean annual wetness.
    pub moisture: u16,
    /// Current temperature, centi-degrees Celsius (climate drift applied).
    pub temperature_c: i32,
    /// Temperature before the slow climate drift of a given year.
    pub base_temperature_c: i32,
    pub biome: u8,
    /// 0..1000 agricultural suitability of the surface layer.
    pub fertility: u16,
    /// Number of vertical layers at this location, 1..=11.
    /// Layer 0 is the surface; layers 1.. are underground (mines, caves).
    /// A mountain cell can reach 11 layers: surface + 10 levels down.
    pub depth_layers: u8,
    /// 0..1000 surface-layer mineral richness of the deposit here.
    pub mineral: u16,
    /// Settlement occupying this location, or NONE_ID.
    pub settlement: u32,
    /// Faction territory (Voronoi by nearest settlement), NONE_ID in ocean.
    pub owner_faction: u32,
}

/// Deterministic mineral richness of one underground layer of a location.
/// Deeper layers are usually richer (up to a point), then taper off, with a
/// per-layer jitter so no two layers of one mine are identical. This keeps
/// deep mines valuable for centuries and gives DeepenMine a reason to exist.
pub fn layer_mineral(seed: u64, cell_index: u32, layer: u8, surface_mineral: u16) -> u16 {
    if layer == 0 {
        return surface_mineral;
    }
    let depth_per_mille = (620i64 + 70 * layer as i64).min(1350);
    let jitter = 700 + (hash_at(seed, cell_index as u64, layer as u64, CH_LAYER) % 600) as i64;
    let value = surface_mineral as i64 * depth_per_mille * jitter / 1_000_000;
    value.clamp(0, 1000) as u16
}

/// Vertical links ("stairs/shafts") between layers of a location.
/// Deterministic: layer L connects down to L+1 when the hash says a stair or
/// shaft was dug there. The surface always connects to each existing layer
/// through the mine workings if a Mine building exists; this helper is for
/// natural caves/ladders discovered later. Kept simple for the MVP:
/// every adjacent pair is connected unless the cell is ocean.
pub fn layers_connected(cell: &Cell, upper: u8) -> bool {
    cell.biome != BIOME_OCEAN && upper + 1 < cell.depth_layers
}

// ---------------------------------------------------------------------------
// Settlement
// ---------------------------------------------------------------------------
#[derive(Debug, Clone)]
pub struct Settlement {
    pub id: u32,
    pub name: String,
    /// Index of the occupied location cell.
    pub cell: u32,
    pub faction: u32,
    /// Food stock in abstract units (1 unit ≈ 1 person-day of food).
    pub food: i64,
    pub goods: i64,
    /// 0..1000.
    pub morale: i32,
    pub founded_year: i32,
    pub active: bool,
    /// Bitset of BLD_* buildings.
    pub buildings: u32,
    pub policy: u8,
    /// Deepest layer the mine currently exploits (0 = surface works only).
    pub mine_depth: u8,
    pub mine_exhausted: bool,
    /// Housing/population capacity, recomputed when buildings change.
    pub capacity: u32,
    /// Consecutive months with less than ~30 days of food.
    pub months_hungry: u32,
    /// True if any month of the current year was hungry (used for causality).
    pub hungry_this_year: bool,
    /// Chronicle id of the last famine/plague record, for caused-by chains.
    pub last_crisis_record: u32,
    /// Consecutive years below minimum viable population.
    pub low_years: u8,
    /// Plague active while current year <= plague_until (year granularity).
    pub plague_until: i32,
    pub plague_record: u32,
    /// Cached occupation headcounts, refreshed yearly in process_year.
    pub occ_counts: [u32; OCC_COUNT],
    /// 1000 = normal appetite; higher when many Big Eaters live here.
    pub big_eater_permille: u32,
    /// 0..1000 share of residents whose favourite food is locally available.
    pub fav_share: u32,
    /// Work-output factor per mille (Diligent/Greedy/Lazy composition).
    pub work_permille: u32,
    /// Monthly morale drift from Kind/Cruel/Generous composition (−40..40).
    pub morale_drift: i32,
}

impl Settlement {
    pub fn has(&self, building: u32) -> bool {
        self.buildings & building != 0
    }

    /// Days of food stock at current food consumption (approx).
    pub fn food_days(&self, population: u32) -> i64 {
        if population == 0 {
            return i64::MAX;
        }
        self.food / population as i64
    }
}

// ---------------------------------------------------------------------------
// Person
// ---------------------------------------------------------------------------
#[derive(Debug, Clone)]
pub struct Person {
    pub id: u32,
    pub name: String,
    /// 0 = female, 1 = male (affects names only in the MVP).
    pub sex: u8,
    pub birth_year: i32,
    pub death_year: i32,
    pub alive: bool,
    /// Settlement id this person calls home.
    pub home: u32,
    /// Current location cell index (usually the home settlement's cell).
    pub cell: u32,
    /// Current vertical layer inside the location (0 = surface).
    pub layer: u8,
    pub occupation: u8,
    pub traits: u32,
    /// FOOD_* id. Eating this food gives a satisfaction bonus; Foodies get
    /// triple. Availability depends on the home region's biome basket.
    pub favorite_food: u8,
    /// SKILL_* levels, 0..~20.
    pub skills: [u16; SKILL_COUNT],
    /// 0..1000 (500 = neutral). Drives migration and detailed behaviour.
    pub satisfaction: i16,
    /// 0..1000 detailed need (1000 = starving). Only meaningful in the
    /// focused settlement's detailed cohort.
    pub hunger: i16,
    /// 0..1000 detailed energy.
    pub energy: i16,
    pub activity: u8,
    pub activity_since: u64,
    pub activity_until: u64,
    /// Settlement this person rules, or NONE_ID.
    pub leader_of: u32,
    pub spouse: u32,
}

impl Person {
    pub fn age_at(&self, year: i32) -> i32 {
        year - self.birth_year
    }

    pub fn is_adult(&self, year: i32) -> bool {
        let a = self.age_at(year);
        (16..70).contains(&a)
    }

    pub fn skill_total(&self) -> u32 {
        self.skills.iter().map(|&s| s as u32).sum()
    }
}

// ---------------------------------------------------------------------------
// Faction
// ---------------------------------------------------------------------------
#[derive(Debug, Clone)]
pub struct Faction {
    pub id: u32,
    pub name: String,
    /// Palette index for rendering (0..4 cultures).
    pub color: u8,
    /// Recomputed yearly: population + settlements weight + goods weight.
    pub power: i64,
    /// relations[i] is our stance towards faction i, -1000..1000.
    pub relations: Vec<i32>,
    /// Wars: (enemy faction, chronicle record id that declared it, years at war).
    pub wars: Vec<(u32, u32, i32)>,
    pub capital: u32,
}

impl Faction {
    pub fn war_with(&self, other: u32) -> Option<(u32, i32)> {
        self.wars
            .iter()
            .find(|&&(f, _, _)| f == other)
            .map(|&(_, rec, years)| (rec, years))
    }

    pub fn relation_to(&self, other: u32) -> i32 {
        self.relations.get(other as usize).copied().unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// Chronicle
// ---------------------------------------------------------------------------
pub const REC_FOUNDED: u8 = 1;
pub const REC_EXPEDITION: u8 = 2;
pub const REC_HARVEST_GREAT: u8 = 3;
pub const REC_HARVEST_POOR: u8 = 4;
pub const REC_FAMINE: u8 = 5;
pub const REC_MIGRATION: u8 = 6;
pub const REC_TRADE: u8 = 7;
pub const REC_RAID: u8 = 8;
pub const REC_WAR: u8 = 9;
pub const REC_PEACE: u8 = 10;
pub const REC_PLAGUE_START: u8 = 11;
pub const REC_PLAGUE_END: u8 = 12;
pub const REC_MINE_EXHAUSTED: u8 = 13;
pub const REC_LEADER_DIED: u8 = 14;
pub const REC_ABANDONED: u8 = 15;
pub const REC_COMMAND: u8 = 16;
pub const REC_CLIMATE: u8 = 17;
pub const REC_BATTLE: u8 = 18;
/// Border incident between two factions (amount = severity).
pub const REC_BORDER: u8 = 19;

pub fn record_kind_name(kind: u8) -> &'static str {
    match kind {
        REC_FOUNDED => "Founded",
        REC_EXPEDITION => "Expedition",
        REC_HARVEST_GREAT => "Great harvest",
        REC_HARVEST_POOR => "Poor harvest",
        REC_FAMINE => "Famine",
        REC_MIGRATION => "Migration",
        REC_TRADE => "Trade",
        REC_RAID => "Raid",
        REC_WAR => "War declared",
        REC_PEACE => "Peace",
        REC_PLAGUE_START => "Plague",
        REC_PLAGUE_END => "Plague ended",
        REC_MINE_EXHAUSTED => "Mine exhausted",
        REC_LEADER_DIED => "Leader died",
        REC_ABANDONED => "Abandoned",
        REC_COMMAND => "Command",
        REC_CLIMATE => "Climate shift",
        REC_BATTLE => "Battle",
        _ => "?",
    }
}

/// One structured chronicle entry. Text is rendered by the presentation
/// layer from `kind` + ids/numbers; the core never stores prose. This keeps
/// saves small, localisation possible, and causal chains explicit:
/// `caused_by` is the index of the earlier record that triggered this one
/// (e.g. a player command → harvest policy → migration wave).
#[derive(Debug, Clone)]
pub struct ChronicleRecord {
    pub tick: u64,
    pub kind: u8,
    /// Primary subject: settlement id (or faction id for global records).
    pub a: u32,
    /// Secondary subject: settlement/faction/person id.
    pub b: u32,
    /// Tertiary subject (person id in suitable kinds).
    pub c: u32,
    /// Numeric parameter (amount of food, people moved, ...).
    pub x: i64,
    /// Secondary numeric parameter (building bit, policy, depth, ...).
    pub y: i64,
    pub caused_by: u32,
}

// ---------------------------------------------------------------------------
// Commands: the single verb interface shared by player, AI and (later) net
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, PartialEq)]
pub enum CommandKind {
    Build { settlement: u32, building: u32 },
    SetPolicy { settlement: u32, policy: u8 },
    SendCaravan { from: u32, to: u32, food: i64 },
    FoundExpedition { cell: u32 },
    DeclareWar { faction: u32 },
    MakePeace { faction: u32 },
    DeepenMine { settlement: u32 },
}

impl CommandKind {
    /// Stable numeric tag for logs/saves/UI.
    pub fn tag(&self) -> i64 {
        match self {
            CommandKind::Build { .. } => 1,
            CommandKind::SetPolicy { .. } => 2,
            CommandKind::SendCaravan { .. } => 3,
            CommandKind::FoundExpedition { .. } => 4,
            CommandKind::DeclareWar { .. } => 5,
            CommandKind::MakePeace { .. } => 6,
            CommandKind::DeepenMine { .. } => 7,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Command {
    pub tick: u64,
    pub seq: u32,
    /// The faction issuing the command (the player faction in the MVP).
    pub faction: u32,
    pub kind: CommandKind,
}

// ---------------------------------------------------------------------------
// World root
// ---------------------------------------------------------------------------
#[derive(Debug, Clone)]
pub struct World {
    pub seed: u64,
    pub width: u32,
    pub height: u32,
    pub tick: u64,
    pub cells: Vec<Cell>,
    pub settlements: Vec<Settlement>,
    pub persons: Vec<Person>,
    pub factions: Vec<Faction>,
    pub chronicle: Vec<ChronicleRecord>,
    pub command_log: Vec<Command>,
    pub player_faction: u32,
    pub player_xp: u32,
    /// Settlement whose people run on the detailed per-tick routine.
    pub focus_settlement: u32,
    /// Absolute months fully processed so far.
    pub last_month_done: u64,
    /// Years fully processed so far (year index of the next pending year).
    pub last_year_done: i32,
    pub next_seq: u32,
    /// Bumped whenever the set of settlements changes (founding/abandonment).
    pub settlements_version: u32,
    /// Bumped whenever at least one cell biome changes (climate step).
    pub biomes_version: u32,
}
