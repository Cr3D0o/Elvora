//! Deterministic simulation for Elvora: Open Road.
//!
//! Everything in this module is pure Rust and independent of the windowing
//! layer, which lets the headless mode and unit tests drive the exact same game
//! logic as the playable window.

use std::f32::consts::{PI, TAU};

pub const WORLD_TILES: i32 = 58;
pub const GRID: i32 = 8; // road-centre indices 0..=7
pub const BLOCKS: i32 = 7; // city blocks 0..=6 per axis
pub const TILE: f32 = 48.0;
pub const WORLD_SIZE: f32 = WORLD_TILES as f32 * TILE;
pub const BEACON_COUNT: usize = 12;
pub const FIXED_DT: f32 = 1.0 / 60.0;

const MAX_FORWARD_SPEED: f32 = 340.0;
const MAX_REVERSE_SPEED: f32 = 135.0;
const ENGINE_ACCEL: f32 = 440.0;
const BRAKE_ACCEL: f32 = 760.0;
const CAR_RADIUS: f32 = 10.0;
const CAR_LENGTH: f32 = 38.0;
const CAR_WIDTH: f32 = 20.0;
const BEACON_RADIUS: f32 = 31.0;

/// A small 2D vector used for world positions and velocities. World units are
/// pixels at 1x; the viewport is normally 960x540.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }

    pub fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }

    pub fn scale(self, factor: f32) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }

    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y
    }

    pub fn length_squared(self) -> f32 {
        self.dot(self)
    }

    pub fn length(self) -> f32 {
        self.length_squared().sqrt()
    }

    pub fn distance(self, other: Self) -> f32 {
        self.sub(other).length()
    }
}

/// An axis-aligned rectangle in world coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn inset(self, amount: f32) -> Self {
        Self::new(
            self.x + amount,
            self.y + amount,
            (self.w - amount * 2.0).max(0.0),
            (self.h - amount * 2.0).max(0.0),
        )
    }

    pub fn center(self) -> Vec2 {
        Vec2::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    /// True when a circle and this rectangle overlap. Used by the car
    /// collision pass and exposed for focused tests.
    pub fn overlaps_circle(self, center: Vec2, radius: f32) -> bool {
        let closest_x = center.x.clamp(self.x, self.x + self.w);
        let closest_y = center.y.clamp(self.y, self.y + self.h);
        let dx = center.x - closest_x;
        let dy = center.y - closest_y;
        dx * dx + dy * dy < radius * radius
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    pub throttle: f32,
    pub steer: f32,
    pub handbrake: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    City,
    Park,
    Lot,
    Plaza,
}

#[derive(Clone, Debug)]
pub struct Building {
    pub rect: Rect,
    pub palette: u8,
    pub floors: u8,
    pub roof_kind: u8,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub bx: i32,
    pub by: i32,
    pub rect: Rect,
    pub kind: BlockKind,
    pub buildings: Vec<Building>,
    pub pond: Option<Rect>,
}

#[derive(Clone, Debug)]
pub struct Tree {
    pub pos: Vec2,
    pub radius: f32,
    pub tint: u8,
}

#[derive(Clone, Debug)]
pub struct ParkedCar {
    pub pos: Vec2,
    pub angle: f32,
    pub color: u8,
}

#[derive(Clone, Debug)]
pub struct Beacon {
    pub pos: Vec2,
    pub collected: bool,
}

#[derive(Clone, Debug)]
pub struct Particle {
    pub pos: Vec2,
    pub vel: Vec2,
    pub life: f32,
    pub max_life: f32,
    pub color: u8,
    pub size: f32,
}

#[derive(Clone, Debug)]
pub struct Car {
    pub pos: Vec2,
    pub vel: Vec2,
    pub heading: f32,
    pub radius: f32,
}

/// The generated city. It is deterministic for a seed and is never mutated
/// during play (only beacons and particles live in [`Game`]).
#[derive(Clone, Debug)]
pub struct City {
    pub seed: u64,
    pub blocks: Vec<Block>,
    pub solids: Vec<Rect>,
    pub trees: Vec<Tree>,
    pub parked: Vec<ParkedCar>,
}

/// The complete game state. Every field needed for determinism lives here.
#[derive(Clone, Debug)]
pub struct Game {
    pub seed: u64,
    pub city: City,
    pub car: Car,
    pub beacons: Vec<Beacon>,
    pub particles: Vec<Particle>,
    pub score: u32,
    pub collected: u32,
    pub ticks: u64,
    pub run_ticks: u64,
    pub complete: bool,
    pub camera: Vec2,
    pub view_w: f32,
    pub view_h: f32,
}

/// SplitMix64, a small deterministic generator used for city generation and
/// particle bursts. No external RNG crate is needed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f32(&mut self) -> f32 {
        // Use the top 24 bits for an exact float in [0, 1).
        ((self.next_u64() >> 40) as u32 as f32) / (1u32 << 24) as f32
    }

    fn range_f32(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.next_f32()
    }

    fn range_i32(&mut self, low: i32, high_inclusive: i32) -> i32 {
        if high_inclusive <= low {
            return low;
        }
        let span = (high_inclusive - low + 1) as u64;
        low + (self.next_u64() % span) as i32
    }

    fn chance(&mut self, probability: f32) -> bool {
        self.next_f32() < probability
    }

    fn shuffle<T>(&mut self, values: &mut [T]) {
        if values.len() < 2 {
            return;
        }
        for i in (1..values.len()).rev() {
            let j = (self.next_u64() % (i as u64 + 1)) as usize;
            values.swap(i, j);
        }
    }
}

