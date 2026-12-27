# GG

A living-world sandbox: a whole continent simulated as one deterministic
system — climate and layered locations, people with character, settlements,
fractions, trade, wars, plagues and a causal chronicle of everything that
happened. Playable in real time, and you can fast-forward through centuries
and watch the frontier fill up.

Built on **Rust + Bevy**. All simulation lives in the dependency-free
`gg-sim` crate; the Bevy binary is a thin presentation layer.

## Run

```bash
cargo run --release -p gg-app
```

Requires a stable Rust toolchain (`rustup`) and, on Linux, the usual Bevy
system libraries (see `.github/workflows/ci.yml`).

## Tests

```bash
cargo test -p gg-sim
```

Core tests assert determinism (same seed + commands => same world hash),
save/load transparency, multi-century development (population growth,
foundings, causal chronicle chains), climate drift changing biomes, and
command validation.

## Controls

| Input | Action |
|---|---|
| WASD / arrows / drag | pan camera |
| Mouse wheel | zoom |
| Click a location | inspect it; a settlement becomes the detailed cohort |
| Space | pause / play |
| F | fast play |
| `.` / `,` / `/` | +1 year / +10 years / +100 years (historical fast-forward) |
| 1–7 | build Granary, Farm, Mine, Dock, Wall, Market / deepen mine (selected own town) |
| 8 | found an expedition at the selected wilderness location |
| 9 | caravan 500 food from your capital to the selected town |
| C | centre camera on selection |
| H | toggle help |
| F5 / F9 | save / load `save.gg` |

## Layout

- `crates/sim` — deterministic core: calendar, counter-based RNG, world
  generation (value-noise continent, smooth climate fields), people
  (24 character traits, favourite foods, occupations, routines), layered
  locations (surface + up to 10 underground levels), settlements, factions,
  monthly economy, yearly demography/events, causal chronicle, commands,
  binary save format.
- `crates/app` — Bevy front-end: isometric tiles for the visible window,
  settlement markers, detailed-cohort person dots, HUD (date, inspector,
  chronicle, help).
- `docs/DESIGN.md` — the full design: pillars, formulas, time system,
  roadmap (adventurer/magic/god role packs, editor, LAN).

World defaults: 250×250 locations, 4 factions, ~140 frontier settlements.
Two time modes share one state: **Detailed** (10-minute ticks, routines for
the focused town's people) and **Historical** (bulk month/year steps used
for fast-forwarding centuries in well under a second per century).
