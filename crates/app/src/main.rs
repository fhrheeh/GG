//! GG — Bevy presentation layer.
//!
//! All simulation lives in the `gg-sim` crate. This binary only:
//! * renders the continent as isometric location tiles (+ underground-depth
//!   markers, settlement markers, and dots for the detailed cohort),
//! * translates keyboard/mouse input into `gg_sim` commands and camera moves,
//! * shows date/inspector/chronicle HUD text derived from world state.
//!
//! Controls (also shown in the in-game help panel):
//! * WASD / arrows / drag — pan; mouse wheel — zoom
//! * Click a location — inspect it (and focus its detailed cohort)
//! * Space — pause/play; F — fast; `.` `,` `/` — +1y / +10y / +100y (historical)
//! * 1..7 on your selected town — Granary, Farm, Mine, Dock, Wall, Market,
//!   Deepen mine; 8 — found expedition at selected wilderness; 9 — caravan
//!   500 food from capital to selected town
//! * C — centre camera; H — help; F5 — save; F9 — load

use bevy::input::mouse::MouseWheel;
use bevy::prelude::*;
use bevy::window::WindowResolution;
use gg_sim::calendar::*;
use gg_sim::model::Command as SimCommand;
use gg_sim::model::*;
use gg_sim::{generate, World};

const SAVE_PATH: &str = "save.gg";
const TILE_HALF_W: f32 = 32.0;
const TILE_HALF_H: f32 = 16.0;
const DETAILED_DOT_CAP: usize = 1600;

// ---------------------------------------------------------------------------
// Resources & components
// ---------------------------------------------------------------------------
#[derive(Resource)]
struct Sim {
    world: World,
}

#[derive(Resource, Clone, Copy, PartialEq, Eq)]
enum SpeedMode {
    Paused,
    Normal,
    Fast,
}

impl SpeedMode {
    fn label(&self) -> &'static str {
        match self {
            SpeedMode::Paused => "Paused",
            SpeedMode::Normal => "Play x1h/s",
            SpeedMode::Fast => "Fast x6h/s",
        }
    }
    fn ticks_per_second(&self) -> f32 {
        match self {
            SpeedMode::Paused => 0.0,
            SpeedMode::Normal => 6.0,
            SpeedMode::Fast => 36.0,
        }
    }
}

#[derive(Resource)]
struct Cam {
    center: Vec2,
    scale: f32,
    last_build_center: Vec2,
    last_build_scale: f32,
    built_range: Option<(i32, i32, i32, i32, i32)>,
    built_biomes: u32,
    built_settlements: u32,
}

#[derive(Resource)]
struct View {
    selected_cell: Option<u32>,
    dots_for: u32,
    drag_start_cursor: Vec2,
    drag_start_cam: Vec2,
    dragging: bool,
    drag_moved: bool,
    speed: SpeedMode,
    status: String,
    help_visible: bool,
    last_top: String,
    last_info: String,
    last_chron: String,
    last_help: String,
}

#[derive(Resource, Default)]
struct Layer {
    tiles: Vec<Entity>,
    markers: Vec<Entity>,
    dots: Vec<Entity>,
}

#[derive(Resource)]
struct TileAssets {
    diamond: Handle<Mesh>,
    circle: Handle<Mesh>,
    biome_mats: Vec<Handle<ColorMaterial>>,
    faction_mats: Vec<Handle<ColorMaterial>>,
    occ_mats: Vec<Handle<ColorMaterial>>,
    white_mat: Handle<ColorMaterial>,
    dark_mat: Handle<ColorMaterial>,
}

#[derive(Component)]
struct PersonDot {
    pid: u32,
    pos: Vec2,
}

#[derive(Component)]
struct HudTop;
#[derive(Component)]
struct HudInfo;
#[derive(Component)]
struct HudChron;
#[derive(Component)]
struct HudHelp;

// ---------------------------------------------------------------------------
// Isometric helpers
// ---------------------------------------------------------------------------
fn iso_xy(x: i32, y: i32) -> Vec2 {
    Vec2::new(
        (x - y) as f32 * TILE_HALF_W,
        -(x + y) as f32 * TILE_HALF_H,
    )
}

fn elevation_lift(cell: &Cell) -> f32 {
    (cell.elevation_m as f32 / 90.0).clamp(-3.0, 26.0)
}

fn cell_world_pos(world: &World, idx: u32) -> Vec2 {
    let (x, y) = world.xy_of(idx);
    iso_xy(x as i32, y as i32) + Vec2::new(0.0, elevation_lift(&world.cells[idx as usize]))
}

fn world_to_cell(wx: f32, wy: f32, world: &World) -> Option<u32> {
    let a = wx / TILE_HALF_W;
    let b = -wy / TILE_HALF_H;
    let gx = ((a + b) / 2.0).round() as i32;
    let gy = ((b - a) / 2.0).round() as i32;
    if gx < 0 || gy < 0 || gx >= world.width as i32 || gy >= world.height as i32 {
        return None;
    }
    Some(gy as u32 * world.width + gx as u32)
}