/// World coordinate of a road centre line for grid index 0..=7.
pub fn grid_coord(index: i32) -> f32 {
    let index = index.clamp(0, GRID - 1);
    (index * 8 + 1) as f32 * TILE
}

/// True when a world point lies on one of the city's roads (used by tests and
/// the minimap; the car is not hard-limited to roads, only to buildings).
pub fn is_road_world(x: f32, y: f32) -> bool {
    if x < 0.0 || y < 0.0 || x >= WORLD_SIZE || y >= WORLD_SIZE {
        return false;
    }
    let tx = (x / TILE).floor() as i32;
    let ty = (y / TILE).floor() as i32;
    tx.rem_euclid(8) <= 1 || ty.rem_euclid(8) <= 1
}

fn block_rect(bx: i32, by: i32) -> Rect {
    Rect::new(
        (bx * 8 + 2) as f32 * TILE,
        (by * 8 + 2) as f32 * TILE,
        6.0 * TILE,
        6.0 * TILE,
    )
}

fn build_city(seed: u64) -> (City, Vec<Beacon>) {
    let mut rng = Rng::new(seed);
    let mut city = City {
        seed,
        blocks: Vec::with_capacity((BLOCKS * BLOCKS) as usize),
        solids: Vec::new(),
        trees: Vec::new(),
        parked: Vec::new(),
    };

    for by in 0..BLOCKS {
        for bx in 0..BLOCKS {
            let rect = block_rect(bx, by);
            let kind = match (bx, by) {
                // A park with a pond sits in the opening camera view, with a
                // city block and a plaza opposite it.
                (3, 2) => BlockKind::Park,
                (2, 3) => BlockKind::Plaza,
                (3, 3) => BlockKind::City,
                (2, 2) => BlockKind::Lot,
                _ => {
                    let roll = rng.next_f32();
                    if roll < 0.17 {
                        BlockKind::Park
                    } else if roll < 0.31 {
                        BlockKind::Lot
                    } else if roll < 0.40 {
                        BlockKind::Plaza
                    } else {
                        BlockKind::City
                    }
                }
            };

            let mut block = Block {
                bx,
                by,
                rect,
                kind,
                buildings: Vec::new(),
                pond: None,
            };
            let inner = rect.inset(14.0);

            match kind {
                BlockKind::City => {
                    generate_buildings(&mut rng, inner, &mut block, &mut city.solids);
                    // A couple of sidewalk trees soften the concrete edge.
                    for _ in 0..rng.range_i32(1, 3) {
                        let corner = rng.range_i32(0, 3);
                        let pos = match corner {
                            0 => Vec2::new(rect.x + 7.0, rect.y + 7.0),
                            1 => Vec2::new(rect.x + rect.w - 7.0, rect.y + 7.0),
                            2 => Vec2::new(rect.x + 7.0, rect.y + rect.h - 7.0),
                            _ => Vec2::new(rect.x + rect.w - 7.0, rect.y + rect.h - 7.0),
                        };
                        city.trees.push(Tree {
                            pos,
                            radius: rng.range_f32(9.0, 13.0),
                            tint: (rng.next_u64() % 4) as u8,
                        });
                    }
                }
                BlockKind::Park => {
                    let pond = if rng.chance(0.85) {
                        Some(Rect::new(
                            inner.x + inner.w * rng.range_f32(0.50, 0.62),
                            inner.y + inner.h * rng.range_f32(0.18, 0.34),
                            inner.w * rng.range_f32(0.28, 0.36),
                            inner.h * rng.range_f32(0.26, 0.34),
                        ))
                    } else {
                        None
                    };
                    block.pond = pond;
                    let target_trees = if pond.is_some() { 11 } else { 15 };
                    let mut placed = 0usize;
                    let mut attempts = 0usize;
                    while placed < target_trees && attempts < 160 {
                        attempts += 1;
                        let pos = Vec2::new(
                            rng.range_f32(inner.x + 14.0, inner.x + inner.w - 14.0),
                            rng.range_f32(inner.y + 14.0, inner.y + inner.h - 14.0),
                        );
                        let center = rect.center();
                        let on_path =
                            (pos.x - center.x).abs() < 19.0 || (pos.y - center.y).abs() < 19.0;
                        if on_path {
                            continue;
                        }
                        if let Some(pond) = pond {
                            if pond.inset(-10.0).overlaps_circle(pos, 6.0) {
                                continue;
                            }
                        }
                        let too_close = city
                            .trees
                            .iter()
                            .rev()
                            .take(12)
                            .any(|tree| tree.pos.distance(pos) < 22.0);
                        if too_close {
                            continue;
                        }
                        city.trees.push(Tree {
                            pos,
                            radius: rng.range_f32(12.0, 19.0),
                            tint: (rng.next_u64() % 4) as u8,
                        });
                        placed += 1;
                    }
                    // A few lamps or benches at the park corners read as detail.
                    for corner in [
                        Vec2::new(rect.x + 8.0, rect.y + 8.0),
                        Vec2::new(rect.x + rect.w - 8.0, rect.y + rect.h - 8.0),
                    ] {
                        city.trees.push(Tree {
                            pos: corner,
                            radius: 8.0,
                            tint: 3,
                        });
                    }
                }
                BlockKind::Lot => {
                    let rows = 2;
                    let cols = 4;
                    let cell_w = inner.w / cols as f32;
                    let cell_h = inner.h / rows as f32;
                    for row in 0..rows {
                        for col in 0..cols {
                            if rng.chance(0.62) {
                                let pos = Vec2::new(
                                    inner.x + (col as f32 + 0.5) * cell_w,
                                    inner.y + (row as f32 + 0.55) * cell_h,
                                );
                                city.parked.push(ParkedCar {
                                    pos,
                                    angle: if rng.chance(0.5) { PI * 0.5 } else { -PI * 0.5 },
                                    color: (rng.next_u64() % 6) as u8,
                                });
                            }
                        }
                    }
                }
                BlockKind::Plaza => {
                    for corner in [
                        Vec2::new(inner.x + 16.0, inner.y + 16.0),
                        Vec2::new(inner.x + inner.w - 16.0, inner.y + 16.0),
                        Vec2::new(inner.x + 16.0, inner.y + inner.h - 16.0),
                        Vec2::new(inner.x + inner.w - 16.0, inner.y + inner.h - 16.0),
                    ] {
                        city.trees.push(Tree {
                            pos: corner,
                            radius: rng.range_f32(11.0, 15.0),
                            tint: (rng.next_u64() % 4) as u8,
                        });
                    }
                }
            }
            city.blocks.push(block);
        }
    }

    // A few curbside cars on the long road stretches make the streets feel
    // lived in. They are decorative and do not collide with the player.
    let mut placed_curb = 0usize;
    for j in 0..GRID {
        for b in 0..BLOCKS {
            if rng.chance(0.17) && placed_curb < 14 {
                let x = (b * 8 + 5) as f32 * TILE;
                let y = grid_coord(j) + if rng.chance(0.5) { 34.0 } else { -34.0 };
                if Vec2::new(x, y).distance(Vec2::new(grid_coord(3), grid_coord(3))) > 140.0 {
                    city.parked.push(ParkedCar {
                        pos: Vec2::new(x, y),
                        angle: if rng.chance(0.5) { 0.0 } else { PI },
                        color: (rng.next_u64() % 6) as u8,
                    });
                    placed_curb += 1;
                }
            }
        }
    }
    for i in 0..GRID {
        for b in 0..BLOCKS {
            if rng.chance(0.13) && placed_curb < 24 {
                let y = (b * 8 + 5) as f32 * TILE;
                let x = grid_coord(i) + if rng.chance(0.5) { 34.0 } else { -34.0 };
                if Vec2::new(x, y).distance(Vec2::new(grid_coord(3), grid_coord(3))) > 140.0 {
                    city.parked.push(ParkedCar {
                        pos: Vec2::new(x, y),
                        angle: if rng.chance(0.5) { PI * 0.5 } else { -PI * 0.5 },
                        color: (rng.next_u64() % 6) as u8,
                    });
                    placed_curb += 1;
                }
            }
        }
    }

    // Beacons: the first one sits one block east of the start so the opening
    // view always shows a glowing objective. The rest are shuffled grid
    // intersections, which keeps every route drivable.
    let mut beacons = Vec::with_capacity(BEACON_COUNT);
    let first = Vec2::new(grid_coord(4), grid_coord(3));
    beacons.push(Beacon {
        pos: first,
        collected: false,
    });
    let mut candidates: Vec<(i32, i32)> = Vec::new();
    for gy in 0..GRID {
        for gx in 0..GRID {
            if (gx, gy) == (3, 3) || (gx, gy) == (4, 3) {
                continue;
            }
            candidates.push((gx, gy));
        }
    }
    // Keep beacons distributed around the map: walk shuffled candidates and
    // reject duplicates that are too close to an earlier pick.
    let mut rng_beacons = Rng::new(seed ^ 0xA5A5_5A5A_F0F0_0F0F);
    rng_beacons.shuffle(&mut candidates);
    let mut picked: Vec<(i32, i32)> = vec![(3, 3), (4, 3)];
    let mut cursor = 0usize;
    let mut minimum_separation = 2;
    while beacons.len() < BEACON_COUNT && cursor < candidates.len() {
        let (gx, gy) = candidates[cursor];
        cursor += 1;
        let far_enough = picked
            .iter()
            .all(|&(px, py)| (px - gx).abs().max((py - gy).abs()) >= minimum_separation);
        if !far_enough {
            continue;
        }
        picked.push((gx, gy));
        beacons.push(Beacon {
            pos: Vec2::new(grid_coord(gx), grid_coord(gy)),
            collected: false,
        });
        if cursor == candidates.len() && beacons.len() < BEACON_COUNT && minimum_separation > 1 {
            minimum_separation = 1;
            cursor = 0;
            rng_beacons.shuffle(&mut candidates);
        }
    }
    // On a pathological seed (never happens for the sizes above), fill up.
    while beacons.len() < BEACON_COUNT {
        let (gx, gy) = candidates[(beacons.len() * 7) % candidates.len()];
        beacons.push(Beacon {
            pos: Vec2::new(grid_coord(gx), grid_coord(gy)),
            collected: false,
        });
    }

    (city, beacons)
}

