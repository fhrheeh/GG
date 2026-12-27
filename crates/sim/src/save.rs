//! Binary save/load for the whole `World`.
//!
//! Format (little-endian, fixed field order, no alignment padding):
//!
//! ```text
//! magic "GGW1" | schema_version u32 | rng_version u32
//! seed u64 | tick u64 | width u32 | height u32
//! last_month_done u64 | last_year_done i32
//! player_faction u32 | player_xp u32 | focus_settlement u32
//! next_seq u32 | settlements_version u32 | biomes_version u32
//! cells (count-prefixed fields, columnar)
//! settlements (len-prefixed strings)
//! persons (len-prefixed strings)
//! factions (relations + wars)
//! chronicle
//! command_log
//! ```
//!
//! The header carries everything replay/determinism needs (seed, tick,
//! calendar progress, schema and RNG versions), so a loaded world continues
//! bit-identically to an uninterrupted one. The round-trip property is
//! covered by a unit test (save → load → identical hash).

use crate::model::*;
use crate::sim::World;

pub const SAVE_MAGIC: &[u8; 4] = b"GGW1";
pub const SCHEMA_VERSION: u32 = 1;
pub const RNG_VERSION: u32 = 1;

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Writer { buf: Vec::new() }
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn boolean(&mut self, v: bool) {
        self.u8(v as u8);
    }
    fn string(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.data.len() {
            return Err("unexpected end of save data".to_string());
        }
        let out = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(self.u32()? as i32)
    }
    fn u64(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    fn i64(&mut self) -> Result<i64, String> {
        Ok(self.u64()? as i64)
    }
    fn boolean(&mut self) -> Result<bool, String> {
        Ok(self.u8()? != 0)
    }
    fn string(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "invalid utf-8 in save".to_string())
    }
}

impl World {
    pub fn save_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.buf.extend_from_slice(SAVE_MAGIC);
        w.u32(SCHEMA_VERSION);
        w.u32(RNG_VERSION);
        w.u64(self.seed);
        w.u64(self.tick);
        w.u32(self.width);
        w.u32(self.height);
        w.u64(self.last_month_done);
        w.i32(self.last_year_done);
        w.u32(self.player_faction);
        w.u32(self.player_xp);
        w.u32(self.focus_settlement);
        w.u32(self.next_seq);
        w.u32(self.settlements_version);
        w.u32(self.biomes_version);

        // Cells, columnar (compact and cache friendly).
        w.u32(self.cells.len() as u32);
        for c in &self.cells {
            w.u16(c.elevation_m as u16);
        }
        for c in &self.cells {
            w.u16(c.moisture);
        }
        for c in &self.cells {
            w.i32(c.temperature_c);
        }
        for c in &self.cells {
            w.i32(c.base_temperature_c);
        }
        for c in &self.cells {
            w.u8(c.biome);
        }
        for c in &self.cells {
            w.u16(c.fertility);
        }
        for c in &self.cells {
            w.u8(c.depth_layers);
        }
        for c in &self.cells {
            w.u16(c.mineral);
        }
        for c in &self.cells {
            w.u32(c.settlement);
        }
        for c in &self.cells {
            w.u32(c.owner_faction);
        }

        // Settlements.
        w.u32(self.settlements.len() as u32);
        for s in &self.settlements {
            w.u32(s.id);
            w.string(&s.name);
            w.u32(s.cell);
            w.u32(s.faction);
            w.i64(s.food);
            w.i64(s.goods);
            w.i32(s.morale);
            w.i32(s.founded_year);
            w.boolean(s.active);
            w.u32(s.buildings);
            w.u8(s.policy);
            w.u8(s.mine_depth);
            w.boolean(s.mine_exhausted);
            w.u32(s.capacity);
            w.u32(s.months_hungry);
            w.boolean(s.hungry_this_year);
            w.u32(s.last_crisis_record);
            w.u8(s.low_years);
            w.i32(s.plague_until);
            w.u32(s.plague_record);
            for &v in s.occ_counts.iter() {
                w.u32(v);
            }
            w.u32(s.big_eater_permille);
            w.u32(s.fav_share);
            w.u32(s.work_permille);
            w.i32(s.morale_drift);
        }

        // Persons.
        w.u32(self.persons.len() as u32);
        for p in &self.persons {
            w.u32(p.id);
            w.string(&p.name);
            w.u8(p.sex);
            w.i32(p.birth_year);
            w.i32(p.death_year);
            w.boolean(p.alive);
            w.u32(p.home);
            w.u32(p.cell);
            w.u8(p.layer);
            w.u8(p.occupation);
            w.u32(p.traits);
            w.u8(p.favorite_food);
            for &sk in p.skills.iter() {
                w.u16(sk);
            }
            w.u16(p.satisfaction as u16);
            w.u16(p.hunger as u16);
            w.u16(p.energy as u16);
            w.u8(p.activity);
            w.u64(p.activity_since);
            w.u64(p.activity_until);
            w.u32(p.leader_of);
            w.u32(p.spouse);
        }