/// (min_x, min_y, max_x, max_y, step) of cells to draw for this camera.
fn visible_range(cam: &Cam, win: Vec2, world: &World) -> (i32, i32, i32, i32, i32) {
    let hw = win.x * cam.scale / 2.0 + TILE_HALF_W * 2.0;
    let hh = win.y * cam.scale / 2.0 + TILE_HALF_H * 2.0;
    let mut min_gx = i32::MAX;
    let mut min_gy = i32::MAX;
    let mut max_gx = i32::MIN;
    let mut max_gy = i32::MIN;
    for &(sx, sy) in &[
        (cam.center.x - hw, cam.center.y - hh),
        (cam.center.x + hw, cam.center.y - hh),
        (cam.center.x - hw, cam.center.y + hh),
        (cam.center.x + hw, cam.center.y + hh),
    ] {
        let a = sx / TILE_HALF_W;
        let b = -sy / TILE_HALF_H;
        let gx = ((a + b) / 2.0).floor() as i32;
        let gy = ((b - a) / 2.0).floor() as i32;
        min_gx = min_gx.min(gx);
        min_gy = min_gy.min(gy);
        max_gx = max_gx.max(gx);
        max_gy = max_gy.max(gy);
    }
    min_gx = min_gx.max(0);
    min_gy = min_gy.max(0);
    max_gx = max_gx.min(world.width as i32 - 1);
    max_gy = max_gy.min(world.height as i32 - 1);
    let area = ((max_gx - min_gx + 1).max(0) * (max_gy - min_gy + 1).max(0)) as f32;
    let mut step = 1i32;
    while area / (step * step) as f32 > 3600.0 && step < 16 {
        step += 1;
    }
    (min_gx, min_gy, max_gx, max_gy, step)
}

fn cursor_world(cam: &Cam, cursor: Vec2, win: Vec2) -> Vec2 {
    Vec2::new(
        cam.center.x + (cursor.x - win.x / 2.0) * cam.scale,
        cam.center.y + (win.y / 2.0 - cursor.y) * cam.scale,
    )
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------
fn main() {
    let world = generate(0xC0FF_EE42, 250, 250, 140);
    let capital = world.factions[world.player_faction as usize].capital;
    let capital_cell = if capital != NONE_ID {
        world.settlements[capital as usize].cell
    } else {
        0
    };
    let start_center = if capital != NONE_ID {
        cell_world_pos(&world, capital_cell)
    } else {
        Vec2::ZERO
    };

    let mut app = App::new();
    app.add_plugins(
        DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "GG - living world".into(),
                resolution: WindowResolution::new(1280.0, 800.0),
                ..default()
            }),
            ..default()
        }),
    )
    .insert_resource(ClearColor(Color::srgb(0.05, 0.07, 0.10)))
    .insert_resource(Sim { world })
    .insert_resource(Cam {
        center: start_center,
        scale: 1.0,
        last_build_center: Vec2::new(f32::INFINITY, f32::INFINITY),
        last_build_scale: 0.0,
        built_range: None,
        built_biomes: u32::MAX,
        built_settlements: u32::MAX,
    })
    .insert_resource(View {
        selected_cell: if capital != NONE_ID {
            Some(capital_cell)
        } else {
            None
        },
        dots_for: NONE_ID,
        drag_start_cursor: Vec2::ZERO,
        drag_start_cam: Vec2::ZERO,
        dragging: false,
        drag_moved: false,
        speed: SpeedMode::Normal,
        status: String::new(),
        help_visible: true,
        last_top: String::new(),
        last_info: String::new(),
        last_chron: String::new(),
        last_help: String::new(),
    })
    .insert_resource(Layer::default())
    .add_systems(Startup, setup)
    .add_systems(
        Update,
        (
            input_system,
            time_system,
            tile_system,
            person_dot_system,
            hud_system,
        ),
    );
    app.run();
}

fn world_settlement_cell_placeholder() -> Option<u32> {
    None
}

fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<ColorMaterial>>,
) {
    commands.spawn(Camera2d);

    let mut biome_mats = Vec::new();
    for b in 0..BIOME_COUNT {
        let (r, g, bl) = biome_color(b);
        biome_mats.push(materials.add(Color::srgb(
            r as f32 / 255.0,
            g as f32 / 255.0,
            bl as f32 / 255.0,
        )));
    }
    let faction_colors = [
        Color::srgb(0.85, 0.35, 0.30),
        Color::srgb(0.30, 0.55, 0.90),
        Color::srgb(0.95, 0.75, 0.25),
        Color::srgb(0.55, 0.85, 0.45),
    ];
    let faction_mats = faction_colors
        .iter()
        .map(|&c| materials.add(c))
        .collect::<Vec<_>>();
    let occ_colors = [
        Color::srgb(0.7, 0.7, 0.7),   // child
        Color::srgb(0.55, 0.8, 0.35), // farmer
        Color::srgb(0.85, 0.6, 0.3),  // miner
        Color::srgb(0.4, 0.75, 0.9),  // fisher
        Color::srgb(0.6, 0.9, 0.55),  // hunter
        Color::srgb(0.95, 0.85, 0.4), // trader
        Color::srgb(0.9, 0.4, 0.4),   // guard
        Color::srgb(0.8, 0.65, 0.45), // builder
        Color::srgb(0.85, 0.7, 0.9),  // crafter
        Color::srgb(0.6, 0.7, 1.0),   // scholar
        Color::srgb(1.0, 0.95, 0.6),  // leader
    ];
    let occ_mats = occ_colors
        .iter()
        .map(|&c| materials.add(c))
        .collect::<Vec<_>>();

    commands.insert_resource(TileAssets {
        diamond: meshes.add(Rhombus::new(66.0, 34.0)),
        circle: meshes.add(Circle::new(1.0)),
        biome_mats,
        faction_mats,
        occ_mats,
        white_mat: materials.add(Color::WHITE),
        dark_mat: materials.add(Color::srgb(0.25, 0.18, 0.10)),
    });

    let font = |size: f32| TextFont {
        font_size: size,
        ..default()
    };
    let hud_node = |top: f32, left: f32| Node {
        position_type: PositionType::Absolute,
        top: Val::Px(top),
        left: Val::Px(left),
        ..default()
    };

    commands.spawn((
        Text::new(""),
        hud_node(10.0, 12.0),
        font(17.0),
        TextColor(Color::WHITE),
        HudTop,
    ));
    commands.spawn((
        Text::new(""),
        hud_node(52.0, 12.0),
        font(15.0),
        TextColor(Color::srgb(0.9, 0.95, 1.0)),
        HudInfo,
    ));
    commands.spawn((
        Text::new(""),
        Node {
            position_type: PositionType::Absolute,
            top: Val::Px(52.0),
            right: Val::Px(12.0),
            ..default()
        },
        font(13.0),
        TextColor(Color::srgb(0.85, 0.88, 0.8)),
        HudChron,
    ));
    commands.spawn((
        Text::new(""),
        Node {
            position_type: PositionType::Absolute,
            bottom: Val::Px(10.0),
            left: Val::Px(12.0),
            ..default()
        },
        font(13.0),
        TextColor(Color::srgb(1.0, 0.9, 0.6)),
        HudHelp,
    ));
}

