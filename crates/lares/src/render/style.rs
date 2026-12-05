//! The floor plan's silhouettes, materials and inset details.
use super::{
    cloth::{drape, fringe, knit, pile, woven},
    granite::tile,
    plants::{is_plant, paint_plant},
    wood::{floorboards, furniture},
};
use crate::{
    home::{Kind, Material, Object},
    render::WALL_THICKNESS,
};
use isthmus::prelude::*;
use isthmus_2d::{Quad, Sdf as _, Shape};

pub const FLOOR: u32 = 0;
pub const RUG: u32 = 1;
pub const FURNITURE: u32 = 2;
pub const WALL: u32 = 3;
pub const WALL_TOP: f32 = 0.47;
pub const WALL_COLOR: Vec3 = vec3(0.28, 0.25, 0.22);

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
            Kind::Downlight => Vec2::splat(0.077),
            Kind::Boiler | Kind::Lamp | Kind::SideTable | Kind::TowerFan => {
                Vec2::splat(item.size.truncate().min_element())
            }
            Kind::GlassPane => item.size.truncate().max(Vec2::splat(0.014)),
            _ => item.size.truncate().max(Vec2::splat(0.007)),
        };
        let color = match kind {
            Kind::Bed | Kind::Sofa | Kind::Ottoman => vec3(0.78, 0.74, 0.69),
            Kind::Headboard => vec3(0.64, 0.58, 0.55),
            Kind::Pillow => vec3(0.38, 0.54, 0.62),
            Kind::Rug => vec3(0.82, 0.80, 0.73),
            Kind::Chair | Kind::DisplayShelf | Kind::SideTable => vec3(0.22, 0.24, 0.24),
            Kind::TowerFan => vec3(0.91, 0.91, 0.87),
            Kind::Dresser | Kind::Nightstand => vec3(0.22, 0.19, 0.17),
            Kind::ShoeStorage => vec3(0.27, 0.31, 0.35),
            Kind::DeskMonitor => vec3(0.15, 0.20, 0.26),
            Kind::Workstation | Kind::Table | Kind::DiningChair => vec3(0.70, 0.50, 0.34),
            Kind::Bath | Kind::Shower | Kind::Toilet | Kind::Sink | Kind::Radiator => vec3(0.85, 0.89, 0.85),
            Kind::Boiler => vec3(0.64, 0.67, 0.71),
            Kind::Oven | Kind::Microwave | Kind::AirFryer | Kind::Kettle => vec3(0.29, 0.33, 0.35),
            Kind::GlassPane => vec3(0.44, 0.65, 0.69),
            Kind::Downlight | Kind::Lamp => vec3(0.80, 0.73, 0.61),
            _ => palette(item.material),
        };
        let solid = layer == WALL
            || matches!(kind, Kind::Door | Kind::EntryDoor)
            || (layer == FURNITURE
                && matches!(
                    kind,
                    Kind::Bed
                        | Kind::Headboard
                        | Kind::Sofa
                        | Kind::Ottoman
                        | Kind::Chair
                        | Kind::DiningChair
                        | Kind::Table
                        | Kind::SideTable
                        | Kind::Workstation
                        | Kind::DeskMonitor
                        | Kind::Wardrobe
                        | Kind::Dresser
                        | Kind::Vanity
                        | Kind::Fridge
                        | Kind::Boiler
                        | Kind::Cupboard
                        | Kind::DisplayShelf
                        | Kind::Box
                        | Kind::Toilet
                        | Kind::Shower
                        | Kind::GlassPane
                        | Kind::Sink
                        | Kind::Lamp
                        | Kind::TowerFan
                        | Kind::Bath
                        | Kind::Counter
                        | Kind::DrawerUnit
                        | Kind::Oven
                        | Kind::KitchenSink
                ));
        let height = |z: f32| (z * 0.19).clamp(0.0, 0.45);
        let (base, top) = if layer == WALL {
            (0.0, WALL_TOP)
        } else {
            match kind {
                Kind::EntryDoor => (0.0, 0.471),
                Kind::Downlight => (WALL_TOP + 0.005, WALL_TOP + 0.005),
                Kind::Shower => (0.0, 0.038),
                Kind::GlassPane => (
                    height(item.pos.z - item.size.z * 0.5).max(0.038),
                    ((item.pos.z + item.size.z * 0.5) * 0.195_4).clamp(0.038, 0.469),
                ),
                _ if layer == FLOOR || layer == RUG => (0.0, 0.003),
                _ => (height(item.pos.z - item.size.z * 0.5), height(item.pos.z + item.size.z * 0.5)),
            }
        };
        let radius = match kind {
            _ if layer == FLOOR || layer == WALL => 0.0,
            Kind::Boiler | Kind::Downlight | Kind::Lamp | Kind::SideTable | Kind::TowerFan => size.x * 0.5,
            Kind::Sofa | Kind::Ottoman | Kind::Chair | Kind::DiningChair | Kind::Bath => 0.095,
            Kind::Bed => 0.052,
            Kind::Pillow => 0.054,
            Kind::Door | Kind::EntryDoor | Kind::GlassPane => 0.0,
            Kind::DeskMonitor => 0.006,
            _ => 0.023,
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
            radius: radius.min(size.min_element() * 0.5),
            plant_clearance: Vec4::splat(f32::MAX),
        }
    }

    pub fn bed(self) -> [Self; 4] {
        let q = self.quad;
        let cover = Self {
            quad: Quad::new(q.point(Vec2::Y * (q.size.y * 0.126)), q.size * vec2(1.019, 0.766), q.axis),
            kind: Kind::Bedcover,
            color: BED_BLUE,
            base: (self.top - 0.038).max(self.base),
            top: self.top + 0.007,
            ..self
        };
        let pillow = |side: f32| Self {
            quad: Quad::new(q.point(q.size * vec2(side * 0.23, -0.380)), q.size * vec2(0.42, 0.173), q.axis),
            kind: Kind::BedPillow,
            color: vec3(0.78, 0.75, 0.71),
            radius: 0.062,
            base: self.top,
            top: self.top + 0.021,
            ..self
        };
        [self, cover, pillow(-1.0), pillow(1.0)]
    }

    pub fn sofa(self) -> [Self; 6] {
        let q = self.quad;
        let base_top = self.base + (self.top - self.base) * 0.40;
        let cushion = |center: Vec2, size: Vec2, height: f32, radius: f32, tint: f32| Self {
            quad: Quad::new(q.point(q.size * center), q.size * size, q.axis),
            kind: Kind::SofaCushion,
            radius,
            color: self.color * tint,
            base: base_top - 0.006,
            top: self.base + (self.top - self.base) * height,
            ..self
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

    pub fn desk_chair(self) -> [Self; 5] {
        let q = self.quad;
        let span = self.top - self.base;
        let foot = Self {
            kind: Kind::ChairFoot,
            color: self.color * 0.71,
            solid: false,
            top: self.base + span * 0.09,
            ..self
        };
        let seat = Self {
            quad: Quad::new(q.point(q.size * vec2(0.0, 0.065)), q.size * vec2(0.795, 0.70), q.axis),
            base: self.base + span * 0.28,
            top: self.base + span * 0.39,
            radius: 0.071,
            ..self
        };
        let back = Self {
            quad: Quad::new(q.point(q.size * vec2(0.0, -0.380)), q.size * vec2(0.805, 0.18), q.axis),
            kind: Kind::ChairBack,
            base: seat.top - 0.009,
            radius: 0.053,
            ..self
        };
        let arm = |side: f32| Self {
            quad: Quad::new(q.point(q.size * vec2(side * 0.444, 0.0)), q.size * vec2(0.107, 0.56), q.axis),
            kind: Kind::ChairArm,
            base: seat.top - 0.008,
            top: self.base + span * 0.48,
            radius: 0.024,
            ..self
        };
        [foot, seat, back, arm(-1.0), arm(1.0)]
    }

    pub fn dining_chair(self) -> [Self; 2] {
        let q = self.quad;
        let seat = Self {
            quad: Quad::new(q.point(q.size * vec2(0.0, 0.06)), q.size * vec2(1.0, 0.85), q.axis),
            top: self.base + (self.top - self.base) * 0.51,
            radius: 0.052,
            ..self
        };
        let back = Self {
            quad: Quad::new(q.point(q.size * vec2(0.0, -0.412)), q.size * vec2(0.96, 0.155), q.axis),
            kind: Kind::DiningChairBack,
            base: seat.top - 0.013,
            radius: 0.024,
            ..self
        };
        [seat, back]
    }

    /// Match the outward offset of the exterior wall and seat the glass on its shortened section.
    pub fn window(self) -> [Self; 2] {
        let q = self.quad;
        let center = q.center + q.axis.perp() * ((q.size.y - WALL_THICKNESS) * 0.5);
        let sill = Self {
            quad: Quad::new(center, q.size, q.axis),
            color: palette(Material::Paint) * palette(Material::Paint),
            layer: WALL,
            base: 0.0,
            top: self.base,
            solid: true,
            radius: 0.0,
            ..self
        };
        let pane = Self {
            quad: Quad::new(center, vec2(q.size.x, 0.018), q.axis),
            kind: Kind::GlassPane,
            top: WALL_TOP,
            solid: true,
            radius: 0.0,
            ..self
        };
        [sill, pane]
    }

    /// Separate the cistern, bowl and base while retaining the authored toilet footprint.
    pub fn toilet(self) -> [Self; 3] {
        let q = self.quad;
        let elevated = self.top - self.base;
        let bowl = Self {
            quad: Quad::new(q.point(vec2(0.0, q.size.y * 0.11)), q.size * vec2(0.94, 0.76), q.axis),
            radius: q.size.x * 0.43,
            base: self.base + elevated * 0.30,
            top: self.base + elevated * 0.56,
            ..self
        };
        let tank = Self {
            quad: Quad::new(q.point(vec2(0.0, -q.size.y * 0.34)), q.size * vec2(0.91, 0.32), q.axis),
            radius: 0.036,
            kind: Kind::ToiletTank,
            base: self.base + elevated * 0.27,
            ..self
        };
        let pedestal = Self {
            quad: Quad::new(q.point(vec2(0.0, q.size.y * 0.04)), q.size * vec2(0.49, 0.63), q.axis),
            radius: q.size.x * 0.20,
            kind: Kind::ToiletPedestal,
            top: self.base + elevated * 0.39,
            ..self
        };
        [pedestal, bowl, tank]
    }

    pub fn blocks_light(self) -> bool {
        (self.layer == WALL && self.kind != Kind::Window) || matches!(self.kind, Kind::Door | Kind::EntryDoor)
    }

    pub fn light_footprint(self) -> Quad {
        let q = self.quad;
        if matches!(self.kind, Kind::Door | Kind::EntryDoor) {
            // The leaf meets the jamb behind its visible edge.
            Quad::new(q.center, q.size + vec2(0.020, 0.014), q.axis)
        } else {
            q
        }
    }

    pub const fn is_maple(self) -> bool {
        matches!(self.material, Material::Maple | Material::MapleHorizontal)
    }

    pub const fn is_stone(self) -> bool {
        matches!(self.material, Material::Stone)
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
                        | Kind::KnifeBlock
                        | Kind::Vanity
                        | Kind::ShoeStorage
                        | Kind::Nightstand
                        | Kind::Dresser
                )
    }

    pub fn distance(self, point: Vec2) -> f32 {
        let q = self.quad;
        if is_plant(self.kind) {
            Shape::circle(q.center, q.size.min_element() * 0.55).distance_at(point)
        } else {
            let distance = Shape::rounded_rect(q, self.radius).distance_at(point);
            if self.layer == RUG && distance.abs() < 0.024 {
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

fn band(x: f32, width: f32, pixel: f32) -> f32 {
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

fn inset(point: Vec2, center: Vec2, size: Vec2, radius: f32, pixel: f32) -> f32 {
    coverage(Shape::rounded_rect(Quad::new(center, size, Vec2::X), radius).distance_at(point), pixel)
}

pub fn fixture(mark: Mark, distance: f32, pixel: f32) -> Vec3 {
    let rim_width = (pixel * 1.18).max(mark.radius * 0.14).min(mark.radius * 0.32);
    let bevel = coverage(distance + rim_width * 0.70, pixel);
    let opening = coverage(distance + rim_width * 1.42, pixel);
    let trim = vec3(0.068, 0.052, 0.035).lerp(vec3(0.34, 0.24, 0.14), bevel);
    let power = mark.emission.max_element().clamp(0.0, 1.0);
    let lens = vec3(0.30, 0.28, 0.24).lerp(vec3(0.95, 0.78, 0.52), power) + mark.emission * 0.20;
    trim.lerp(lens, opening)
}

pub fn object_color(mark: Mark, point: Vec2, distance: f32, lean: Vec2, pixel: f32) -> (Vec4, Vec4) {
    let q = mark.quad;
    let p = q.local(point);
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
        Kind::Bed => {
            color *= woven(p, pixel, 0.0072);
        }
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
        Kind::Headboard => {
            color *= woven(p, pixel, 0.0095);
        }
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
            let hem =
                if distance.abs() < 0.028 { Shape::rounded_rect(q, mark.radius).distance_at(point) } else { distance };
            let binding = coverage(-hem - 0.014, pixel);
            let edge = band(hem + 0.011, 0.0014, pixel);
            let fibres = pile(p, pixel, true);
            color = mark.color * (fibres * (1.0 - binding) + binding * woven(p, pixel, 0.006) * 0.88 - edge * 0.07);
        }
        Kind::Bath => {
            let well = Shape::rounded_rect(
                Quad::new(Vec2::ZERO, (q.size - vec2(0.15, 0.22)).max(q.size * 0.55), Vec2::X),
                0.13,
            );
            let d = well.distance_at(p);
            let basin = coverage(d, pixel);
            let slope = (-d / 0.17).clamp(0.0, 1.0);
            color = color.lerp(color * (0.48 + slope * 0.32), basin);
            let drain = Shape::circle(vec2(0.0, q.size.y * 0.26), 0.025).distance_at(p);
            color = color.lerp(vec3(0.22, 0.26, 0.27), coverage(drain, pixel));
        }
        Kind::Shower => {
            let well = inset(p, Vec2::ZERO, (q.size - Vec2::splat(0.078)).max(q.size * 0.5), 0.034, pixel);
            color = color.lerp(vec3(0.50, 0.61, 0.60), well);
        }
        Kind::Toilet => {
            let center = q.size * vec2(0.0, 0.05);
            let well = Shape::pill(Quad::new(center, q.size * vec2(0.81, 0.78), Vec2::X));
            let d = well.distance_at(p);
            color = color.lerp(color * 0.58, coverage(d, pixel));
            let water = inset(p, center + Vec2::Y * 0.015, q.size * vec2(0.52, 0.53), 0.13, pixel);
            color = color.lerp(vec3(0.25, 0.39, 0.42), water);
            color += Vec3::splat(0.12) * band(d + 0.015, 0.005, pixel);
        }
        Kind::ToiletTank => {
            let button = Shape::circle(Vec2::ZERO, 0.018).distance_at(p);
            color = color.lerp(vec3(0.28, 0.36, 0.36), coverage(button, pixel));
        }
        Kind::Door | Kind::EntryDoor => {
            let handle = Shape::pill(Quad::new(vec2(q.size.x * 0.39, 0.0), vec2(0.046, 0.025), Vec2::X));
            let metal = coverage(handle.distance_at(p), pixel);
            color = color.lerp(vec3(0.39, 0.38, 0.32), metal);
            if metal > 0.5 {
                finish = Vec4::ZERO;
            }
        }
        Kind::Boiler => {
            color += Vec3::splat(0.09) * band(distance + 0.018, 0.0036, pixel);
        }
        Kind::TowerFan => {
            let panel = inset(p, vec2(0.0, -0.018), vec2(0.075, 0.036), 0.013, pixel);
            let dial = Shape::circle(vec2(0.0, -0.018), 0.009).distance_at(p);
            let indicator = Shape::circle(vec2(0.023, -0.018), 0.003).distance_at(p);
            color = color.lerp(vec3(0.30, 0.34, 0.36), panel);
            color = color.lerp(vec3(0.69, 0.70, 0.69), coverage(dial, pixel));
            color = color.lerp(vec3(0.19, 0.42, 0.32), coverage(indicator, pixel));
        }
        Kind::KitchenSink | Kind::Sink => {
            let width = if mark.kind == Kind::KitchenSink { 0.35 } else { 0.75 };
            let bowl = inset(p, Vec2::ZERO, q.size * vec2(width, 0.72), 0.10, pixel);
            let basin = color * 0.50 + vec3(0.025, 0.054, 0.062);
            color = color.lerp(basin, bowl);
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
        _ if is_plant(mark.kind) => {
            let size = q.size.min_element();
            let cap_sweep = lean * (WALL_TOP - mark.top);
            let from = mark.plant_clearance.xy() - cap_sweep.max(Vec2::ZERO);
            let to = mark.plant_clearance.zw() + cap_sweep.min(Vec2::ZERO);
            let clearance = (from.extend(to.x).extend(to.y) / size).max(Vec4::splat(0.08));
            return (paint_plant(mark.kind, mark.material, p / size, pixel / size, q.axis, clearance), Vec4::ZERO);
        }
        _ => {}
    }
    (color.extend(1.0), finish)
}
