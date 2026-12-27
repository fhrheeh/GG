//! GG simulation core.
//!
//! Pure-Rust, dependency-free, deterministic world simulation:
//! procedural continent generation with smooth climate fields, layered
//! locations (surface + underground), individual people with character
//! traits and favourite foods, settlements, factions, a causal chronicle,
//! and a command interface shared by the player, AI and future LAN play.
//!
//! The Bevy application (`gg-app`) is only a presentation layer over this
//! crate; nothing here knows about rendering.

pub mod calendar;
pub mod gen;
pub mod model;
pub mod names;
pub mod rng;
pub mod save;
pub mod sim;

pub use gen::generate;
pub use model::World;
