//! Plan silhouettes for the plants in the room photographs.
use super::style::{coverage, hash};
use crate::home::{Kind, Material};
use core::f32::consts::TAU;
use isthmus::prelude::*;
use isthmus_2d::{Sdf as _, Shape};

const GOLDEN_ANGLE: f32 = 2.399_963;
const GREEN: Vec3 = vec3(0.047, 0.16, 0.058);
const OLIVE: Vec3 = vec3(0.13, 0.24, 0.054);
const TWIG: Vec3 = vec3(0.16, 0.10, 0.056);
const BLACK_POT: Vec3 = vec3(0.042, 0.046, 0.042);
const CERAMIC: Vec3 = vec3(0.63, 0.58, 0.47);

pub const fn is_plant(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Plant
            | Kind::Palm
            | Kind::Blossom
            | Kind::Alocasia
            | Kind::DeskSillPlant
            | Kind::KitchenPlant
            | Kind::SillArrangement
            | Kind::DresserPlant
            | Kind::DresserSucculent
            | Kind::SillGrass
            | Kind::DiningBouquet
    )
}

struct Botanical {
    /// Local coordinates in units of the authored plant width.
    point: Vec2,
    pixel: f32,
    rgba: Vec4,
    axis: Vec2,
    clearance: Vec4,
}

impl Botanical {
    /// Move a leaf or flower only when its silhouette reaches a wall. Keep its original proportions.
    fn wall_offset(&self, center: Vec2, extent: Vec2) -> Vec2 {
        let low = (-self.clearance.xy() + extent - center).max(Vec2::ZERO);
        let high = (self.clearance.zw() - extent - center).min(Vec2::ZERO);
        vec2(self.axis.x, -self.axis.y).rotate(low + high)
    }

    fn fill(&mut self, distance: f32, color: Vec3) {
        self.rgba = self.rgba.lerp(color.extend(1.0), coverage(distance, self.pixel));
    }

    fn disk(&mut self, center: Vec2, radius: f32, color: Vec3) {
        self.fill(Shape::circle(center, radius).distance_at(self.point), color);
    }

    fn stem(&mut self, from: Vec2, to: Vec2, width: f32, color: Vec3) {
        let extent = Vec2::splat(width);
        let from = from + self.wall_offset(self.axis.rotate(from), extent);
        let to = to + self.wall_offset(self.axis.rotate(to), extent);
        self.fill(Shape::segment(from, to, width).distance_at(self.point), color);
    }

    fn pot(&mut self, radius: f32, color: Vec3) {
        let light = 1.0 - 0.16 * self.point.y / radius;
        self.disk(Vec2::ZERO, radius, color * light);
        self.disk(Vec2::ZERO, radius * 0.82, color * 0.53);
        self.disk(Vec2::ZERO, radius * 0.71, vec3(0.045, 0.036, 0.024));
    }

    /// A pointed leaf, fuller toward the stem when `taper` is positive.
    fn leaf(&mut self, root: Vec2, tip: Vec2, half_width: f32, taper: f32, color: Vec3, vein: f32, variegation: f32) {
        let blade = tip - root;
        let length = blade.length();
        let axis = blade / length;
        let center = self.axis.rotate(root + blade * 0.5);
        let along = self.axis.rotate(blade).abs();
        let wing = self.axis.rotate(axis.perp()).abs() * (half_width * (1.0 + taper * 0.27));
        let extent = (along * 0.5).max(along * 0.13 + wing);
        let push = self.wall_offset(center, extent);
        let root = root + push;
        let offset = self.point - root;
        let u = offset.dot(axis) / length;
        let side = offset.dot(axis.perp()) / half_width;
        if u < -self.pixel / length || u > 1.0 + self.pixel / length || side.abs() > 1.6 + self.pixel / half_width {
            return;
        }
        let along = u.clamp(0.0, 1.0);
        let envelope = 4.0 * along * (1.0 - along);
        let midrib = envelope * (0.18 * taper);
        let cross = side - midrib;
        let silhouette = envelope * (1.0 + (0.5 - along) * taper);
        let distance = ((cross.abs() - silhouette) * half_width).max((-u).max(u - 1.0) * length);
        let fill = coverage(distance, self.pixel);
        if fill <= 0.0 {
            return;
        }
        let spine = coverage(cross.abs() * half_width - 0.023 * half_width, self.pixel);
        let ribs = ((along + cross.abs() * 0.30) * 6.0 + 0.5).fract_gl() - 0.5;
        let ribs = coverage((ribs.abs() - 0.035) * length * 0.15, self.pixel) * envelope * 0.23;
        let mut tint = color * (1.07 + cross * 0.21 - along * 0.15) + Vec3::splat((spine + ribs) * vein);
        if variegation > 0.0 {
            let patch = (along * 18.0 + cross * 4.1 + (along * 9.0).sin()).sin() * 0.34 + cross;
            let pale = (patch.abs() * 2.7 - 1.30).clamp(0.0, 1.0) * variegation;
            tint = tint.lerp(vec3(0.42, 0.47, 0.23), pale);
        }
        self.rgba = self.rgba.lerp(tint.extend(1.0), fill);
    }

