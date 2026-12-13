//! Room hover wash and tracked occupants, drawn over the lit plan.
use super::{Frame, Overlays, smooth};
use crate::{
    client::presence::Ghost,
    floor_plan::model::Kind,
    render::{
        geometry::camera::Perspective,
        light::illumination::{Grid, Map},
        scene::Scene,
        surface::{HEIGHT_SCALE, Layer, Mark, coverage, projection},
    },
};
use core::array;
use isthmus_2d::prelude::*;

pub fn rooms(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, overlays: &Overlays) {
    for (room, glow) in scene.rooms.iter().zip(overlays.room_glow).filter(|(_, glow)| *glow > 0.0) {
        let outline: &[Vec2] = &room.rounded;
        let strength: f32 = smooth(glow);
        let bounds = camera.project_rect(room.bounds, 0.0).expanded(7.0);
        frame.shader("room hover wash").with((outline, strength)).bounds(bounds).paint(|frame, surface| {
            let (point, _, pixel) = frame.globals.camera.sightline(surface.pixel);
            let mut nearest = f32::MAX;
            let mut inside = false;
            for index in 1..outline.len() {
                let start = outline[index - 1];
                let end = outline[index];
                nearest = nearest.min(Shape::segment(start, end, 0.0).distance_at(point));
                if (start.y > point.y) != (end.y > point.y) {
                    let x = start.x + (point.y - start.y) * (end.x - start.x) / (end.y - start.y);
                    inside = inside != (x > point.x);
                }
            }
            let distance = nearest / pixel;
            let halo = (1.0 - distance / (3.0 + strength * 6.0)).clamp(0.0, 1.0);
            let line = coverage(distance - 0.45, 1.0) * 0.10;
            let wash = if inside {
                let inner = (1.0 - distance / (8.0 + strength * 28.0)).clamp(0.0, 1.0);
                0.042 + inner * inner * 0.038
            } else {
                0.0
            };
            vec3(0.79, 0.96, 0.90).extend((wash + line + halo * halo * 0.075) * strength)
        });
    }
}

// Poses use metres across the shoulders, along the heading and above the support surface.
const STANDING: [Vec3; 8] = [
    vec3(0.0, 0.03, 1.61),    // Head
    vec3(0.16, -0.09, 1.39),  // Shoulder
    vec3(0.105, -0.12, 0.91), // Hip
    vec3(0.22, -0.02, 1.11),  // Elbow
    vec3(0.20, 0.09, 0.89),   // Hand
    vec3(0.12, 0.01, 0.49),   // Knee
    vec3(0.14, -0.02, 0.10),  // Ankle
    vec3(0.15, 0.18, 0.06),   // Toe
];
const SITTING: [Vec3; 8] = [
    vec3(0.0, -0.10, 0.72),
    vec3(0.16, -0.13, 0.51),
    vec3(0.092, -0.12, 0.06),
    vec3(0.21, -0.015, 0.28),
    vec3(0.14, 0.22, 0.24),
    vec3(0.115, 0.24, -0.04),
    vec3(0.12, 0.30, -0.34),
    vec3(0.12, 0.44, -0.38),
];
const LYING: [Vec3; 8] = [
    vec3(0.0, -0.69, 0.13),
    vec3(0.16, -0.49, 0.13),
    vec3(0.105, -0.06, 0.13),
    vec3(0.22, -0.18, 0.11),
    vec3(0.18, 0.10, 0.09),
    vec3(0.12, 0.36, 0.10),
    vec3(0.095, 0.71, 0.07),
    vec3(0.105, 0.78, 0.09),
];

#[derive(Clone, Copy, ShaderData)]
struct BodyPart {
    start: Vec2,
    end: Vec2,
    radii: Vec2,
    heights: Vec2,
    depth: Vec2,
    light: f32,
}

