//! Procedural name generation. Four cultures, each attached to a faction.
//! Names are generated from a deterministic [`Rng`] stream at creation time
//! and then stored on the entity, so saves stay self-contained.

use crate::rng::Rng;

struct Culture {
    given: &'static [&'static str],
    family: &'static [&'static str],
    place_heads: &'static [&'static str],
    place_tails: &'static [&'static str],
}

const NORTH: Culture = Culture {
    given: &[
        "Aldric", "Berta", "Casimir", "Dagny", "Einar", "Freya", "Gerda", "Hallvard", "Ingrid",
        "Jorund", "Katrin", "Leif", "Marta", "Nils", "Oda", "Rurik", "Sigrid", "Torsten", "Ulf",
        "Vera", "Waldemar", "Yrsa", "Bjarni", "Estrid",
    ],
    family: &[
        "Stonehand", "Ravenkel", "Ironfoot", "Wolfsen", "Barrow", "Hammer", "Frostborn", "Oakenshield",
        "Nightfjord", "Eldermere", "Blackwater", "Goldstrand",
    ],
    place_heads: &[
        "Stone", "Raven", "Iron", "Wolf", "Frost", "Oak", "Elder", "Black", "Gold", "High",
        "Deep", "Grey", "Storm", "Thorn",
    ],
    place_tails: &["ford", "berg", "haven", "wick", "stead", "marsh", "hold", "fell"],
};

const SOUTH: Culture = Culture {
    given: &[
        "Amara", "Basil", "Cyra", "Darius", "Elisa", "Farid", "Gemma", "Hassan", "Ines",
        "Jamila", "Khalil", "Layla", "Marcus", "Nadia", "Omar", "Priya", "Qasim", "Rania",
        "Salim", "Tariq", "Uma", "Yasmin", "Zaid", "Sofia",
    ],
    family: &[
        "Al-Rashid", "Benali", "Costa", "Duarte", "El-Amin", "Ferrara", "Haddad", "Ibrahim",
        "Khalidi", "Mansour", "Qureshi", "Rahman", "Santos", "Vidal",
    ],
    place_heads: &[
        "Al", "Ben", "Casa", "Dar", "El", "Fort", "Jebel", "Kasr", "Mir", "Porto", "Ras", "Sidi",
        "Tal", "Umm",
    ],
    place_tails: &["mar", "abad", "pur", "nagar", "haven", "dun", "ara", "esh"],
};

const EAST: Culture = Culture {
    given: &[
        "Akiko", "Borin", "Chiyo", "Daisuke", "Emiko", "Fujio", "Genji", "Hana", "Ichiro",
        "Junko", "Kenji", "Lin", "Mei", "Noboru", "Orihime", "Rin", "Sakura", "Takeshi", "Wei",
        "Xiaoyu", "Yuki", "Zhen",
    ],
    family: &[
        "Tanaka", "Suzuki", "Watanabe", "Yamamoto", "Nakamura", "Kobayashi", "Li", "Wang",
        "Chen", "Zhang", "Liu", "Yang",
    ],
    place_heads: &[
        "Aka", "Ao", "Higashi", "Kita", "Minami", "Nishi", "Oka", "Sora", "Taka", "Umi", "Yama",
        "Hoshi",
    ],
    place_tails: &["mura", "machii", "hama", "yama", "gawa", "mori", "dani", "oka"],
};

const WEST: Culture = Culture {
    given: &[
        "Alaric", "Beatrice", "Cedric", "Delia", "Edmund", "Fiona", "Gareth", "Helena", "Ivor",
        "Jessamine", "Rowan", "Mabel", "Oswald", "Prudence", "Quentin", "Rosalind", "Stefan",
        "Theodora", "Ulric", "Vivienne", "Wilbur", "Yvonne", "Alban", "Mirabel",
    ],
    family: &[
        "Ashdown", "Blackwood", "Casterly", "Dunmore", "Elmsworth", "Fairwind", "Goldfield",
        "Hartley", "Ironmonger", "Kettleburn", "Longshanks", "Millbrook",
    ],
    place_heads: &[
        "Ash", "Black", "Castle", "Dun", "Elm", "Fair", "Gold", "Hart", "Iron", "Long",
        "Mill", "Oak", "Raven", "Stone",
    ],
    place_tails: &["ton", "bridge", "bury", "chester", "field", "gate", "hurst", "ley"],
};

fn culture(id: u8) -> &'static Culture {
    match id % 4 {
        0 => &NORTH,
        1 => &SOUTH,
        2 => &EAST,
        _ => &WEST,
    }
}

pub fn settlement_name(rng: &mut Rng, culture_id: u8) -> String {
    let c = culture(culture_id);
    let head = c.place_heads[(rng.next_range(c.place_heads.len() as u64)) as usize];
    let tail = c.place_tails[(rng.next_range(c.place_tails.len() as u64)) as usize];
    format!("{}{}", head, tail)
}

pub fn person_name(rng: &mut Rng, culture_id: u8) -> String {
    let c = culture(culture_id);
    let given = c.given[(rng.next_range(c.given.len() as u64)) as usize];
    let family = c.family[(rng.next_range(c.family.len() as u64)) as usize];
    format!("{} {}", given, family)
}

pub fn faction_name(rng: &mut Rng, culture_id: u8, index: u32) -> String {
    let c = culture(culture_id);
    let head = c.place_heads[(rng.next_range(c.place_heads.len() as u64)) as usize];
    let tail = c.place_tails[(rng.next_range(c.place_tails.len() as u64)) as usize];
    if index == 0 {
        format!("{} Dominion", head)
    } else {
        format!("{} {}", head, tail)
    }
}