fn generate_buildings(rng: &mut Rng, inner: Rect, block: &mut Block, solids: &mut Vec<Rect>) {
    let mut push = |rng: &mut Rng, rect: Rect| {
        if rect.w < 24.0 || rect.h < 24.0 {
            return;
        }
        block.buildings.push(Building {
            rect,
            palette: (rng.next_u64() % 6) as u8,
            floors: rng.range_i32(2, 7) as u8,
            roof_kind: (rng.next_u64() % 5) as u8,
        });
        solids.push(rect);
    };

    if rng.chance(0.22) {
        let inset = rng.range_f32(2.0, 12.0);
        push(rng, inner.inset(inset));
        return;
    }

    let gap = 9.0;
    let cell_w = (inner.w - gap) * 0.5;
    let cell_h = (inner.h - gap) * 0.5;
    let mut any = false;
    for row in 0..2 {
        for col in 0..2 {
            if !rng.chance(0.86) {
                continue;
            }
            any = true;
            let inset = rng.range_f32(0.0, 8.0);
            let cell = Rect::new(
                inner.x + col as f32 * (cell_w + gap),
                inner.y + row as f32 * (cell_h + gap),
                cell_w,
                cell_h,
            );
            let rect = cell.inset(inset);
            push(rng, rect);
        }
    }
    if !any {
        let rect = inner.inset(rng.range_f32(6.0, 16.0));
        push(rng, rect);
    }
}

