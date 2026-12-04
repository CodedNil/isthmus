//! A GPU path tracer over the exact SDF scene.
//!
//! It traces one antialiased path per pixel per frame, accumulated, under the same
//! fixtures, sun and sky as the renderer. Surfaces are diffuse, at their filtered albedo, so it is the reference for
//! the light the renderer gathers. Fixtures, the sun and the sky through every window are sampled directly at each
//! vertex, and paths continue by cosine sampling with Russian roulette.
use crate::{
    home::{Kind, Object},
    lighting::Chart,
    render::{
        Globals,
        geometry::grid::{self, Grid, Query, Shape},
        light::{photometry::LIGHT_RANGE, sun::Sun},
    },
    scene::{FAR, background, diffuse_albedo, lighting as emitters, object_normal, rotate_z, unrotate_z},
};
use core::f32::consts::{PI, TAU};
use isthmus::prelude::*;

/// Radiance of the sky seen through a window, per unit of the sun's sky colour.
pub const SKY_RADIANCE: f32 = 0.85;
/// Reflectance of the ground outside, which sunlight and skylight reach the windows from below.
pub const GROUND_ALBEDO: f32 = 0.2;
/// Bounce paths traced from each pixel's first hit.
pub const SPLIT: u32 = 4;

/// The sampler for one pixel's path in one round.
///
/// Its first pairs follow the R2 sequence (the plastic number's
/// Kronecker lattice), shifted by a random offset per pixel and pair, so successive rounds cover each 2D decision of
/// the path (where in the pixel, which point of a light or window, which direction to bounce) evenly; later ones,
/// and single numbers, are hashed noise. Unbiased either way, the even cover converges faster than noise.
#[derive(Clone, Copy)]
pub struct Random {
    state: u32,
    pixel: u32,
    round: u32,
    pairs: u32,
}

const fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

impl Random {
    pub const fn new(pixel: u32, round: u32) -> Self {
        Self { state: hash(pixel ^ hash(round.wrapping_add(0x9e37_79b9))) | 1, pixel: hash(pixel), round, pairs: 0 }
    }

    pub const fn unit(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 17;
        self.state ^= self.state << 5;
        (self.state >> 8) as f32 / 16_777_216.0
    }

    pub fn pair(&mut self) -> Vec2 {
        if self.pairs >= 24 {
            return vec2(self.unit(), self.unit());
        }
        // The R2 steps, 1/φ₂ and 1/φ₂², as fractions of 2³², so the sequence stays exact for any round.
        let offset = hash(self.pixel ^ self.pairs.wrapping_mul(0x632b_e5ab));
        let x = hash(offset).wrapping_add(self.round.wrapping_mul(3_242_174_889));
        let y = hash(offset ^ 0x5bd1_e995).wrapping_add(self.round.wrapping_mul(2_447_445_414));
        self.pairs += 1;
        vec2((x >> 8) as f32 / 16_777_216.0, (y >> 8) as f32 / 16_777_216.0)
    }
}

/// A cosine-weighted direction about `normal`.
fn cosine(normal: Vec3, sample: Vec2) -> Vec3 {
    let tangent = if normal.z.abs() < 0.9 { normal.cross(Vec3::Z) } else { normal.cross(Vec3::X) }.normalize();
    let bitangent = normal.cross(tangent);
    let radius = sample.x.sqrt();
    let angle = sample.y * TAU;
    (tangent * (radius * angle.cos()) + bitangent * (radius * angle.sin()) + normal * (1.0 - sample.x).sqrt())
        .normalize()
}

/// A point on a fixture's emitting disc.
fn on_disc(light: Object, sample: Vec2) -> Vec2 {
    vec2((sample.y * TAU).cos(), (sample.y * TAU).sin()) * (sample.x.sqrt() * emitters::radius(light))
}

/// Radiance from outside, reaching the house through an opening.
fn outside(sun: Sun, direction: Vec3) -> Vec3 {
    if direction.z >= 0.0 {
        sun.sky * SKY_RADIANCE
    } else {
        sun.sky * (SKY_RADIANCE * GROUND_ALBEDO) + sun.radiance * (sun.direction.z.max_num(0.0) * GROUND_ALBEDO / PI)
    }
}

