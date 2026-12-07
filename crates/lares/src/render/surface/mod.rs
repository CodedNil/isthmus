//! The floor plan's silhouettes, materials and inset details.
use self::{
    cloth::{FRINGE_REACH, drape, fringe, knit, pile, woven},
    granite::tile,
    plants::{is_plant, paint_plant},
    wood::{floorboards, furniture},
};
mod cloth;
mod fixtures;
pub(super) mod granite;
pub(super) mod plants;
pub(super) mod projection;
mod wood;

use crate::{
    home::{Kind, Material, Object},
    render::{WALL_HEIGHT, WALL_THICKNESS},
};
use isthmus::prelude::*;
use isthmus_2d::{Quad, Sdf as _, Shape};

pub const FLOOR: u32 = 0;
pub const RUG: u32 = 1;
pub const FURNITURE: u32 = 2;
pub const WALL: u32 = 3;
/// Compresses authored heights for the overhead cutaway.
pub const HEIGHT_SCALE: f32 = 0.195;
pub const WALL_TOP: f32 = WALL_HEIGHT * HEIGHT_SCALE;

#[derive(Clone, Copy, ShaderData)]
pub struct Mark {
    pub quad: Quad,
    pub kind: Kind,
    pub material: Material,
    pub color: Vec3,
    pub emission: Vec3,
    pub layer: u32,
    pub base: f32,
    pub top: f32,
    pub solid: bool,
    pub radius: f32,
    pub plant_clearance: Vec4,
}

const BED_BLUE: Vec3 = vec3(0.036, 0.066, 0.15);