// ---------------------------------------------------------------------------
// Input: camera, selection, hotkeys/commands
// ---------------------------------------------------------------------------
#[allow(clippy::too_many_arguments)]
fn input_system(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mut wheel: EventReader<MouseWheel>,
    windows: Query<&Window>,
    mut cam_q: Query<(&mut Transform, &mut Projection), With<Camera2d>>,
    mut sim: ResMut<Sim>,
    mut cam: ResMut<Cam>,
    mut view: ResMut<View>,
    time: Res<Time>,
    layer: ResMut<Layer>,
) {
    let dt = time.delta_secs();
    let mut win_size: Option<Vec2> = None;
    for w in &windows {
        win_size = Some(w.resolution.physical_size().as_vec2());
        break;
    }
    let Some(win) = win_size else { return };
    let cursor = windows.iter().next().and_then(|w| w.cursor_position());

    // --- keyboard pan -----------------------------------------------------
    let pan_delta = 620.0 * cam.scale * dt;
    if keys.pressed(KeyCode::KeyA) || keys.pressed(KeyCode::ArrowLeft) {
        cam.center.x -= pan_delta;
    }
    if keys.pressed(KeyCode::KeyD) || keys.pressed(KeyCode::ArrowRight) {
        cam.center.x += pan_delta;
    }
    if keys.pressed(KeyCode::KeyW) || keys.pressed(KeyCode::ArrowUp) {
        cam.center.y += pan_delta;
    }
    if keys.pressed(KeyCode::KeyS) || keys.pressed(KeyCode::ArrowDown) {
        cam.center.y -= pan_delta;
    }

    // --- wheel zoom ---------------------------------------------------------
    for ev in wheel.read() {
        let factor = if ev.y.abs() > 2.0 { 0.02 } else { 0.12 };
        cam.scale = (cam.scale * (1.0 - ev.y * factor)).clamp(0.16, 7.0);
    }
    if keys.just_pressed(KeyCode::Minus) {
        cam.scale = (cam.scale * 1.15).min(7.0);
    }
    if keys.just_pressed(KeyCode::Equal) {
        cam.scale = (cam.scale / 1.15).max(0.16);
    }

    // --- drag pan + click select -------------------------------------------
    if let Some(cur) = cursor {
        if mouse_buttons.just_pressed(MouseButton::Left) && !view.dragging {
            view.dragging = true;
            view.drag_moved = false;
            view.drag_start_cursor = cur;
            view.drag_start_cam = cam.center;
        }
        if view.dragging && mouse_buttons.pressed(MouseButton::Left) {
            let delta = cur - view.drag_start_cursor;
            if delta.length() > 6.0 {
                view.drag_moved = true;
                cam.center = Vec2::new(
                    view.drag_start_cam.x - delta.x * cam.scale,
                    view.drag_start_cam.y + delta.y * cam.scale,
                );
            }
        }
        if mouse_buttons.just_released(MouseButton::Left) && view.dragging {
            if !view.drag_moved {
                let wp = cursor_world(&cam, cur, win);
                if let Some(cell) = world_to_cell(wp.x, wp.y, &sim.world) {
                    view.selected_cell = Some(cell);
                    let sid = sim.world.cells[cell as usize].settlement;
                    if sid != NONE_ID {
                        sim.world.focus_settlement = sid;
                        view.status = format!(
                            "Inspecting {}",
                            sim.world.settlements[sid as usize].name
                        );
                    }
                }
            }
            view.dragging = false;
        }
    }

    // --- time controls -------------------------------------------------------
    if keys.just_pressed(KeyCode::Space) {
        view.speed = if view.speed == SpeedMode::Paused {
            SpeedMode::Normal
        } else {
            SpeedMode::Paused
        };
    }
    if keys.just_pressed(KeyCode::KeyF) {
        view.speed = if view.speed == SpeedMode::Fast {
            SpeedMode::Normal
        } else {
            SpeedMode::Fast
        };
    }
    if keys.just_pressed(KeyCode::Period) {
        sim.world.fast_forward_years(1);
        view.status = "Advanced 1 year (historical)".to_string();
    }
    if keys.just_pressed(KeyCode::Comma) {
        sim.world.fast_forward_years(10);
        view.status = "Advanced 10 years (historical)".to_string();
    }
    if keys.just_pressed(KeyCode::Slash) {
        sim.world.fast_forward_years(100);
        view.status = "Advanced 100 years (historical)".to_string();
    }
    if keys.just_pressed(KeyCode::KeyH) {
        view.help_visible = !view.help_visible;
    }
    if keys.just_pressed(KeyCode::KeyC) {
        let target = view
            .selected_cell
            .unwrap_or(sim.world.focus_settlement);
        let cell = if target <= sim.world.cells.len() as u32 && target != NONE_ID && view.selected_cell.is_some() {
            target
        } else {
            sim.world
                .settlements
                .get(sim.world.focus_settlement as usize)
                .map(|s| s.cell)
                .unwrap_or(0)
        };
        if (cell as usize) < sim.world.cells.len() {
            cam.center = cell_world_pos(&sim.world, cell);
        }
    }

    // --- quick commands on the selected settlement ---------------------------
    let selected_sid = view.selected_cell.and_then(|c| {
        let sid = sim.world.cells[c as usize].settlement;
        if sid != NONE_ID { Some(sid) } else { None }
    });
    let player_faction = sim.world.player_faction;
    let mut run = |kind: CommandKind, label: &str, sim: &mut Sim, view: &mut View| {
        let cmd = SimCommand {
            tick: sim.world.tick,
            seq: 0,
            faction: player_faction,
            kind,
        };
        match sim.world.apply_command(cmd) {
            Ok(_) => view.status = format!("OK: {}", label),
            Err(e) => view.status = format!("{}: {}", label, e),
        }
    };
    if let Some(sid) = selected_sid {
        if keys.just_pressed(KeyCode::Digit1) {
            run(CommandKind::Build { settlement: sid, building: BLD_GRANARY }, "Build Granary", &mut sim, &mut view);
        }
        if keys.just_pressed(KeyCode::Digit2) {
            run(CommandKind::Build { settlement: sid, building: BLD_FARM }, "Build Farm", &mut sim, &mut view);
        }
        if keys.just_pressed(KeyCode::Digit3) {
            run(CommandKind::Build { settlement: sid, building: BLD_MINE }, "Build Mine", &mut sim, &mut view);
        }
        if keys.just_pressed(KeyCode::Digit4) {
            run(CommandKind::Build { settlement: sid, building: BLD_DOCK }, "Build Dock", &mut sim, &mut view);
        }
        if keys.just_pressed(KeyCode::Digit5) {
            run(CommandKind::Build { settlement: sid, building: BLD_WALL }, "Build Wall", &mut sim, &mut view);
        }
        if keys.just_pressed(KeyCode::Digit6) {
            run(CommandKind::Build { settlement: sid, building: BLD_MARKET }, "Build Market", &mut sim, &mut view);
        }
        if keys.just_pressed(KeyCode::Digit7) {
            run(CommandKind::DeepenMine { settlement: sid }, "Deepen mine", &mut sim, &mut view);
        }
        if keys.just_pressed(KeyCode::Digit9) {
            let capital = sim.world.factions[player_faction as usize].capital;
            if capital != NONE_ID && capital != sid {
                run(
                    CommandKind::SendCaravan { from: capital, to: sid, food: 500 },
                    "Caravan 500 food",
                    &mut sim,
                    &mut view,
                );
            }
        }
    }
    if keys.just_pressed(KeyCode::Digit8) {
        if let Some(cell) = view.selected_cell {
            run(
                CommandKind::FoundExpedition { cell },
                "Found expedition",
                &mut sim,
                &mut view,
            );
        } else {
            view.status = "Found expedition: click a wilderness location first".to_string();
        }
    }

    // --- save / load ------------------------------------------------------------
    if keys.just_pressed(KeyCode::F5) {
        match std::fs::write(SAVE_PATH, sim.world.save_bytes()) {
            Ok(()) => view.status = format!("Saved to {}", SAVE_PATH),
            Err(e) => view.status = format!("Save failed: {}", e),
        }
    }
    if keys.just_pressed(KeyCode::F9) {
        match std::fs::read(SAVE_PATH) {
            Ok(bytes) => match World::load_bytes(&bytes) {
                Ok(w) => {
                    sim.world = w;
                    view.selected_cell = None;
                    view.dots_for = NONE_ID;
                    view.status = format!("Loaded {}", SAVE_PATH);
                }
                Err(e) => view.status = format!("Load failed: {}", e),
            },
            Err(e) => view.status = format!("Load failed: {}", e),
        }
    }

    // --- apply camera -------------------------------------------------------------
    for (mut transform, mut projection) in &mut cam_q {
        transform.translation.x = cam.center.x;
        transform.translation.y = cam.center.y;
        transform.translation.z = 999.0;
        if let Projection::Orthographic(ortho) = &mut *projection {
            ortho.scale = cam.scale;
        }
    }
    let _ = (commands, layer);
}