/// Irradiance arriving at a surface straight from fixtures, the sun and, through the windows, the sky and ground,
/// each sampled once. With `every` set all fixtures are sampled; otherwise one, chosen by its unshadowed share.
fn direct(
    sun: Sun,
    objects: &[Object],
    shapes: &[Shape],
    grid: Grid,
    cells: &[u32],
    candidates: &[u32],
    fixtures: &[u32],
    walls: &[u32],
    windows: &[u32],
    window_walls: &[u32],
    position: Vec3,
    normal: Vec3,
    every: bool,
    random: &mut Random,
) -> Vec3 {
    let blocked = |origin: Vec3, direction: Vec3, limit: f32| {
        grid::cast::<true, true>(grid, cells, candidates, shapes, Query::Shadow, origin, direction, 0.0, limit).0 < FAR
    };
    let mut total = Vec3::ZERO;
    // Fixtures.
    let weight = |slot: usize, light: Object| {
        let (source, radius) = (emitters::source(light), emitters::radius(light));
        let walled = super::volume::walled(walls, slot as u32, source, radius, position);
        if light.emission <= 0.0 || source.distance(position) >= LIGHT_RANGE || walled {
            return 0.0;
        }
        let (toward, radiance, _) = emitters::incident(light, position, Vec2::ZERO);
        radiance.max_element() * normal.dot(toward).max_num(0.0)
    };
    let mut sum = 0.0;
    let mut index = 0;
    while index < fixtures.len() {
        sum += weight(index, objects[fixtures[index] as usize]);
        index += 1;
    }
    if sum > 0.0 {
        let mut pick = random.unit() * sum;
        let mut index = 0;
        while index < fixtures.len() {
            let light = objects[fixtures[index] as usize];
            index += 1;
            let share = weight(index - 1, light);
            if share <= 0.0 {
                continue;
            }
            pick -= share;
            if !every && pick > 0.0 && index < fixtures.len() {
                continue;
            }
            let (toward, radiance, distance) = emitters::incident(light, position, on_disc(light, random.pair()));
            let facing = normal.dot(toward);
            if facing > 0.0 && !blocked(position, toward, distance - 0.004) {
                total += radiance * if every { facing } else { facing * sum / share };
            }
            if !every {
                break;
            }
        }
    }
    // The sun's disc, 0.53° across.
    let toward = sun.direction;
    if toward.z > 0.0 && normal.dot(toward) > 0.0 {
        let tangent = if toward.z.abs() < 0.9 { toward.cross(Vec3::Z) } else { toward.cross(Vec3::X) }.normalize();
        let s = random.pair();
        let spread =
            (tangent * (s.y * TAU).cos() + toward.cross(tangent) * (s.y * TAU).sin()) * (s.x.sqrt() * 0.004_65);
        if !blocked(position, (toward + spread).normalize(), 1000.0) {
            total += sun.radiance * normal.dot(toward);
        }
    }
    // The sky and ground, through a point on each window, counted when the ray leaves the house.
    let mut index = 0;
    while index < windows.len() {
        let window = objects[windows[index] as usize];
        index += 1;
        let outward = window.exterior.normalize_or(Vec3::Y);
        if (window.pos - position).dot(outward) <= 0.0 {
            continue;
        }
        // Windows walled off from the point, even over their whole opening, are not sampled.
        let reach = 0.5 * vec2(window.size.x, window.size.z).length();
        if super::volume::walled(window_walls, index as u32 - 1, emitters::source(window), reach, position) {
            continue;
        }
        let s = random.pair();
        let local = vec3((s.x - 0.5) * window.size.x, window.size.y * 0.5 + 0.01, (s.y - 0.5) * window.size.z);
        let delta = window.pos + rotate_z(local, window.rotation) - position;
        let distance = delta.length();
        let direction = delta / distance;
        let facing = normal.dot(direction);
        let through = direction.dot(outward);
        if facing > 0.0 && through > 0.0 && !blocked(position, direction, FAR) {
            total +=
                outside(sun, direction) * (facing * through * window.size.x * window.size.z / (distance * distance));
        }
    }
    total
}