impl Mark {
    pub fn new(item: Object, layer: u32) -> Self {
        let kind = item.kind;
        let size = match kind {
            Kind::Downlight => Vec2::splat(0.116),
            Kind::Lamp => Vec2::splat(item.size.truncate().min_element() * 1.26),
            Kind::Boiler | Kind::PurifierTable | Kind::TowerFan => Vec2::splat(item.size.truncate().min_element()),
            Kind::GlassPane => item.size.truncate().max(Vec2::splat(0.014)),
            _ => item.size.truncate().max(Vec2::splat(0.007)),
        };
        let default = palette(item.material);
        let fabric = vec3(0.78, 0.74, 0.69);
        let ceramic = vec3(0.85, 0.89, 0.85);
        let charcoal = vec3(0.22, 0.24, 0.24);
        let oak = vec3(0.70, 0.50, 0.34);
        let steel = vec3(0.64, 0.66, 0.67);
        let bulb = vec3(0.80, 0.73, 0.61);
        let round = size.x * 0.5;
        let edge = 0.023;
        let vanity_radius = 0.066;
        let (color, radius, volume) = match kind {
            Kind::Bed => (fabric, 0.052, true),
            Kind::Sofa | Kind::Ottoman => (fabric, 0.095, true),
            Kind::Headboard => (vec3(0.64, 0.58, 0.55), edge, true),
            Kind::Pillow => (vec3(0.38, 0.54, 0.62), 0.054, false),
            Kind::Rug => (vec3(0.82, 0.80, 0.73), edge, false),
            Kind::Chair => (charcoal, 0.095, true),
            Kind::DisplayShelf => (vec3(0.34, 0.26, 0.20), 0.018, true),
            Kind::BlueBin => (vec3(0.25, 0.49, 0.66), 0.020, true),
            Kind::BlackBin => (vec3(0.25, 0.27, 0.28), 0.020, true),
            Kind::PurifierTable => (vec3(0.40, 0.33, 0.27), round, true),
            Kind::StandingPurifier => (vec3(0.96, 0.96, 0.93), 0.034, true),
            Kind::TowerFan => (vec3(0.91, 0.91, 0.87), round, true),
            Kind::AirMonitor => (vec3(0.96, 0.95, 0.90), 0.010, true),
            Kind::PresenceSensor => (vec3(0.96, 0.96, 0.94), 0.025, true),
            Kind::Dresser | Kind::Nightstand => (vec3(0.22, 0.19, 0.17), edge, kind == Kind::Dresser),
            Kind::ShoeStorage => (vec3(0.27, 0.31, 0.35), edge, false),
            Kind::DeskMonitor => (vec3(0.15, 0.20, 0.26), 0.006, true),
            Kind::DeskHeater => (vec3(0.055, 0.061, 0.069), round, true),
            Kind::DiningChair => (oak, 0.095, true),
            Kind::Workstation | Kind::Table => (oak, edge, true),
            Kind::Shower | Kind::Toilet => (ceramic, edge, true),
            Kind::Radiator => (ceramic, 0.012, true),
            Kind::Bath => (ceramic, 0.024, true),
            Kind::Sink => (ceramic, vanity_radius, true),
            Kind::Vanity => (default, vanity_radius, true),
            Kind::PedestalSink => (ceramic, 0.177, true),
            Kind::Boiler => (vec3(0.64, 0.67, 0.71), round, true),
            Kind::Oven => (vec3(0.29, 0.33, 0.35), edge, true),
            Kind::AirFryer => (vec3(0.32, 0.33, 0.34), 0.037, true),
            Kind::Microwave => (steel, 0.012, true),
            Kind::Toaster => (steel, 0.029, true),
            Kind::Kettle => (vec3(0.88, 0.83, 0.72), round, true),
            Kind::GlassPane => (vec3(0.44, 0.65, 0.69), 0.0, true),
            Kind::Lamp | Kind::Downlight => (bulb, round, kind == Kind::Lamp),
            Kind::Door | Kind::EntryDoor | Kind::KitchenUpper => (default, 0.0, true),
            Kind::Box
            | Kind::Wardrobe
            | Kind::Fridge
            | Kind::Cupboard
            | Kind::Counter
            | Kind::DrawerUnit
            | Kind::KitchenSink => (default, edge, true),
            _ => (default, edge, false),
        };
        let solid = layer == WALL || (volume && layer == FURNITURE) || matches!(kind, Kind::Door | Kind::EntryDoor);
        let radius = if layer == FLOOR || layer == WALL { 0.0 } else { radius.min(size.min_element() * 0.5) };
        let height = |z: f32| z.max(0.0) * HEIGHT_SCALE;
        let (base, top) = match (layer, kind) {
            (WALL, _) => (0.0, WALL_TOP),
            (FLOOR | RUG, _) => (0.0, 0.003),
            // Keep the ceiling light markers visible on the cutaway.
            (_, Kind::Downlight) => (WALL_TOP + 0.005, WALL_TOP + 0.005),
            _ => (height(item.pos.z - item.size.z * 0.5), height(item.pos.z + item.size.z * 0.5)),
        };
        Self {
            quad: Quad::new(item.pos.truncate(), size, vec2(item.rotation.y, item.rotation.x)),
            color: color * color,
            emission: item.emission_color * item.emission,
            layer,
            base,
            top,
            kind,
            material: item.material,
            solid,
            radius,
            plant_clearance: Vec4::splat(f32::MAX),
        }
    }

    /// Place a piece in the parent's local axes, using fractions of its footprint.
    fn part(self, kind: Kind, center: Vec2, size: Vec2, radius: f32) -> Self {
        let q = self.quad;
        Self { kind, quad: Quad::new(q.point(q.size * center), q.size * size, q.axis), radius, ..self }
    }

    fn at_height(self, fraction: f32) -> f32 {
        self.base + (self.top - self.base) * fraction
    }

    fn bed(self) -> [Self; 4] {
        let cover = Self {
            color: BED_BLUE,
            base: (self.top - 0.038).max(self.base),
            top: self.top + 0.007,
            ..self.part(Kind::Bedcover, vec2(0.0, 0.126), vec2(1.019, 0.766), self.radius)
        };
        let pillow = |side: f32| Self {
            color: vec3(0.78, 0.75, 0.71),
            base: self.top,
            top: self.top + 0.021,
            ..self.part(Kind::BedPillow, vec2(side * 0.23, -0.380), vec2(0.42, 0.173), 0.062)
        };
        [self, cover, pillow(-1.0), pillow(1.0)]
    }