        // Factions.
        w.u32(self.factions.len() as u32);
        for f in &self.factions {
            w.u32(f.id);
            w.string(&f.name);
            w.u8(f.color);
            w.i64(f.power);
            w.u32(f.relations.len() as u32);
            for &r in &f.relations {
                w.i32(r);
            }
            w.u32(f.wars.len() as u32);
            for &(enemy, rec, years) in &f.wars {
                w.u32(enemy);
                w.u32(rec);
                w.i32(years);
            }
            w.u32(f.capital);
        }

        // Chronicle.
        w.u32(self.chronicle.len() as u32);
        for r in &self.chronicle {
            w.u64(r.tick);
            w.u8(r.kind);
            w.u32(r.a);
            w.u32(r.b);
            w.u32(r.c);
            w.i64(r.x);
            w.i64(r.y);
            w.u32(r.caused_by);
        }

        // Command log.
        w.u32(self.command_log.len() as u32);
        for c in &self.command_log {
            w.u64(c.tick);
            w.u32(c.seq);
            w.u32(c.faction);
            match &c.kind {
                CommandKind::Build { settlement, building } => {
                    w.u8(1);
                    w.u32(*settlement);
                    w.u32(*building);
                }
                CommandKind::SetPolicy { settlement, policy } => {
                    w.u8(2);
                    w.u32(*settlement);
                    w.u8(*policy);
                }
                CommandKind::SendCaravan { from, to, food } => {
                    w.u8(3);
                    w.u32(*from);
                    w.u32(*to);
                    w.i64(*food);
                }
                CommandKind::FoundExpedition { cell } => {
                    w.u8(4);
                    w.u32(*cell);
                }
                CommandKind::DeclareWar { faction } => {
                    w.u8(5);
                    w.u32(*faction);
                }
                CommandKind::MakePeace { faction } => {
                    w.u8(6);
                    w.u32(*faction);
                }
                CommandKind::DeepenMine { settlement } => {
                    w.u8(7);
                    w.u32(*settlement);
                }
            }
        }