/// One path's estimate of the light leaving the surface seen through `pixel` toward the camera, with alpha 1 where
/// a surface is seen and 0 where the view leaves the house.
pub fn radiance(
    globals: Globals,
    objects: &[Object],
    shapes: &[Shape],
    view_grid: Grid,
    view_cells: &[u32],
    view_candidates: &[u32],
    grid: Grid,
    cells: &[u32],
    candidates: &[u32],
    fixtures: &[u32],
    walls: &[u32],
    windows: &[u32],
    window_walls: &[u32],
    charts: &[Chart],
    headers: &[u32],
    layers: &[u32],
    light: &[u32],
    cached: u32,
    pixel: Vec2,
    size: Vec2,
    pixel_index: u32,
    round: u32,
) -> Vec4 {
    let mut random = Random::new(pixel_index, round);
    // Each path passes through a random point of its pixel, so the reference is antialiased.
    let ndc = (pixel + random.pair() - 0.5) / size * 2.0 - 1.0;
    let direction = (globals.forward + globals.right * ndc.x - globals.up * ndc.y).normalize();
    let mut origin = globals.eye;
    let mut crossings = 0;
    while crossings < 4 {
        crossings += 1;
        let (distance, object) = grid::cast::<false, true>(
            view_grid,
            view_cells,
            view_candidates,
            shapes,
            Query::Eye,
            origin,
            direction,
            0.0,
            FAR,
        );
        if distance >= FAR {
            return Vec4::ZERO;
        }
        let item = objects[object as usize];
        let point = origin + direction * distance;
        // Glass panes are crossed, as the renderer crosses them.
        if item.kind == Kind::GlassPane {
            origin = point + direction * 0.01;
            continue;
        }
        let local = unrotate_z(point - item.pos, item.rotation);
        let local_normal = object_normal(item, local);
        let mut normal = rotate_z(local_normal, item.rotation);
        if normal.dot(direction) > 0.0 {
            normal = -normal;
        }
        let albedo = diffuse_albedo(item, local, local_normal, 0.002);
        // The renderer's own light at the same surface, for scoring it against the paths.
        if cached != 0 {
            let incident = super::incident(charts[object as usize], headers, layers, light, local, local_normal);
            return (albedo * (incident.indirect + incident.direct) / PI).extend(1.0);
        }
        let position = point + normal * 0.003;
        let sun = globals.sun;
        let mut irradiance = direct(
            sun,
            objects,
            shapes,
            grid,
            cells,
            candidates,
            fixtures,
            walls,
            windows,
            window_walls,
            position,
            normal,
            true,
            &mut random,
        );
        // Bounced light: several paths from the one first hit, sharing its cost and its direct light.
        let mut bounced = Vec3::ZERO;
        let mut split = 0;
        while split < SPLIT {
            split += 1;
            let (mut from, mut along) = (position, normal);
            let mut throughput = Vec3::ONE;
            let mut bounce = 0;
            while bounce < 12 {
                bounce += 1;
                let toward = cosine(along, random.pair());
                let (distance, object) =
                    grid::cast::<false, true>(grid, cells, candidates, shapes, Query::Shadow, from, toward, 0.0, FAR);
                // Daylight is gathered through the windows at every vertex, so paths leaving the house add nothing.
                if distance >= FAR {
                    break;
                }
                let item = objects[object as usize];
                let point = from + toward * distance;
                let local = unrotate_z(point - item.pos, item.rotation);
                let local_normal = object_normal(item, local);
                let mut hit_normal = rotate_z(local_normal, item.rotation);
                if hit_normal.dot(toward) > 0.0 {
                    hit_normal = -hit_normal;
                }
                throughput *= diffuse_albedo(item, local, local_normal, 0.01);
                from = point + hit_normal * 0.003;
                along = hit_normal;
                let arriving = direct(
                    sun,
                    objects,
                    shapes,
                    grid,
                    cells,
                    candidates,
                    fixtures,
                    walls,
                    windows,
                    window_walls,
                    from,
                    along,
                    false,
                    &mut random,
                );
                bounced += throughput * arriving;
                if bounce >= 3 {
                    let keep = throughput.max_element().min_num(0.95);
                    if random.unit() >= keep {
                        break;
                    }
                    throughput /= keep;
                }
            }
        }
        irradiance += bounced / SPLIT as f32;
        return (albedo * irradiance / PI).extend(1.0);
    }
    Vec4::ZERO
}

/// Linear radiance as the renderer displays it, with `coverage` of the pixel showing surfaces and the rest the
/// renderer's background, through the same exposure, white balance and tone curve.
#[cfg(not(target_arch = "spirv"))]
pub fn display(radiance: Vec3, coverage: f32, eye: Vec3, sun: Sun, exposure: f32, white_balance: Vec3) -> [u8; 3] {
    let background = background(eye, sun, exposure, white_balance);
    let surface = emitters::display(radiance / coverage.max(1.0e-6) * white_balance, exposure);
    let color = surface * coverage + background * (1.0 - coverage);
    (color.clamp(Vec3::ZERO, Vec3::ONE) * 255.0 + 0.5).to_array().map(|value| value as u8)
}