    fn sofa(self) -> [Self; 6] {
        let base_top = self.at_height(0.40);
        let cushion = |center, size, height, radius, tint| Self {
            color: self.color * tint,
            base: base_top - 0.006,
            top: self.at_height(height),
            ..self.part(Kind::SofaCushion, center, size, radius)
        };
        [
            Self { top: base_top, ..self },
            cushion(vec2(-0.193, 0.123), vec2(0.377, 0.724), 0.56, 0.054, 1.04),
            cushion(vec2(0.193, 0.123), vec2(0.377, 0.724), 0.56, 0.054, 1.04),
            cushion(vec2(-0.441, 0.040), vec2(0.118, 0.890), 0.77, 0.074, 0.96),
            cushion(vec2(0.441, 0.040), vec2(0.118, 0.890), 0.77, 0.074, 0.96),
            cushion(vec2(0.0, -0.380), vec2(1.0, 0.240), 1.0, 0.081, 0.92),
        ]
    }

    fn desk_chair(self) -> [Self; 5] {
        let foot =
            Self { kind: Kind::ChairFoot, color: self.color * 0.71, solid: false, top: self.at_height(0.09), ..self };
        let seat = Self {
            base: self.at_height(0.28),
            top: self.at_height(0.39),
            ..self.part(self.kind, vec2(0.0, 0.065), vec2(0.795, 0.70), 0.071)
        };
        let back =
            Self { base: seat.top - 0.009, ..self.part(Kind::ChairBack, vec2(0.0, -0.380), vec2(0.805, 0.18), 0.053) };
        let arm = |side: f32| Self {
            base: seat.top - 0.008,
            top: self.at_height(0.48),
            ..self.part(Kind::ChairArm, vec2(side * 0.444, 0.0), vec2(0.107, 0.56), 0.024)
        };
        [foot, seat, back, arm(-1.0), arm(1.0)]
    }

    fn dining_chair(self) -> [Self; 2] {
        let seat = Self { top: self.at_height(0.51), ..self.part(self.kind, vec2(0.0, 0.06), vec2(1.0, 0.85), 0.052) };
        [seat, Self {
            base: seat.top - 0.013,
            ..self.part(Kind::DiningChairBack, vec2(0.0, -0.412), vec2(0.96, 0.155), 0.024)
        }]
    }

    pub fn window(self) -> [Self; 2] {
        let q = self.quad;
        let center = q.center + q.axis.perp() * ((q.size.y - WALL_THICKNESS) * 0.5);
        let wall = palette(Material::Paint);
        [
            Self {
                quad: Quad::new(center, q.size, q.axis),
                color: wall * wall,
                layer: WALL,
                base: 0.0,
                top: self.base,
                solid: true,
                radius: 0.0,
                ..self
            },
            Self {
                quad: Quad::new(center, vec2(q.size.x, 0.018), q.axis),
                kind: Kind::GlassPane,
                solid: true,
                radius: 0.0,
                ..self
            },
        ]
    }

    fn toilet(self) -> [Self; 3] {
        let width = self.quad.size.x;
        [
            Self {
                top: self.at_height(0.39),
                ..self.part(Kind::ToiletPedestal, vec2(0.0, 0.04), vec2(0.49, 0.63), width * 0.20)
            },
            Self {
                base: self.at_height(0.30),
                top: self.at_height(0.56),
                ..self.part(self.kind, vec2(0.0, 0.11), vec2(0.94, 0.76), width * 0.43)
            },
            Self {
                base: self.at_height(0.27),
                ..self.part(Kind::ToiletTank, vec2(0.0, -0.34), vec2(0.91, 0.32), 0.036)
            },
        ]
    }

    fn kettle(self) -> [Self; 2] {
        let q = self.quad;
        [
            Self {
                quad: Quad::new(q.point(Vec2::NEG_Y * 0.121), vec2(0.043, 0.087), q.axis),
                kind: Kind::KettleHandle,
                color: vec3(0.40, 0.37, 0.31),
                base: self.at_height(0.22),
                top: self.top - 0.003,
                radius: 0.019,
                ..self
            },
            self,
        ]
    }

    fn pedestal_sink(self) -> [Self; 2] {
        let rim = Self { base: self.top - 0.025, ..self };
        let offset = vec2(0.0, -0.063 / self.quad.size.y);
        [Self { top: rim.base + 0.003, ..self.part(Kind::SinkPedestal, offset, vec2(0.36, 0.44), 0.079) }, rim]
    }