fn wrap_angle(angle: f32) -> f32 {
    let mut value = angle;
    while value > PI {
        value -= TAU;
    }
    while value < -PI {
        value += TAU;
    }
    value
}

impl Game {
    pub fn new(seed: u64, view_w: f32, view_h: f32) -> Self {
        let (city, beacons) = build_city(seed);
        let view_w = view_w.max(160.0);
        let view_h = view_h.max(90.0);
        let start = Vec2::new(grid_coord(3), grid_coord(3));
        let car = Car {
            pos: start,
            vel: Vec2::default(),
            heading: 0.0,
            radius: CAR_RADIUS,
        };
        let camera = camera_base(start, view_w, view_h);
        Self {
            seed,
            city,
            car,
            beacons,
            particles: Vec::new(),
            score: 0,
            collected: 0,
            ticks: 0,
            run_ticks: 0,
            complete: false,
            camera,
            view_w,
            view_h,
        }
    }

    pub fn restart(&mut self) {
        let start = Vec2::new(grid_coord(3), grid_coord(3));
        self.car.pos = start;
        self.car.vel = Vec2::default();
        self.car.heading = 0.0;
        for beacon in &mut self.beacons {
            beacon.collected = false;
        }
        self.particles.clear();
        self.score = 0;
        self.collected = 0;
        self.ticks = 0;
        self.run_ticks = 0;
        self.complete = false;
        self.camera = camera_base(start, self.view_w, self.view_h);
    }