    fn flower(&mut self, center: Vec2, radius: f32, phase: f32, color: Vec3) {
        let center = center + self.wall_offset(self.axis.rotate(center), Vec2::splat(radius));
        if self.point.distance_squared(center) > (radius + self.pixel).powi(2) {
            return;
        }
        for petal in 0..5 {
            let offset = Vec2::from_angle(phase + petal as f32 * 1.256_637) * (radius * 0.49);
            self.disk(center + offset, radius * 0.49, color * (0.84 + petal as f32 * 0.04));
        }
        self.disk(center, radius * 0.21, vec3(0.56, 0.34, 0.12));
    }
}

fn tree(brush: &mut Botanical) {
    brush.pot(0.114, BLACK_POT);
    let trunk = vec2(0.027, -0.037);
    brush.stem(Vec2::ZERO, trunk, 0.021, TWIG * 0.66);
    for i in 0..8 {
        let n = i as f32;
        let seed = hash(vec2(n, 6.8));
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE + seed * 0.62);
        let end = axis * (0.062 + seed * 0.28);
        let elbow = trunk.lerp(end, 0.48) + axis.perp() * (seed - 0.38) * 0.09;
        brush.stem(trunk, elbow, 0.010, TWIG * 0.68);
        brush.stem(elbow, end, 0.005, TWIG * 0.82);
    }
    for i in 0..8 {
        let n = i as f32;
        let seed = hash(vec2(n, 6.8));
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE + seed * 0.62);
        let centre = axis * (0.062 + seed * 0.28);
        let width = 0.081 + hash(vec2(n, 10.9)) * 0.032;
        if brush.point.distance_squared(centre) > (width + 0.15 + brush.pixel).powi(2) {
            continue;
        }
        for j in 0..21 {
            let id = vec2(n, j as f32);
            let variation = hash(id + 5.9);
            let direction = Vec2::from_angle(j as f32 * GOLDEN_ANGLE + n * 0.92);
            let start = centre + direction * (width * variation.sqrt());
            let turn = Vec2::from_angle(hash(id - 1.2) * TAU);
            let leaf = 0.043 + hash(id + 19.0) * 0.042;
            let tint = GREEN.lerp(OLIVE, variation * 0.40) * (0.65 + hash(id - 41.8) * 0.61);
            brush.leaf(
                start,
                start + turn * leaf,
                leaf * (0.21 + variation * 0.09),
                variation * 0.65,
                tint,
                0.031,
                0.0,
            );
        }
    }
}

fn palm(brush: &mut Botanical) {
    brush.pot(0.118, BLACK_POT);
    for i in 0..9 {
        let n = i as f32;
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE + 0.7);
        let length = 0.32 + (n * 2.1).cos().abs() * 0.185;
        let curve = 0.08 * (n * 1.69).sin();
        let spine = |t: f32| axis * (length * t) + axis.perp() * (curve * t * t);
        if Shape::segment(Vec2::ZERO, spine(1.0), 0.0).distance_at(brush.point) > 0.26 + brush.pixel {
            continue;
        }
        let tint = GREEN.lerp(OLIVE, 0.24 + 0.31 * (n * 1.6).sin().abs());
        brush.stem(Vec2::ZERO, spine(0.5), 0.012, tint * 0.79);
        brush.stem(spine(0.5), spine(1.0), 0.008, tint * 1.08);
        for row in 1..=7 {
            let t = row as f32 * 0.121;
            let reach = length * (0.66 * (1.0 - t)) * (t * 5.7).min(1.0);
            for leaflet in 0..2 {
                let side = leaflet as f32 * 2.0 - 1.0;
                let start = spine(t + side * 0.014);
                let bend = axis * (0.56 + t * 0.37) + axis.perp() * side * (0.83 - t * 0.42);
                brush.leaf(
                    start,
                    start + bend * reach,
                    0.006 + reach * 0.066,
                    0.0,
                    tint * (1.0 + side * 0.18),
                    0.025,
                    0.0,
                );
            }
        }
    }
}