    fn purifier_table(self) -> [Self; 2] {
        let lid = Self { base: self.top - 0.043 * HEIGHT_SCALE, ..self };
        let drum = Self {
            color: vec3(0.078, 0.081, 0.076),
            top: lid.base,
            ..self.part(Kind::PurifierDrum, Vec2::ZERO, Vec2::splat(0.96), self.radius * 0.96)
        };
        [drum, lid]
    }

    fn upright_purifier(self) -> [Self; 3] {
        let foot = |side| Self {
            top: self.base + 0.11 * HEIGHT_SCALE,
            ..self.part(Kind::PurifierLeg, vec2(0.0, side), vec2(1.24, 0.105), 0.010)
        };
        [foot(-0.38), foot(0.38), Self { base: self.base + 0.07 * HEIGHT_SCALE, ..self }]
    }

    pub fn parts(self) -> impl Iterator<Item = Self> {
        let parts: &[Self] = match self.kind {
            Kind::Bed => &self.bed(),
            Kind::Sofa => &self.sofa(),
            Kind::Chair => &self.desk_chair(),
            Kind::DiningChair => &self.dining_chair(),
            Kind::Kettle => &self.kettle(),
            Kind::PedestalSink => &self.pedestal_sink(),
            Kind::Toilet => &self.toilet(),
            Kind::Window => &self.window(),
            Kind::PurifierTable => &self.purifier_table(),
            Kind::StandingPurifier => &self.upright_purifier(),
            _ => &[self],
        };
        let mut storage = [self; 6];
        storage[..parts.len()].copy_from_slice(parts);
        storage.into_iter().take(parts.len())
    }

    pub const fn blocks_light(self) -> bool {
        (self.layer == WALL && !matches!(self.kind, Kind::Window | Kind::WallFace))
            || matches!(self.kind, Kind::Door | Kind::EntryDoor)
    }

    pub fn light_footprint(self) -> Quad {
        let q = self.quad;
        if matches!(self.kind, Kind::Door | Kind::EntryDoor) {
            // Allow for the seam against the jamb without thickening the leaf.
            let overlap = if self.kind == Kind::EntryDoor { 0.012 } else { 0.004 };
            Quad::new(q.center, q.size + vec2(overlap, 0.0), q.axis)
        } else {
            q
        }
    }

    pub const fn is_maple(self) -> bool {
        matches!(self.material, Material::Maple | Material::MapleHorizontal)
    }

    pub fn is_wood(self) -> bool {
        self.is_maple()
            || self.material == Material::Wood
                && matches!(
                    self.kind,
                    Kind::Door
                        | Kind::EntryDoor
                        | Kind::Workstation
                        | Kind::Table
                        | Kind::DiningChair
                        | Kind::DiningChairBack
                        | Kind::Cupboard
                        | Kind::Wardrobe
                        | Kind::DrawerUnit
                        | Kind::Vanity
                        | Kind::ShoeStorage
                        | Kind::Nightstand
                        | Kind::Dresser
                        | Kind::PurifierTable
                        | Kind::PurifierLeg
                )
    }

    pub fn distance(self, point: Vec2) -> f32 {
        let q = self.quad;
        if is_plant(self.kind) {
            Shape::circle(q.center, q.size.min_element() * 0.55).distance_at(point)
        } else {
            let distance = Shape::rounded_rect(q, self.radius).distance_at(point);
            if self.layer == RUG && distance > -0.011 && distance < FRINGE_REACH {
                fringe(q.local(point), q.size * 0.5, self.radius, distance)
            } else {
                distance
            }
        }
    }
}

const fn palette(material: Material) -> Vec3 {
    match material {
        Material::Carpet => vec3(0.67, 0.61, 0.53),
        Material::Floorboards => vec3(0.48, 0.35, 0.265),
        Material::Tile => vec3(0.187, 0.198, 0.211),
        Material::Paint => vec3(0.94, 0.90, 0.82),
        Material::Ceramic => vec3(0.85, 0.85, 0.80),
        Material::Maple | Material::MapleHorizontal => vec3(0.81, 0.69, 0.53),
        Material::Stone => vec3(0.24, 0.25, 0.25),
        Material::Metal => vec3(0.43, 0.49, 0.51),
        _ => vec3(0.62, 0.46, 0.31),
    }
}