fn run_command(sim: &mut Sim, view: &mut View, faction: u32, kind: CommandKind, label: &str) {
    let cmd = SimCommand {
        tick: sim.world.tick,
        seq: 0,
        faction,
        kind,
    };
    match sim.world.apply_command(cmd) {
        Ok(_) => view.status = format!("OK: {}", label),
        Err(e) => view.status = format!("{}: {}", label, e),
    }
}

// ---------------------------------------------------------------------------
// Time advance (detailed mode ticks)
// ---------------------------------------------------------------------------
fn time_system(mut sim: ResMut<Sim>, view: Res<View>, time: Res<Time>) {
    let rate = view.speed.ticks_per_second();
    if rate <= 0.0 {
        return;
    }
    let budget = (time.delta_secs() * rate).floor() as u32;
    let steps = budget.min(400);
    for _ in 0..steps {
        sim.world.step_tick();
    }
}

// ---------------------------------------------------------------------------
// Tile & marker rendering (rebuilt when the visible window/versions change)
// ---------------------------------------------------------------------------
fn tile_system(
    mut commands: Commands,
    sim: Res<Sim>,
    mut cam: ResMut<Cam>,
    mut view: ResMut<View>,
    assets: Res<TileAssets>,
    mut layer: ResMut<Layer>,
    windows: Query<&Window>,
) {
    let mut win_size: Option<Vec2> = None;
    for w in &windows {
        win_size = Some(w.resolution.physical_size().as_vec2());
        break;
    }
    let Some(win) = win_size else { return };
    let world = &sim.world;
    let range = visible_range(&cam, win, world);
    let center_moved = cam.center.distance(cam.last_build_center);
    let scale_changed = (cam.scale / cam.last_build_scale.max(0.0001) - 1.0).abs() > 0.02;
    let versions_changed = cam.built_biomes != world.biomes_version
        || cam.built_settlements != world.settlements_version;
    if !versions_changed
        && cam.built_range == Some(range)
        && !scale_changed
        && center_moved <= 24.0 * cam.scale + 8.0
    {
        return;
    }

    // Despawn previous tiles/markers.
    for e in layer.tiles.drain(..) {
        commands.entity(e).despawn();
    }
    for e in layer.markers.drain(..) {
        commands.entity(e).despawn();
    }

    let (min_x, min_y, max_x, max_y, step) = range;
    let mut gy = min_y;
    while gy <= max_y {
        let mut gx = min_x;
        while gx <= max_x {
            let idx = gy as u32 * world.width + gx as u32;
            let cell = &world.cells[idx as usize];
            let pos = iso_xy(gx, gy) + Vec2::new(0.0, elevation_lift(cell));
            let z = (gx + gy) as f32 * 0.01;
            let mat = assets.biome_mats
                [cell.biome.min(BIOME_COUNT - 1) as usize]
                .clone();
            let e = commands
                .spawn((
                    Mesh2d(assets.diamond.clone()),
                    MeshMaterial2d(mat),
                    Transform::from_xyz(pos.x, pos.y, z),
                ))
                .id();
            layer.tiles.push(e);
            // Deep locations: small dark depth marker below the tile.
            if step == 1 && cell.depth_layers >= 4 && cell.biome != BIOME_OCEAN {
                let e = commands
                    .spawn((
                        Mesh2d(assets.circle.clone()),
                        MeshMaterial2d(assets.dark_mat.clone()),
                        Transform::from_xyz(pos.x, pos.y - 11.0, z + 0.05)
                            .with_scale(Vec3::new(2.2, 2.2, 1.0)),
                    ))
                    .id();
                layer.markers.push(e);
            }
            gx += step;
        }
        gy += step;
    }

    // Selected cell highlight (slightly larger diamond beneath the tile).
    if let Some(sel) = view.selected_cell {
        if (sel as usize) < world.cells.len() {
            let (sx, sy) = world.xy_of(sel);
            let pos = iso_xy(sx as i32, sy as i32)
                + Vec2::new(0.0, elevation_lift(&world.cells[sel as usize]) - 0.5);
            let e = commands
                .spawn((
                    Mesh2d(assets.diamond.clone()),
                    MeshMaterial2d(assets.white_mat.clone()),
                    Transform::from_xyz(pos.x, pos.y, (sx + sy) as f32 * 0.01 - 0.5)
                        .with_scale(Vec3::new(1.14, 1.14, 1.0)),
                ))
                .id();
            layer.markers.push(e);
        }
    }

    // Settlement markers.
    for s in &world.settlements {
        if !s.active {
            continue;
        }
        let pop = world.population_of(s.id);
        let pos = cell_world_pos(world, s.cell);
        let r = 4.5 + ((pop / 250) as f32).min(7.0);
        let mat = assets.faction_mats[(s.faction % 4) as usize].clone();
        let e = commands
            .spawn((
                Mesh2d(assets.circle.clone()),
                MeshMaterial2d(mat),
                Transform::from_xyz(pos.x, pos.y + 4.0, 30.0)
                    .with_scale(Vec3::new(r, r * 0.7, 1.0)),
            ))
            .id();
        layer.markers.push(e);
        if world.factions[s.faction as usize].capital == s.id {
            let e = commands
                .spawn((
                    Mesh2d(assets.circle.clone()),
                    MeshMaterial2d(assets.white_mat.clone()),
                    Transform::from_xyz(pos.x, pos.y + 4.0, 30.5)
                        .with_scale(Vec3::new(2.0, 1.4, 1.0)),
                ))
                .id();
            layer.markers.push(e);
        }
    }

    cam.built_range = Some(range);
    cam.built_biomes = world.biomes_version;
    cam.built_settlements = world.settlements_version;
    cam.last_build_center = cam.center;
    cam.last_build_scale = cam.scale;

    // Person dots (re)build when the detailed focus changes.
    let focus = world.focus_settlement;
    if view.dots_for != focus {
        for e in layer.dots.drain(..) {
            commands.entity(e).despawn();
        }
        view.dots_for = focus;
        if (focus as usize) < world.settlements.len() {
            let mut count = 0usize;
            for p in &world.persons {
                if count >= DETAILED_DOT_CAP {
                    break;
                }
                if p.alive && p.home == focus {
                    let pos = person_anchor(world, p);
                    let mat = assets.occ_mats[p.occupation as usize].clone();
                    let e = commands
                        .spawn((
                            Mesh2d(assets.circle.clone()),
                            MeshMaterial2d(mat),
                            Transform::from_xyz(pos.x, pos.y, 40.0)
                                .with_scale(Vec3::new(2.6, 2.6, 1.0)),
                            PersonDot { pid: p.id, pos },
                        ))
                        .id();
                    layer.dots.push(e);
                    count += 1;
                }
            }
        }
    }
}