        w.buf
    }

    pub fn load_bytes(data: &[u8]) -> Result<World, String> {
        let mut r = Reader { data, pos: 0 };
        let magic = r.take(4)?;
        if !magic.starts_with(SAVE_MAGIC) {
            return Err("not a GG world save".to_string());
        }
        let schema = r.u32()?;
        if schema != SCHEMA_VERSION {
            return Err(format!("unsupported save schema {}", schema));
        }
        let _rng_version = r.u32()?;
        let seed = r.u64()?;
        let tick = r.u64()?;
        let width = r.u32()?;
        let height = r.u32()?;
        let last_month_done = r.u64()?;
        let last_year_done = r.i32()?;
        let player_faction = r.u32()?;
        let player_xp = r.u32()?;
        let focus_settlement = r.u32()?;
        let next_seq = r.u32()?;
        let settlements_version = r.u32()?;
        let biomes_version = r.u32()?;

        let n_cells = r.u32()? as usize;
        let mut elevation = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            elevation.push(r.u16()? as i16);
        }
        let mut moisture = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            moisture.push(r.u16()?);
        }
        let mut temperature = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            temperature.push(r.i32()?);
        }
        let mut base_temperature = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            base_temperature.push(r.i32()?);
        }
        let mut biome = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            biome.push(r.u8()?);
        }
        let mut fertility = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            fertility.push(r.u16()?);
        }
        let mut depth_layers = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            depth_layers.push(r.u8()?);
        }
        let mut mineral = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            mineral.push(r.u16()?);
        }
        let mut settlement_of = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            settlement_of.push(r.u32()?);
        }
        let mut owner = Vec::with_capacity(n_cells);
        for _ in 0..n_cells {
            owner.push(r.u32()?);
        }
        let mut cells = Vec::with_capacity(n_cells);
        for i in 0..n_cells {
            cells.push(Cell {
                elevation_m: elevation[i],
                moisture: moisture[i],
                temperature_c: temperature[i],
                base_temperature_c: base_temperature[i],
                biome: biome[i],
                fertility: fertility[i],
                depth_layers: depth_layers[i],
                mineral: mineral[i],
                settlement: settlement_of[i],
                owner_faction: owner[i],
            });
        }

        let n_s = r.u32()? as usize;
        let mut settlements = Vec::with_capacity(n_s);
        for _ in 0..n_s {
            let id = r.u32()?;
            let name = r.string()?;
            let cell = r.u32()?;
            let faction = r.u32()?;
            let food = r.i64()?;
            let goods = r.i64()?;
            let morale = r.i32()?;
            let founded_year = r.i32()?;
            let active = r.boolean()?;
            let buildings = r.u32()?;
            let policy = r.u8()?;
            let mine_depth = r.u8()?;
            let mine_exhausted = r.boolean()?;
            let capacity = r.u32()?;
            let months_hungry = r.u32()?;
            let hungry_this_year = r.boolean()?;
            let last_crisis_record = r.u32()?;
            let low_years = r.u8()?;
            let plague_until = r.i32()?;
            let plague_record = r.u32()?;
            let mut occ_counts = [0u32; OCC_COUNT];
            for v in occ_counts.iter_mut() {
                *v = r.u32()?;
            }
            let big_eater_permille = r.u32()?;
            let fav_share = r.u32()?;
            let work_permille = r.u32()?;
            let morale_drift = r.i32()?;
            settlements.push(Settlement {
                id,
                name,
                cell,
                faction,
                food,
                goods,
                morale,
                founded_year,
                active,
                buildings,
                policy,
                mine_depth,
                mine_exhausted,
                capacity,
                months_hungry,
                hungry_this_year,
                last_crisis_record,
                low_years,
                plague_until,
                plague_record,
                occ_counts,
                big_eater_permille,
                fav_share,
                work_permille,
                morale_drift,
            });
        }

        let n_p = r.u32()? as usize;
        let mut persons = Vec::with_capacity(n_p);
        for _ in 0..n_p {
            let id = r.u32()?;
            let name = r.string()?;
            let sex = r.u8()?;
            let birth_year = r.i32()?;
            let death_year = r.i32()?;
            let alive = r.boolean()?;
            let home = r.u32()?;
            let cell = r.u32()?;
            let layer = r.u8()?;
            let occupation = r.u8()?;
            let traits = r.u32()?;
            let favorite_food = r.u8()?;
            let mut skills = [0u16; SKILL_COUNT];
            for sk in skills.iter_mut() {
                *sk = r.u16()?;
            }
            let satisfaction = r.u16()? as i16;
            let hunger = r.u16()? as i16;
            let energy = r.u16()? as i16;
            let activity = r.u8()?;
            let activity_since = r.u64()?;
            let activity_until = r.u64()?;
            let leader_of = r.u32()?;
            let spouse = r.u32()?;
            persons.push(Person {
                id,
                name,
                sex,
                birth_year,
                death_year,
                alive,
                home,
                cell,
                layer,
                occupation,
                traits,
                favorite_food,
                skills,
                satisfaction,
                hunger,
                energy,
                activity,
                activity_since,
                activity_until,
                leader_of,
                spouse,
            });
        }

        let n_f = r.u32()? as usize;
        let mut factions = Vec::with_capacity(n_f);
        for _ in 0..n_f {
            let id = r.u32()?;
            let name = r.string()?;
            let color = r.u8()?;
            let power = r.i64()?;
            let n_rel = r.u32()? as usize;
            let mut relations = Vec::with_capacity(n_rel);
            for _ in 0..n_rel {
                relations.push(r.i32()?);
            }
            let n_wars = r.u32()? as usize;
            let mut wars = Vec::with_capacity(n_wars);
            for _ in 0..n_wars {
                let enemy = r.u32()?;
                let rec = r.u32()?;
                let years = r.i32()?;
                wars.push((enemy, rec, years));
            }
            let capital = r.u32()?;
            factions.push(Faction {
                id,
                name,
                color,
                power,
                relations,
                wars,
                capital,
            });
        }

        let n_ch = r.u32()? as usize;
        let mut chronicle = Vec::with_capacity(n_ch);
        for _ in 0..n_ch {
            let tick = r.u64()?;
            let kind = r.u8()?;
            let a = r.u32()?;
            let b = r.u32()?;
            let c = r.u32()?;
            let x = r.i64()?;
            let y = r.i64()?;
            let caused_by = r.u32()?;
            chronicle.push(ChronicleRecord {
                tick,
                kind,
                a,
                b,
                c,
                x,
                y,
                caused_by,
            });
        }

        let n_cmd = r.u32()? as usize;
        let mut command_log = Vec::with_capacity(n_cmd);
        for _ in 0..n_cmd {
            let ctick = r.u64()?;
            let seq = r.u32()?;
            let faction = r.u32()?;
            let tag = r.u8()?;
            let kind = match tag {
                1 => CommandKind::Build {
                    settlement: r.u32()?,
                    building: r.u32()?,
                },
                2 => CommandKind::SetPolicy {
                    settlement: r.u32()?,
                    policy: r.u8()?,
                },
                3 => CommandKind::SendCaravan {
                    from: r.u32()?,
                    to: r.u32()?,
                    food: r.i64()?,
                },
                4 => CommandKind::FoundExpedition { cell: r.u32()? },
                5 => CommandKind::DeclareWar { faction: r.u32()? },
                6 => CommandKind::MakePeace { faction: r.u32()? },
                7 => CommandKind::DeepenMine { settlement: r.u32()? },
                _ => return Err(format!("unknown command tag {}", tag)),
            };
            command_log.push(Command {
                tick: ctick,
                seq,
                faction,
                kind,
            });
        }

        Ok(World {
            seed,
            width,
            height,
            tick,
            cells,
            settlements,
            persons,
            factions,
            chronicle,
            command_log,
            player_faction,
            player_xp,
            focus_settlement,
            last_month_done,
            last_year_done,
            next_seq,
            settlements_version,
            biomes_version,
        })
    }
}