    /// Index of the nearest uncollected beacon, breaking ties by list order.
    pub fn target_index(&self) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (index, beacon) in self.beacons.iter().enumerate() {
            if beacon.collected {
                continue;
            }
            let distance = self.car.pos.distance(beacon.pos);
            if best.map_or(true, |(_, current)| distance < current) {
                best = Some((index, distance));
            }
        }
        best.map(|(index, _)| index)
    }

    pub fn target(&self) -> Option<&Beacon> {
        self.target_index().map(|index| &self.beacons[index])
    }

    pub fn speed(&self) -> f32 {
        let (sin, cos) = self.car.heading.sin_cos();
        self.car.vel.x * cos + self.car.vel.y * sin
    }

    pub fn elapsed_seconds(&self) -> f32 {
        self.run_ticks as f32 * FIXED_DT
    }

    /// Advances the simulation by one fixed 1/60 s step.
    pub fn step(&mut self, input: Input) {
        self.ticks = self.ticks.wrapping_add(1);
        if !self.complete {
            self.run_ticks = self.run_ticks.wrapping_add(1);
            self.update_car(input);
            self.update_beacons();
        } else {
            // Coast to a stop behind the completion panel.
            self.update_car(Input {
                throttle: 0.0,
                steer: 0.0,
                handbrake: true,
            });
        }
        self.update_particles();
        let target = camera_base(self.car.pos, self.view_w, self.view_h);
        let blend = 1.0 - (-7.0 * FIXED_DT).exp();
        self.camera = Vec2::new(
            self.camera.x + (target.x - self.camera.x) * blend,
            self.camera.y + (target.y - self.camera.y) * blend,
        );
    }

    fn update_car(&mut self, input: Input) {
        let throttle = input.throttle.clamp(-1.0, 1.0);
        let steer = input.steer.clamp(-1.0, 1.0);
        let (sin, cos) = self.car.heading.sin_cos();
        let forward = Vec2::new(cos, sin);
        let right = Vec2::new(-sin, cos);
        let mut forward_speed = self.car.vel.dot(forward);
        let mut lateral_speed = self.car.vel.dot(right);

        if throttle > 0.0 {
            forward_speed += ENGINE_ACCEL * throttle * FIXED_DT;
        } else if throttle < 0.0 {
            let braking = if forward_speed > 0.0 {
                BRAKE_ACCEL
            } else {
                ENGINE_ACCEL * 0.62
            };
            forward_speed += braking * throttle * FIXED_DT;
        }
        if forward_speed > MAX_FORWARD_SPEED {
            forward_speed = MAX_FORWARD_SPEED;
        }
        if forward_speed < -MAX_REVERSE_SPEED {
            forward_speed = -MAX_REVERSE_SPEED;
        }

        let rolling = if throttle.abs() < 0.05 { 2.8 } else { 0.65 };
        forward_speed *= (-rolling * FIXED_DT).exp();
        if input.handbrake {
            forward_speed *= (-5.5 * FIXED_DT).exp();
        }

        let speed_factor = (forward_speed.abs() / 105.0).clamp(0.0, 1.0);
        let reverse_sign = if forward_speed < -4.0 { -1.0 } else { 1.0 };
        let turn_rate = if input.handbrake { 4.1 } else { 2.9 };
        self.car.heading = wrap_angle(
            self.car.heading + steer * turn_rate * speed_factor * reverse_sign * FIXED_DT,
        );

        let (sin, cos) = self.car.heading.sin_cos();
        let forward = Vec2::new(cos, sin);
        let right = Vec2::new(-sin, cos);
        let grip = if input.handbrake { 1.7 } else { 9.5 };
        lateral_speed *= (-grip * FIXED_DT).exp();
        self.car.vel = forward.scale(forward_speed).add(right.scale(lateral_speed));

        let old_pos = self.car.pos;
        let proposed = old_pos.add(self.car.vel.scale(FIXED_DT));
        if self.can_occupy(proposed) {
            self.car.pos = proposed;
            return;
        }
        let try_x = Vec2::new(proposed.x, old_pos.y);
        let try_y = Vec2::new(old_pos.x, proposed.y);
        let x_ok = self.can_occupy(try_x);
        let y_ok = self.can_occupy(try_y);
        if x_ok {
            self.car.pos = try_x;
            self.car.vel.y = 0.0;
        } else if y_ok {
            self.car.pos = try_y;
            self.car.vel.x = 0.0;
        } else {
            self.car.vel = self.car.vel.scale(0.04);
        }
    }

    fn can_occupy(&self, pos: Vec2) -> bool {
        if pos.x < self.car.radius + 4.0
            || pos.y < self.car.radius + 4.0
            || pos.x > WORLD_SIZE - self.car.radius - 4.0
            || pos.y > WORLD_SIZE - self.car.radius - 4.0
        {
            return false;
        }
        !self
            .city
            .solids
            .iter()
            .any(|rect| rect.overlaps_circle(pos, self.car.radius))
    }

    fn update_beacons(&mut self) {
        let car_pos = self.car.pos;
        let mut collected_any: Option<(usize, Vec2)> = None;
        for (index, beacon) in self.beacons.iter().enumerate() {
            if !beacon.collected && car_pos.distance(beacon.pos) <= BEACON_RADIUS {
                collected_any = Some((index, beacon.pos));
                break;
            }
        }
        if let Some((index, pos)) = collected_any {
            self.beacons[index].collected = true;
            self.collected += 1;
            self.score += 100;
            self.spawn_burst(pos, index, 18);
            if self.collected as usize >= BEACON_COUNT {
                self.complete = true;
                self.score += 250;
                self.spawn_burst(self.car.pos, 77, 28);
            }
        }
    }

    fn spawn_burst(&mut self, at: Vec2, salt: usize, count: usize) {
        let mut rng = Rng::new(
            self.seed
                ^ (self.ticks.wrapping_mul(0x9E37_79B9))
                ^ ((salt as u64) << 32)
                ^ 0xD1B5_4A32_D192_ED03,
        );
        for index in 0..count {
            let angle = (index as f32 / count as f32) * TAU + rng.range_f32(-0.25, 0.25);
            let speed = rng.range_f32(55.0, 195.0);
            let life = rng.range_f32(0.45, 0.95);
            self.particles.push(Particle {
                pos: at,
                vel: Vec2::new(angle.cos() * speed, angle.sin() * speed),
                life,
                max_life: life,
                color: (rng.next_u64() % 3) as u8,
                size: rng.range_f32(2.0, 4.5),
            });
        }
    }

    fn update_particles(&mut self) {
        for particle in &mut self.particles {
            particle.pos = particle.pos.add(particle.vel.scale(FIXED_DT));
            particle.vel = particle.vel.scale((-2.8 * FIXED_DT).exp());
            particle.life -= FIXED_DT;
        }
        self.particles.retain(|particle| particle.life > 0.0);
    }

    /// A deterministic synthetic driver used by headless renders. It follows
    /// road centre lines to the nearest uncollected beacon.
    pub fn autopilot_input(&self) -> Input {
        if self.complete {
            return Input::default();
        }
        let Some(beacon) = self.target() else {
            return Input::default();
        };
        let target = beacon.pos;
        let (tx, ty) = nearest_intersection_index(target);
        let (cx, cy) = nearest_intersection_index(self.car.pos);
        let waypoint = if cx == tx && cy == ty {
            target
        } else if cx == tx {
            Vec2::new(grid_coord(cx), target.y)
        } else if cy == ty {
            Vec2::new(target.x, grid_coord(cy))
        } else {
            let off_horizontal = (self.car.pos.y - grid_coord(cy)).abs();
            let off_vertical = (self.car.pos.x - grid_coord(cx)).abs();
            if off_horizontal <= off_vertical {
                Vec2::new(target.x, grid_coord(cy))
            } else {
                Vec2::new(grid_coord(cx), target.y)
            }
        };
        let desired = (waypoint.y - self.car.pos.y).atan2(waypoint.x - self.car.pos.x);
        let diff = wrap_angle(desired - self.car.heading);
        let steer = (diff * 2.8).clamp(-1.0, 1.0);
        let speed = self.speed();
        let throttle = if diff.abs() > 1.05 && speed > 120.0 {
            -0.55
        } else if diff.abs() > 0.85 {
            0.28
        } else if diff.abs() > 0.32 {
            0.52
        } else {
            0.86
        };
        Input {
            throttle,
            steer,
            handbrake: false,
        }
    }

    /// FNV-1a checksum of the deterministic simulation state. It is used by
    /// headless verification and by the determinism unit test.
    pub fn checksum(&self) -> u64 {
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        let mut mix = |value: u64| {
            for byte in value.to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
            }
        };
        mix(self.seed);
        mix(self.ticks);
        mix(self.run_ticks);
        mix(u64::from(self.score));
        mix(u64::from(self.collected));
        mix(u64::from(self.complete));
        mix(u64::from(self.car.pos.x.to_bits()));
        mix(u64::from(self.car.pos.y.to_bits()));
        mix(u64::from(self.car.vel.x.to_bits()));
        mix(u64::from(self.car.vel.y.to_bits()));
        mix(u64::from(self.car.heading.to_bits()));
        for beacon in &self.beacons {
            mix(u64::from(beacon.collected));
        }
        hash
    }
}