pub fn coverage(distance: f32, pixel: f32) -> f32 {
    (0.5 - distance / pixel).clamp(0.0, 1.0)
}

pub fn wall_top(point: Vec2, pixel: f32, exterior: f32) -> Vec3 {
    let plaster = vec3(0.49, 0.435, 0.355);
    let mineral = grain(point, 6.0, pixel) * 0.11 + grain(point, 32.0, pixel) * 0.055;
    let stone = vec3(0.335, 0.323, 0.296) * (1.0 + mineral);
    plaster.lerp(stone, exterior)
}

pub(super) fn band(x: f32, width: f32, pixel: f32) -> f32 {
    coverage(x.abs() - width, pixel)
}

pub(super) fn hash(cell: Vec2) -> f32 {
    let mut p = (cell.xyx() * vec3(0.1031, 0.1030, 0.0973)).fract_gl();
    p += Vec3::splat(p.dot(p.yzx() + 33.33));
    ((p.x + p.y) * p.z).fract_gl()
}

pub(super) fn grain(point: Vec2, frequency: f32, pixel: f32) -> f32 {
    let filter = (1.0 - pixel * frequency * 1.5).clamp(0.0, 1.0);
    if filter <= 0.0 {
        return 0.0;
    }
    let p = point * frequency;
    let cell = p.floor();
    let f = p - cell;
    let w = f * f * (Vec2::splat(3.0) - f * 2.0);
    let a = hash(cell).lerp(hash(cell + Vec2::X), w.x);
    let b = hash(cell + Vec2::Y).lerp(hash(cell + Vec2::ONE), w.x);
    (a.lerp(b, w.y) - 0.5) * filter
}

pub fn floor_sample(mark: Mark, p: Vec2, lean: Vec2, pixel: f32) -> (Vec3, Vec4, f32) {
    match mark.material {
        Material::Floorboards => {
            let (albedo, sheen) = floorboards(mark.color, p, lean, pixel);
            (albedo, Vec4::ZERO, sheen)
        }
        Material::Tile => tile(mark.color, p, lean, pixel),
        Material::Carpet => (mark.color * pile(p, pixel, false), Vec4::ZERO, 0.0),
        _ => (mark.color, Vec4::ZERO, 0.0),
    }
}

pub(super) fn inset(point: Vec2, center: Vec2, size: Vec2, radius: f32, pixel: f32) -> f32 {
    coverage(Shape::rounded_rect(Quad::new(center, size, Vec2::X), radius).distance_at(point), pixel)
}

pub fn fixture_lens(radius: f32, emission: Vec3, distance: f32, pixel: f32) -> Vec3 {
    let rim_width = (pixel * 1.18).max(radius * 0.14).min(radius * 0.32);
    let bevel = coverage(distance + rim_width * 0.70, pixel);
    let opening = coverage(distance + rim_width * 1.42, pixel);
    let trim = vec3(0.068, 0.052, 0.035).lerp(vec3(0.34, 0.24, 0.14), bevel);
    let lens = vec3(0.30, 0.28, 0.24) + emission;
    trim.lerp(lens, opening)
}

pub fn radiator_flutes(along: f32, pixel: f32) -> f32 {
    let joint = ((along / 0.046 + 0.5).fract_gl() - 0.5) * 0.046;
    band(joint, 0.0025, pixel) * (1.0 - pixel * 31.0).max(0.0)
}