fn anchor_offset(pid: u32, salt: u64, radius: f32) -> Vec2 {
    let h = gg_sim::rng::hash_at(0xA11C, pid as u64, salt, 77);
    let ang = (h % 628) as f32 / 100.0;
    let rr = radius * (0.3 + ((h >> 16) % 70) as f32 / 100.0);
    Vec2::new(ang.cos() * rr, ang.sin() * rr * 0.5)
}

fn person_anchor(world: &World, p: &Person) -> Vec2 {
    let s = &world.settlements[p.home as usize];
    let base = cell_world_pos(world, s.cell);
    let off = match p.activity {
        ACT_WORK => anchor_offset(p.id, 2, 26.0),
        ACT_EAT | ACT_SOCIAL => anchor_offset(p.id, 3, 16.0),
        _ => anchor_offset(p.id, 1, 12.0),
    };
    let mut pos = base + off;
    if p.layer > 0 {
        pos.y -= p.layer as f32 * 7.0;
    }
    pos
}

fn person_dot_system(
    sim: Res<Sim>,
    time: Res<Time>,
    mut dots: Query<(&mut Transform, &mut PersonDot)>,
) {
    let dt = time.delta_secs();
    let speed = 30.0 * dt.max(0.001);
    for (mut transform, mut dot) in &mut dots {
        let Some(p) = sim.world.persons.get(dot.pid as usize) else {
            continue;
        };
        if !p.alive || p.home as usize >= sim.world.settlements.len() {
            continue;
        }
        let target = person_anchor(&sim.world, p);
        let to = target - dot.pos;
        let dist = to.length();
        if dist > 0.01 {
            let step = speed.min(dist);
            dot.pos += to / dist * step;
        }
        transform.translation.x = dot.pos.x;
        transform.translation.y = dot.pos.y;
    }
}