fn camera_base(car_pos: Vec2, view_w: f32, view_h: f32) -> Vec2 {
    let x = (car_pos.x - view_w * 0.5).clamp(0.0, (WORLD_SIZE - view_w).max(0.0));
    let y = (car_pos.y - view_h * 0.5).clamp(0.0, (WORLD_SIZE - view_h).max(0.0));
    Vec2::new(x, y)
}

fn nearest_intersection_index(pos: Vec2) -> (i32, i32) {
    let nearest = |value: f32| -> i32 {
        let raw = ((value / TILE) - 1.0) / 8.0;
        raw.round().clamp(0.0, (GRID - 1) as f32) as i32
    };
    (nearest(pos.x), nearest(pos.y))
}

/// Returns the car's four body corners in world coordinates, ordered front
/// right, front left, rear left, rear right. Used by the renderer and tests.
pub fn car_corners(pos: Vec2, heading: f32) -> [Vec2; 4] {
    let (sin, cos) = heading.sin_cos();
    let forward = Vec2::new(cos, sin);
    let right = Vec2::new(-sin, cos);
    let half_len = CAR_LENGTH * 0.5;
    let half_width = CAR_WIDTH * 0.5;
    [
        pos.add(forward.scale(half_len))
            .add(right.scale(half_width)),
        pos.add(forward.scale(half_len))
            .sub(right.scale(half_width)),
        pos.sub(forward.scale(half_len))
            .sub(right.scale(half_width)),
        pos.sub(forward.scale(half_len))
            .add(right.scale(half_width)),
    ]
}