fn alocasia(brush: &mut Botanical) {
    brush.pot(0.168, BLACK_POT);
    for i in 0..7 {
        let n = i as f32;
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE + 0.48);
        let reach = 0.30 + 0.19 * (n * 2.4 + 0.2).sin().abs();
        let joint = axis * (0.10 + 0.08 * (n * 1.7).cos().abs());
        brush.stem(Vec2::ZERO, joint, 0.014, vec3(0.19, 0.065, 0.075));
        brush.leaf(
            joint,
            axis * reach,
            0.070 + 0.039 * (n * 0.68).cos().abs(),
            1.35,
            GREEN * (0.84 + 0.38 * (n * 1.41).sin().abs()),
            0.10,
            0.0,
        );
    }
}

fn blossom(brush: &mut Botanical, color: Vec3, vase: Vec3, foliage: f32, inner_blooms: bool) {
    brush.pot(0.132, vase);
    for i in 0..6 {
        let n = i as f32;
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE + 0.5);
        let length = 0.27 + 0.16 * (n * 1.83).sin().abs();
        let elbow = axis * length * 0.56 + axis.perp() * (n * 1.7).cos() * 0.043;
        let end = axis * length;
        if Shape::segment(Vec2::ZERO, end, 0.0).distance_at(brush.point) > 0.21 + brush.pixel {
            continue;
        }
        brush.stem(Vec2::ZERO, elbow, 0.009, TWIG);
        brush.stem(elbow, end, 0.005, TWIG);
        for j in 0..4 {
            let seed = hash(vec2(n, j as f32) + 2.6);
            let side = (j % 2) as f32 * 2.0 - 1.0;
            let root = elbow * (0.15 + j as f32 * 0.30);
            let turn = Vec2::from_angle(side * (0.62 + seed * 0.75)).rotate(axis);
            let length = foliage * (0.62 + seed * 0.57);
            let green = GREEN.lerp(OLIVE, seed * 0.45) * (0.9 + seed * 0.45);
            brush.leaf(root, root + turn * length, length * 0.28, 0.63, green, 0.034, 0.0);
        }
        for j in 0..3 {
            let nudge = j as f32;
            let fork = elbow.lerp(end, 0.10 + nudge * 0.40);
            let side = if j % 2 == 0 { -1.0 } else { 1.0 };
            let bud = fork + (axis.perp() * side + axis * 0.42) * (0.080 - nudge * 0.014);
            brush.stem(fork, bud, 0.005, TWIG);
            brush.flower(bud, 0.042 - nudge * 0.006, n + nudge, color);
            brush.flower(fork, 0.026, -nudge, color * 0.84);
        }
    }
    if inner_blooms {
        for i in 0..13 {
            let n = i as f32;
            let seed = hash(vec2(n, 19.7));
            let axis = Vec2::from_angle(n * GOLDEN_ANGLE + 0.61);
            let centre = axis * (0.034 + (n / 13.0).sqrt() * 0.16);
            let tint = color.lerp(vec3(0.86, 0.56, 0.63), seed * 0.58);
            brush.flower(centre, 0.023 + seed * 0.019, n, tint);
        }
    }
}