// ---------------------------------------------------------------------------
// HUD text
// ---------------------------------------------------------------------------
fn hud_system(
    sim: Res<Sim>,
    view: Res<View>,
    // One query for all HUD labels (separate &mut Text queries with
    // different With<> markers would be rejected as conflicting accesses).
    mut texts: Query<(
        &mut Text,
        Option<&HudTop>,
        Option<&HudInfo>,
        Option<&HudChron>,
        Option<&HudHelp>,
    )>,
) {
    let w = &sim.world;
    let top_s = format!(
        "{} | {} | Year {} | pop {} | towns {} | Leadership lvl {} (xp {})",
        format_date(w.tick),
        view.speed.label(),
        w.year(),
        w.alive_count(),
        w.settlements.iter().filter(|s| s.active).count(),
        leadership_level(w.player_xp),
        w.player_xp
    );
    let info_s = inspector_text(w, view.selected_cell);
    let chron_s = chronicle_text(w);
    let help_s = if view.help_visible {
        let mut s = String::from(
            "WASD/arrows/drag pan | wheel zoom | click inspect | Space play/pause | F fast\n. +1y , +10y / +100y | C centre | H hide help | F5 save | F9 load\n1 Granary 2 Farm 3 Mine 4 Dock 5 Wall 6 Market 7 Deepen mine (selected own town)\n8 Found expedition at selected wilderness | 9 Caravan 500 food capital->selected",
        );
        if !view.status.is_empty() {
            s.push_str("\n");
            s.push_str(&view.status);
        }
        s
    } else if !view.status.is_empty() {
        view.status.clone()
    } else {
        String::new()
    };
    for (mut t, is_top, is_info, is_chron, _is_help) in &mut texts {
        let target: &str = if is_top.is_some() {
            &top_s
        } else if is_info.is_some() {
            &info_s
        } else if is_chron.is_some() {
            &chron_s
        } else {
            &help_s
        };
        if t.0 != target {
            t.0 = target.to_string();
        }
    }
}

fn inspector_text(w: &World, selected: Option<u32>) -> String {
    let Some(cell_idx) = selected else {
        return "Click a location to inspect it.\nThe dotted people are the focused town's detailed cohort.".to_string();
    };
    let cell = &w.cells[cell_idx as usize];
    let (cx, cy) = w.xy_of(cell_idx);
    let mut s = format!(
        "Location ({}, {}) - {} | {:.1}C moisture {} | fertility {} | layers {} | minerals {}",
        cx,
        cy,
        biome_name(cell.biome),
        cell.temperature_c as f32 / 100.0,
        cell.moisture,
        cell.fertility,
        cell.depth_layers,
        cell.mineral
    );
    if cell.depth_layers > 1 {
        let mut layers = String::new();
        for l in 1..cell.depth_layers {
            let m = layer_mineral(w.seed, cell_idx, l, cell.mineral);
            if l > 1 {
                layers.push_str(", ");
            }
            layers.push_str(&format!("L{}:{}", l, m));
        }
        s.push_str(&format!("\nUnderground minerals: {}", layers));
    }
    let sid = cell.settlement;
    if sid == NONE_ID {
        s.push_str("\nWilderness. Press 8 to found an expedition here (needs ')[your town within 12 cells.");
        return s;
    }
    let st = &w.settlements[sid as usize];
    let pop = w.population_of(sid);
    s.push_str(&format!(
        "\n{} ({}) pop {}/{}\nfood {} ({} days) goods {} morale {}\npolicy {} | buildings: {}",
        st.name,
        w.factions[st.faction as usize].name,
        pop,
        st.capacity,
        st.food,
        st.food_days(pop),
        st.goods,
        st.morale,
        policy_name(st.policy),
        building_list(st.buildings)
    ));
    if st.plague_until >= w.year() {
        s.push_str("\nPlague raging here.");
    }
    if !w.factions[st.faction as usize].wars.is_empty() {
        s.push_str("\nFaction at war.");
    }
    // Leader + a few notable residents with character and favourite food.
    let mut shown = 0;
    for p in &w.persons {
        if !p.alive || p.home != sid {
            continue;
        }
        if p.leader_of == sid || shown < 4 {
            shown += 1;
            let age = p.age_at(w.year());
            s.push_str(&format!(
                "\n{} {}, {} - {} - loves {}",
                p.name,
                age,
                occupation_name(p.occupation),
                trait_list(p.traits).join("/"),
                food_name(p.favorite_food)
            ));
            if shown >= 5 {
                break;
            }
        }
    }
    s
}