impl BodyPart {
    fn sample(self, point: Vec2) -> Vec2 {
        let axis = self.end - self.start;
        let t = ((point - self.start).dot(axis) / axis.length_squared().max(0.001)).clamp(0.0, 1.0);
        let radius = self.radii.x + (self.radii.y - self.radii.x) * t;
        let across = (point - self.start - axis * t).length();
        let dome = (1.0 - (across / radius) * (across / radius)).max(0.0).sqrt();
        vec2(across - radius, self.heights.x.lerp(self.heights.y, t) + self.depth.x.lerp(self.depth.y, t) * dome)
    }
}

fn support(scene: &Scene, position: Vec2, lying: bool) -> Option<Mark> {
    scene
        .objects
        .iter()
        .filter(|item| match item.kind {
            Kind::Bed | Kind::Sofa | Kind::Ottoman => true,
            Kind::Chair | Kind::DiningChair => !lying,
            _ => false,
        })
        .flat_map(|&item| Mark::new(item, Layer::Furniture).parts())
        .filter(|part| match part.kind {
            Kind::Bedcover | Kind::BedPillow | Kind::Ottoman | Kind::Chair | Kind::DiningChair => true,
            // The seat cushions share a height, below the arms and back.
            Kind::SofaCushion => part.quad.size.x > part.quad.size.y * 0.7 && part.quad.size.y > part.quad.size.x * 0.6,
            _ => false,
        })
        .filter(|part| part.distance(position) <= 0.06)
        .max_by(|a, b| a.top.total_cmp(&b.top))
}

fn silhouette(person: Ghost, scene: &Scene, camera: Perspective) -> [BodyPart; 16] {
    let pose = person.pose;
    let lying = pose.y > pose.x;
    let furniture = (pose.max_element() > 0.005).then(|| support(scene, person.position, lying)).flatten();
    // With no learned heading, the supporting furniture gives the drawing a natural alignment.
    let forward = person.facing.or_else(|| furniture.map(|part| part.quad.axis.perp())).unwrap_or(Vec2::Y);
    let side = forward.perp();
    let support = furniture.map(|part| part.top / HEIGHT_SCALE);
    let sitting_height = support.unwrap_or(0.43);
    let lying_height = support.unwrap_or(0.0);
    let standing_height = person.height_bounds.map_or(1.72, |bounds| bounds.y.clamp(1.38, 1.98)) / 1.72;
    let joint = |index: usize, mirror: f32| {
        let standing = STANDING[index] * vec3(1.0, 1.0, standing_height);
        let seated = SITTING[index] + Vec3::Z * sitting_height;
        let flat = LYING[index] + Vec3::Z * lying_height;
        let point = standing + (seated - standing) * pose.x + (flat - standing) * pose.y;
        let at = person.position + side * (point.x * mirror) + forward * point.y;
        let height = point.z.max(0.04) * HEIGHT_SCALE;
        let (at, scale) = camera.project(at, height);
        at.extend(scale).extend(height)
    };
    let left: [Vec4; 8] = array::from_fn(|index| joint(index, -1.0));
    let right: [Vec4; 8] = array::from_fn(|index| joint(index, 1.0));
    let part = |a: Vec4, b: Vec4, ra, rb, light| BodyPart {
        start: a.xy(),
        end: b.xy(),
        radii: vec2(a.z * ra, b.z * rb).max(Vec2::splat(0.8)),
        heights: vec2(a.w, b.w),
        depth: vec2(ra, rb) * HEIGHT_SCALE,
        light,
    };
    let head = left[0];
    let shoulders = left[1].midpoint(right[1]);
    let hips = left[2].midpoint(right[2]);
    [
        part(hips, shoulders, 0.125, 0.13, 0.66),
        part(left[1], right[1], 0.065, 0.065, 0.77),
        part(shoulders, head, 0.073, 0.071, 0.67),
        part(head, head, 0.087, 0.087, 0.96),
        part(left[1], left[3], 0.056, 0.043, 0.57),
        part(left[3], left[4], 0.044, 0.036, 0.63),
        part(right[1], right[3], 0.056, 0.043, 0.62),
        part(right[3], right[4], 0.044, 0.036, 0.72),
        part(left[2], left[5], 0.078, 0.053, 0.50),
        part(left[5], left[6], 0.053, 0.036, 0.48),
        part(left[6], left[7], 0.041, 0.036, 0.59),
        part(right[2], right[5], 0.078, 0.053, 0.55),
        part(right[5], right[6], 0.053, 0.036, 0.54),
        part(right[6], right[7], 0.041, 0.036, 0.65),
        part(left[2], right[2], 0.095, 0.095, 0.57),
        part(head, head, 0.060, 0.060, 1.0),
    ]
}