pub fn object_color(mark: Mark, point: Vec2, distance: f32, lean: Vec2, pixel: f32) -> (Vec4, Vec4) {
    let q = mark.quad;
    let p = q.local(point);
    if is_plant(mark.kind) {
        let size = q.size.min_element();
        let cap_sweep = lean * (WALL_TOP - mark.top);
        let from = mark.plant_clearance.xy() - cap_sweep.max(Vec2::ZERO);
        let to = mark.plant_clearance.zw() + cap_sweep.min(Vec2::ZERO);
        let clearance = (from.extend(to.x).extend(to.y) / size).max(Vec4::splat(0.08));
        return (paint_plant(mark.kind, mark.material, p / size, pixel / size, q.axis, clearance), Vec4::ZERO);
    }
    let uv = p / q.size;
    let rim = band(distance + 0.018, 0.006, pixel);
    let bevel = (1.0 + distance / 0.034).clamp(0.0, 1.0);
    let mut color = mark.color * (1.04 - uv.y * 0.14 - bevel * 0.24 + rim * 0.12);
    let mut finish = if mark.is_wood() {
        let pale = mark.is_maple();
        let (shade, varnish) = furniture(p + q.center * vec2(1.23, 0.79), q.axis, pale, pixel);
        let edge = coverage(distance + 0.0045, pixel);
        color = mark.color * shade * (0.91 + edge * 0.09);
        varnish
    } else {
        Vec4::ZERO
    };
    match mark.kind {
        Kind::PurifierTable => {
            let bevel = 1.0 - coverage(distance + 0.014, pixel);
            let edge_light = p.normalize_or_zero().dot(vec2(-0.49, -0.87));
            color *= 1.0 + bevel * (edge_light * 0.25 - 0.13);
        }
        Kind::AirMonitor => {
            let rim = inset(p, Vec2::ZERO, q.size * 0.84, 0.008, pixel);
            let grille = inset(p, vec2(0.0, -0.008), q.size * vec2(0.68, 0.40), 0.004, pixel);
            let slots = band(((p.x / 0.006 + 0.5).fract_gl() - 0.5) * 0.006, 0.0008, pixel);
            let window = inset(p, Vec2::Y * 0.017, q.size * vec2(0.52, 0.17), 0.003, pixel);
            color = color.lerp(mark.color * 1.12, rim).lerp(vec3(0.26, 0.28, 0.26), grille * slots);
            color = color.lerp(vec3(0.17, 0.22, 0.21), window);
        }
        Kind::Bed => color *= woven(p, pixel, 0.0072),
        Kind::BedPillow => {
            let puff = (1.0 + distance / 0.070).clamp(0.0, 1.0);
            let piping = band(distance + 0.010, 0.0018, pixel);
            color = mark.color * woven(p, pixel, 0.0072) * (1.04 - 0.26 * puff - 0.10 * piping);
        }
        Kind::Bedcover => {
            let strip =
                Shape::rounded_rect(Quad::new(q.size * vec2(0.0, 0.23), q.size * vec2(0.97, 0.234), Vec2::X), 0.037);
            let edge = strip.distance_at(p);
            let hem = band(edge + 0.008, 0.002, pixel);
            let cream = vec3(0.65, 0.58, 0.47) * knit(p, pixel) * (1.0 - hem * 0.095);
            let duvet = color * woven(p, pixel, 0.0082) * (1.0 - 0.10 * band(distance + 0.013, 0.0024, pixel));
            color = duvet.lerp(cream, coverage(edge, pixel)) * drape(uv);
        }
        Kind::Headboard => color *= woven(p, pixel, 0.0095),
        Kind::Sofa => color *= woven(p, pixel, 0.0096),
        Kind::SofaCushion | Kind::Ottoman => {
            let bevel = (1.0 + distance / 0.052).clamp(0.0, 1.0);
            let piping = band(distance + 0.009, 0.0018, pixel);
            color = mark.color * (1.03 - 0.16 * bevel - 0.13 * piping) * woven(p, pixel, 0.0096);
        }
        Kind::Pillow => {
            let puff = (1.0 + distance / (q.size.y * 0.48)).clamp(0.0, 1.0);
            let seam = band(distance + 0.011, 0.0017, pixel);
            let fabric = if mark.material == Material::Knit {
                color * vec3(0.67, 0.89, 0.95) * knit(p, pixel)
            } else {
                let fold = (p.x * 51.0 + p.y * 21.0).sin();
                let sheen = (0.16 - (uv.y + lean.dot(q.axis.perp()) * 0.32).abs()).max(0.0);
                color * woven(p, pixel, 0.0062) * (1.0 + sheen + fold * 0.08 * puff)
            };
            color = fabric * (1.12 - 0.32 * puff - 0.19 * seam);
        }
        Kind::Chair | Kind::DiningChair => {
            let seat = inset(p, q.size * vec2(0.0, 0.09), q.size * vec2(0.83, 0.70), 0.067, pixel);
            let fabric = if mark.kind == Kind::DiningChair { vec3(0.45, 0.43, 0.39) } else { color * 1.24 };
            color = (color * 0.70).lerp(fabric * woven(p, pixel, 0.0092), seat);
            if seat > 0.5 {
                finish = Vec4::ZERO;
            }
        }
        Kind::ChairBack => {
            let upholstery = inset(p, Vec2::ZERO, q.size * vec2(0.87, 0.75), 0.036, pixel);
            color = color.lerp(mark.color * 1.30 * woven(p, pixel, 0.0078), upholstery);
        }
        Kind::ChairFoot => {
            let length = q.size.min_element() * 0.41;
            let mut silhouette = p.length() - 0.048;
            for i in 0..5 {
                let spoke = Vec2::from_angle(i as f32 * 1.256_637 + 0.45) * length;
                silhouette = silhouette
                    .min(Shape::segment(Vec2::ZERO, spoke, 0.017).distance_at(p))
                    .min(Shape::circle(spoke, 0.027).distance_at(p));
            }
            return (color.extend(coverage(silhouette, pixel)), Vec4::ZERO);
        }
        Kind::Rug => {
            let hem = Shape::rounded_rect(q, mark.radius).distance_at(point);
            let binding = coverage(-hem - 0.014, pixel);
            let edge = band(hem + 0.011, 0.0014, pixel);
            let fibres = pile(p, pixel, true);
            let face = fibres * (1.0 - binding) + binding * woven(p, pixel, 0.006) * 0.88 - edge * 0.07;
            let yarn = 0.92 + 0.12 * coverage(distance + 0.002, pixel.max(0.006));
            color = mark.color * face.lerp(yarn, coverage(-hem, 0.008));
        }
        Kind::Bath | Kind::Sink | Kind::PedestalSink | Kind::Toilet => {
            (color, finish) = fixtures::ceramic(mark, p, distance, lean, pixel);
        }
        Kind::AirFryer | Kind::Kettle | Kind::Microwave | Kind::Toaster => {
            (color, finish) = fixtures::appliance_cap(mark, p, distance, pixel);
        }
        Kind::Shower => {
            let well = inset(p, Vec2::ZERO, (q.size - Vec2::splat(0.078)).max(q.size * 0.5), 0.034, pixel);
            color = color.lerp(vec3(0.50, 0.61, 0.60), well);
        }
        Kind::ToiletTank => {
            let button = Shape::circle(Vec2::ZERO, 0.018).distance_at(p);
            color = color.lerp(vec3(0.28, 0.36, 0.36), coverage(button, pixel));
        }
        Kind::Radiator => {
            let inset = coverage(distance + 0.014, pixel);
            color *= 1.0 - inset * radiator_flutes(p.x, pixel) * 0.23;
        }
        Kind::Boiler => color += Vec3::splat(0.09) * band(distance + 0.018, 0.0036, pixel),
        Kind::TowerFan => {
            let panel = inset(p, vec2(0.0, -0.018), vec2(0.075, 0.036), 0.013, pixel);
            let dial = Shape::circle(vec2(0.0, -0.018), 0.009).distance_at(p);
            let indicator = Shape::circle(vec2(0.023, -0.018), 0.003).distance_at(p);
            color = color.lerp(vec3(0.30, 0.34, 0.36), panel);
            color = color.lerp(vec3(0.69, 0.70, 0.69), coverage(dial, pixel));
            color = color.lerp(vec3(0.19, 0.42, 0.32), coverage(indicator, pixel));
        }
        Kind::DeskHeater => {
            let rim = band(distance + 0.009, 0.002, pixel);
            color += vec3(0.17, 0.18, 0.20) * rim;
        }
        Kind::DisplayShelf => {
            let recess = inset(p, Vec2::ZERO, q.size - vec2(0.039, 0.045), 0.009, pixel);
            let (grain, _) = furniture(p + q.center, q.axis, false, pixel);
            let shelf = vec3(0.22, 0.125, 0.069) * grain * (1.0 - 0.24 * (uv.y + 0.5));
            color = (color * grain * 1.48).lerp(shelf, recess);
            let divider = inset(p, vec2(0.048, 0.0), vec2(0.020, q.size.y - 0.046), 0.003, pixel);
            color = color.lerp(vec3(0.15, 0.083, 0.046), divider);
            let slot = ((p.x + 0.274) / 0.058).floor();
            if (0.0..5.0).contains(&slot) {
                let tint = match slot as u32 {
                    0 => vec3(0.17, 0.31, 0.29),
                    1 => vec3(0.42, 0.23, 0.14),
                    2 => vec3(0.53, 0.44, 0.29),
                    3 => vec3(0.19, 0.26, 0.35),
                    _ => vec3(0.36, 0.18, 0.20),
                };
                let x = (slot + 0.5) * 0.058 - 0.274;
                let length = 0.18 + 0.041 * hash(vec2(slot, 6.0));
                let book = inset(p, vec2(x, 0.111 - length * 0.5), vec2(0.051, length), 0.004, pixel);
                let headband = band(p.y - 0.088, 0.004, pixel);
                let paper = coverage(0.011 - (p.x - x), pixel) * coverage(p.y - 0.077, pixel);
                color = color.lerp(tint.lerp(vec3(0.58, 0.49, 0.37), (headband * 0.20 + paper * 0.65).min(1.0)), book);
            }
            let tray = inset(p, vec2(0.181, 0.007), vec2(0.165, 0.215), 0.025, pixel);
            let tray_inner = inset(p, vec2(0.181, 0.007), vec2(0.139, 0.189), 0.018, pixel);
            color = color.lerp(vec3(0.33, 0.22, 0.12).lerp(vec3(0.16, 0.103, 0.061), tray_inner), tray);
        }
        Kind::BlueBin | Kind::BlackBin => {
            let lip = band(distance + 0.006, 0.0028, pixel);
            let lid = inset(p, vec2(0.0, 0.003), q.size - vec2(0.026, 0.047), 0.020, pixel);
            let hinge = inset(p, vec2(0.0, -0.112), vec2(0.117, 0.027), 0.006, pixel);
            let grip = inset(p, vec2(0.0, 0.106), vec2(0.080, 0.024), 0.008, pixel);
            color = (color * (1.12 + 0.21 * lid + 0.64 * lip)).lerp(mark.color * 0.42, hinge.max(grip));
        }
        Kind::Oven => {
            let d = (p.abs() - q.size * 0.22).length();
            color += Vec3::splat(0.17) * band(d - 0.071, 0.007, pixel);
        }
        Kind::Workstation => {
            let mat = inset(p, q.size * vec2(0.0, 0.16), q.size * vec2(0.77, 0.51), 0.015, pixel);
            let stand = inset(p, vec2(-0.10, -0.17), vec2(0.22, 0.11), 0.025, pixel);
            let keyboard = inset(p, vec2(-0.095, 0.045), vec2(0.40, 0.125), 0.014, pixel);
            let mouse = inset(p, vec2(0.32, 0.066), vec2(0.066, 0.105), 0.031, pixel);
            let keys = inset(p, vec2(-0.095, 0.045), vec2(0.36, 0.093), 0.006, pixel);
            let grid = ((p + vec2(0.095, -0.045)) / vec2(0.023, 0.019)).fract_gl() - 0.5;
            let key_gap = band((grid.abs() * vec2(0.023, 0.019)).min_element(), 0.0012, pixel);
            color = color.lerp(vec3(0.32, 0.14, 0.10), mat);
            color = color.lerp(vec3(0.038, 0.046, 0.051), stand.max(keyboard).max(mouse));
            color = color.lerp(vec3(0.53, 0.49, 0.43), keys * (1.0 - key_gap));
            if mat.max(stand) > 0.5 {
                finish = Vec4::ZERO;
            }
        }
        _ => {}
    }
    (color.extend(1.0), finish)
}