/// Renders a world-space point to the viewport using the game's camera.
pub fn world_to_screen(camera: Vec2, point: Vec2) -> Vec2 {
    point.sub(camera)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_and_inputs_are_deterministic() {
        let mut a = Game::new(7, 960.0, 540.0);
        let mut b = Game::new(7, 960.0, 540.0);
        for _ in 0..360 {
            let input = a.autopilot_input();
            let input_b = b.autopilot_input();
            a.step(input);
            b.step(input_b);
        }
        assert_eq!(a.checksum(), b.checksum());
        assert_eq!(a.car.pos, b.car.pos);
        assert_eq!(a.collected, b.collected);
        assert_eq!(a.score, b.score);

        let mut different = Game::new(8, 960.0, 540.0);
        for _ in 0..360 {
            let input = different.autopilot_input();
            different.step(input);
        }
        assert_ne!(a.checksum(), different.checksum());
    }

    #[test]
    fn driving_east_collects_the_first_beacon() {
        let mut game = Game::new(6, 960.0, 540.0);
        assert_eq!(game.beacons.len(), BEACON_COUNT);
        assert_eq!(game.target_index(), Some(0));
        let input = Input {
            throttle: 1.0,
            steer: 0.0,
            handbrake: false,
        };
        for _ in 0..120 {
            game.step(input);
        }
        assert!(
            game.beacons[0].collected,
            "the car should reach the first beacon"
        );
        assert!(game.collected >= 1);
        assert!(game.score >= 100);
    }

    #[test]
    fn building_collision_stops_the_car() {
        let mut game = Game::new(3, 960.0, 540.0);
        let rect = *game
            .city
            .solids
            .first()
            .expect("the generated city has solid buildings");
        game.car.pos = Vec2::new(rect.x - game.car.radius - 2.0, rect.y + rect.h * 0.5);
        game.car.vel = Vec2::new(420.0, 0.0);
        game.car.heading = 0.0;
        let input = Input {
            throttle: 1.0,
            steer: 0.0,
            handbrake: false,
        };
        for _ in 0..90 {
            game.step(input);
        }
        assert!(
            game.car.pos.x <= rect.x - game.car.radius + 0.75,
            "car penetrated building: car.x={} rect.x={}",
            game.car.pos.x,
            rect.x
        );
        assert!(!rect.overlaps_circle(game.car.pos, game.car.radius - 0.5));
    }

    #[test]
    fn restart_restores_the_start_state() {
        let mut game = Game::new(11, 960.0, 540.0);
        let start_checksum = game.checksum();
        for _ in 0..90 {
            let input = game.autopilot_input();
            game.step(input);
        }
        assert_ne!(game.checksum(), start_checksum);
        game.restart();
        assert_eq!(game.checksum(), start_checksum);
        assert!(!game.complete);
        assert_eq!(game.collected, 0);
    }

    #[test]
    fn road_helper_matches_the_grid() {
        assert!(is_road_world(grid_coord(3), 500.0));
        assert!(is_road_world(500.0, grid_coord(2)));
        assert!(is_road_world(grid_coord(3), grid_coord(3)));
        // A block interior point near the start is not a road.
        let block = block_rect(3, 3);
        assert!(!is_road_world(block.center().x, block.center().y));
    }
}