fn furniture_depth(map: Map, geometry: Grid<'_, Mark>, (point, lean, pixel): (Vec2, Vec2, f32)) -> Vec2 {
    let range = geometry.range(map.tile(point));
    let mut nearest = Vec2::ZERO;
    for offset in range.x..range.y {
        let mark = geometry.item(offset);
        if mark.top <= nearest.x
            || !mark.solid
            || mark.kind == Kind::GlassPane
            || mark.kind == Kind::Lamp
            || mark.kind == Kind::WallFace
        {
            continue;
        }
        let hit = projection::occlusion(mark, point, lean, pixel);
        if hit.y > 0.0 && hit.x > nearest.x {
            nearest = hit;
        }
    }
    nearest
}

pub fn people(
    frame: &mut Frame<'_>,
    scene: &Scene,
    camera: Perspective,
    people: &[Ghost],
    map: Map,
    marks: &[Mark],
    tiles: &[u32],
) {
    for &person in people {
        let parts: [BodyPart; 16] = silhouette(person, scene, camera);
        let bounds = parts.iter().fold(Rect::EMPTY, |bounds, part| {
            let rect = Rect::new(part.start.min(part.end), part.start.max(part.end));
            bounds.union(rect.expanded(part.radii.max_element() + 3.0))
        });
        let opacity: f32 = person.opacity;
        frame.shader("presence silhouette").with((parts, opacity, map, marks, tiles)).bounds(bounds).paint(
            |frame, surface| {
                let geometry = Grid::new(marks, tiles);
                let furniture = furniture_depth(map, geometry, frame.globals.camera.sightline(surface.pixel));
                let mut fill: f32 = 0.0;
                let mut edge: f32 = 0.0;
                let mut closest = -1.0;
                let mut tone: f32 = 0.0;
                let mut index = 0;
                while index < parts.len() {
                    let part = parts[index];
                    let sample = part.sample(surface.pixel);
                    let visible = if sample.y > furniture.x + 0.001 { 1.0 } else { 1.0 - furniture.y };
                    let body = coverage(sample.x, 1.0) * visible;
                    fill = fill.max(body);
                    edge = edge.max(coverage(sample.x - 1.0, 1.0) * visible);
                    if body > 0.10 && sample.y > closest {
                        closest = sample.y;
                        tone = part.light;
                    }
                    index += 1;
                }
                let outline = (edge - fill).max(0.0);
                let tint = vec3(0.13, 0.36, 0.34).lerp(vec3(0.72, 1.0, 0.92), tone);
                tint.lerp(vec3(0.72, 1.0, 0.94), outline).extend(opacity * (fill * 0.76 + outline * 0.86))
            },
        );
    }
}

pub fn calibration_mark(frame: &mut Frame<'_>, center: Vec2, radius: f32, tint: Vec4) {
    frame
        .shader("calibration marker")
        .with((center, radius, tint))
        .bounds(Rect::from_center_size(center, Vec2::splat(radius * 2.0 + 7.0)))
        .paint(|_, surface| {
            let distance = (surface.pixel - center).length();
            let outer = coverage(distance - radius - 1.6, 1.0);
            let ring = coverage(distance - radius, 1.0);
            let inside = coverage(distance - radius + 2.8, 1.0);
            let center = coverage(distance - radius * 0.44, 1.0);
            let dark = vec3(0.08, 0.10, 0.11);
            dark.lerp(tint.truncate(), (ring - inside + center).min(1.0)).extend(outer * tint.w)
        });
}