fn building_list(bits: u32) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for bit in [BLD_GRANARY, BLD_FARM, BLD_MINE, BLD_DOCK, BLD_WALL, BLD_MARKET] {
        if bits & bit != 0 {
            parts.push(building_name(bit));
        }
    }
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(", ")
    }
}

fn chronicle_text(w: &World) -> String {
    let mut lines: Vec<String> = Vec::new();
    let start = w.chronicle.len().saturating_sub(9);
    for r in w.chronicle[start..].iter().rev() {
        lines.push(format_record(w, r));
    }
    if lines.is_empty() {
        "Chronicle is empty.".to_string()
    } else {
        lines.join("\n")
    }
}

fn settlement_label(w: &World, sid: u32) -> String {
    w.settlements
        .get(sid as usize)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| format!("#{}", sid))
}

fn faction_label(w: &World, fid: u32) -> String {
    w.factions
        .get(fid as usize)
        .map(|f| f.name.clone())
        .unwrap_or_else(|| format!("#{}", fid))
}

fn format_record(w: &World, r: &ChronicleRecord) -> String {
    let date = format_date(r.tick);
    let body = match r.kind {
        REC_FOUNDED => format!("{} founded (pop {})", settlement_label(w, r.a), r.x),
        REC_EXPEDITION => format!(
            "Expedition {} -> {} ({} settlers)",
            settlement_label(w, r.a),
            settlement_label(w, r.b),
            r.x
        ),
        REC_FAMINE => format!("Famine in {} ({} dead)", settlement_label(w, r.a), r.x),
        REC_MIGRATION => format!(
            "{} migrants {} -> {}",
            r.x,
            settlement_label(w, r.a),
            settlement_label(w, r.b)
        ),
        REC_TRADE => format!(
            "Caravan {} -> {} ({} food)",
            settlement_label(w, r.a),
            settlement_label(w, r.b),
            r.x
        ),
        REC_RAID => format!(
            "Raid on {} by {} ({} dead, {} plunder)",
            settlement_label(w, r.b),
            settlement_label(w, r.a),
            r.x,
            r.y
        ),
        REC_BATTLE => format!(
            "Battle at {} ({} dead, {} plunder)",
            settlement_label(w, r.b),
            r.x,
            r.y
        ),
        REC_WAR => format!("War: {} vs {}", faction_label(w, r.a), faction_label(w, r.b)),
        REC_BORDER => format!(
            "Border incident: {} vs {} (severity {})",
            faction_label(w, r.a),
            faction_label(w, r.b),
            r.x
        ),
        REC_PEACE => format!("Peace: {} - {}", faction_label(w, r.a), faction_label(w, r.b)),
        REC_PLAGUE_START => {
            if r.b != NONE_ID {
                format!(
                    "Plague in {} spread from {} ({}y)",
                    settlement_label(w, r.a),
                    settlement_label(w, r.b),
                    r.x
                )
            } else {
                format!("Plague in {} ({}y)", settlement_label(w, r.a), r.x)
            }
        }
        REC_PLAGUE_END => format!("Plague ended in {}", settlement_label(w, r.a)),
        REC_MINE_EXHAUSTED => format!("Mine exhausted in {} (layer {})", settlement_label(w, r.a), r.y),
        REC_LEADER_DIED => {
            let name = w
                .persons
                .get(r.b as usize)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("#{}", r.b));
            format!("{} of {} died aged {}", name, settlement_label(w, r.a), r.x)
        }
        REC_ABANDONED => format!("{} abandoned", settlement_label(w, r.a)),
        REC_CLIMATE => format!("Climate shift: {} locations changed biome", r.x),
        REC_COMMAND => match r.x {
            1 => format!("Built {} in {}", building_name(r.y as u32), settlement_label(w, r.a)),
            2 => format!("Policy {} in {}", policy_name(r.y as u8), settlement_label(w, r.a)),
            3 => format!("Caravan {} -> {} ({} food)", settlement_label(w, r.a), settlement_label(w, r.b), r.y),
            4 => format!("Expedition ordered to location #{}", r.b),
            5 => format!("War ordered against {}", faction_label(w, r.b)),
            6 => format!("Peace ordered with {}", faction_label(w, r.b)),
            7 => format!("Mine deepened in {} (layer {})", settlement_label(w, r.a), r.y),
            _ => "Command executed".to_string(),
        },
        _ => format!("#{} {}", r.a, record_kind_name(r.kind)),
    };
    if r.caused_by != NONE_ID {
        format!("{} {}  [after #{}]", date, body, r.caused_by)
    } else {
        format!("{} {}", date, body)
    }
}

