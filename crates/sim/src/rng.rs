//! Deterministic random number generation.
//!
//! The simulation must be reproducible: the same seed + the same command
//! stream in the same time mode must produce the same world hash on any
//! machine. Two tools are provided:
//!
//! * [`Rng`] — a sequential SplitMix64 stream, used during world generation
//!   where the iteration order is fixed by construction.
//! * [`hash_at`] — a counter-based hash of `(seed, a, b, channel)`. This is
//!   the workhorse of the runtime simulation: any roll is a pure function of
//!   stable ids and the tick/year it belongs to, never of iteration order,
//!   hash maps, threads or wall-clock time.

/// SplitMix64 finalizer: strong avalanche, cheap, platform independent.
pub fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Combine several integer keys into one well-mixed hash.
pub fn hash_keys(a: u64, b: u64, c: u64, d: u64) -> u64 {
    let mut h = splitmix64(a ^ 0xA076_1D64_78BD_642F);
    h = splitmix64(h.wrapping_add(b.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
    h = splitmix64(h.wrapping_add(c.wrapping_mul(0xBF58_476D_1CE4_E5B9)));
    h = splitmix64(h.wrapping_add(d.wrapping_mul(0x94D0_49BB_1331_11EB)));
    h
}

/// Counter-based roll: pure function of (seed, a, b, channel).
/// `channel` distinguishes independent roll families (death, weather, ...).
pub fn hash_at(seed: u64, a: u64, b: u64, channel: u64) -> u64 {
    hash_keys(seed, a, b, channel)
}

/// Sequential deterministic stream (world generation, name picking).
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Value in `0..n`. `n` must be > 0. Modulo bias is irrelevant for
    /// gameplay rolls and keeps the code branch-free and portable.
    pub fn next_range(&mut self, n: u64) -> u64 {
        debug_assert!(n > 0);
        self.next_u64() % n
    }

    /// Value in `lo..hi` (hi exclusive).
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next_range(hi - lo)
    }

    /// True with probability `permille / 1000`.
    pub fn chance_permille(&mut self, permille: u32) -> bool {
        (self.next_u64() % 1000) < (permille as u64)
    }
}

/// Roll a permille chance from a counter hash: `roll < permille` succeeds.
pub fn roll_permille(seed: u64, a: u64, b: u64, channel: u64, permille: u32) -> bool {
    (hash_at(seed, a, b, channel) % 1000) < permille as u64
}

/// Counter-based value in `0..n`.
pub fn hash_range(seed: u64, a: u64, b: u64, channel: u64, n: u64) -> u64 {
    debug_assert!(n > 0);
    hash_at(seed, a, b, channel) % n
}