fn sill_arrangement(brush: &mut Botanical) {
    brush.pot(0.108, vec3(0.32, 0.41, 0.37));
    for i in 0..7 {
        let n = i as f32;
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE);
        let stem = axis * (0.22 + 0.18 * (n * 2.2).cos().abs());
        brush.stem(Vec2::ZERO, stem, 0.009, OLIVE);
        brush.leaf(Vec2::ZERO, stem * 0.76 + axis.perp() * 0.09, 0.022, 0.56, OLIVE, 0.038, 0.0);
        let pink = vec3(0.56, 0.24, 0.42).lerp(vec3(0.48, 0.40, 0.65), (n * 2.72).sin().abs());
        brush.flower(stem, 0.048, n, pink);
        brush.flower(stem * 0.86 + axis.perp() * 0.045, 0.031, n + 0.5, pink * 0.83);
    }
}

fn bouquet(brush: &mut Botanical) {
    brush.disk(Vec2::ZERO, 0.34, vec3(0.25, 0.13, 0.056));
    brush.disk(Vec2::ZERO, 0.32, vec3(0.39, 0.22, 0.094));
    brush.pot(0.12, vec3(0.32, 0.40, 0.25));
    for i in 0..17 {
        let n = i as f32;
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE);
        let reach = 0.12 + hash(vec2(n, 2.9)) * 0.34;
        brush.leaf(axis * 0.044, axis * reach, 0.026, 0.46, GREEN * 1.18, 0.026, 0.0);
    }
    for i in 0..19 {
        let n = i as f32;
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE + 0.34);
        let centre = axis * (0.26 * (n / 19.0).sqrt() + 0.07 * hash(vec2(n, 5.0)));
        let color = match i % 4 {
            0 => vec3(0.61, 0.28, 0.41),
            1 => vec3(0.23, 0.16, 0.47),
            2 => vec3(0.52, 0.29, 0.61),
            _ => vec3(0.77, 0.61, 0.41),
        };
        brush.flower(centre, 0.040 + hash(vec2(n, 8.0)) * 0.038, n, color);
    }
}

fn compact(brush: &mut Botanical, kind: Kind) {
    let (pot, count, width, taper, tint, pattern) = match kind {
        Kind::KitchenPlant => (BLACK_POT, 5, 0.105, 0.75, OLIVE * 1.48, 0.65),
        Kind::DresserPlant => (CERAMIC, 7, 0.088, 0.45, GREEN * 1.05, 0.08),
        Kind::DresserSucculent => (CERAMIC, 11, 0.057, 0.0, GREEN.lerp(OLIVE, 0.52), 0.0),
        Kind::SillGrass => (CERAMIC, 15, 0.015, 0.10, OLIVE * 1.21, 0.0),
        _ => (BLACK_POT, 7, 0.084, 0.82, GREEN * 0.95, 0.33),
    };
    brush.pot(0.17, pot);
    for i in 0..count {
        let n = i as f32;
        let axis = Vec2::from_angle(n * GOLDEN_ANGLE + 0.73);
        let reach = 0.25 + 0.19 * (n * 1.63 + 0.4).sin().abs();
        let root = axis * (0.026 + 0.044 * (n * 3.1).cos().abs());
        let tip = axis * reach + axis.perp() * (n * 1.86).sin() * 0.028;
        brush.leaf(
            root,
            tip,
            width * (0.80 + 0.27 * (n + 0.74).sin().abs()),
            taper,
            tint * (0.74 + 0.55 * (n * 1.76).cos().abs()),
            0.045,
            pattern,
        );
    }
}

pub fn paint_plant(kind: Kind, material: Material, point: Vec2, pixel: f32, axis: Vec2, clearance: Vec4) -> Vec4 {
    let mut brush = Botanical { point, pixel, rgba: Vec4::ZERO, axis, clearance };
    match kind {
        Kind::Plant => tree(&mut brush),
        Kind::Palm => palm(&mut brush),
        Kind::Alocasia => alocasia(&mut brush),
        Kind::Blossom if material == Material::Ceramic => {
            blossom(&mut brush, vec3(0.77, 0.73, 0.57), CERAMIC, 0.147, false);
        }
        Kind::Blossom => blossom(&mut brush, vec3(0.76, 0.38, 0.48), BLACK_POT, 0.102, true),
        Kind::SillArrangement => sill_arrangement(&mut brush),
        Kind::DiningBouquet => bouquet(&mut brush),
        _ => compact(&mut brush, kind),
    }
    let alpha = brush.rgba.w;
    (brush.rgba.truncate() / alpha.max(0.0001)).extend(alpha)
}
