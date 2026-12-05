//! 2D light transport in metres. The same SDF silhouettes drive visibility and color bleeding.
use super::style::Mark;
use core::f32::consts::TAU;
use isthmus::prelude::*;
use isthmus_2d::{Sdf as _, Shape};

pub const TEXEL: f32 = 0.042;
pub const REACH: f32 = 0.52;
pub const TILE: f32 = 0.48;

#[derive(Clone, Copy, ShaderData)]
pub struct Map {
    pub origin: Vec2,
    pub size: Vec2,
    pub tiles: UVec2,
}

impl Map {
    pub fn uv(self, point: Vec2) -> Vec2 {
        (point - self.origin) / self.size
    }

    pub fn tile(self, point: Vec2) -> u32 {
        let offset = (point - self.origin) / TILE;
        if offset.min_element() < 0.0 || offset.x >= self.tiles.x as f32 || offset.y >= self.tiles.y as f32 {
            u32::MAX
        } else {
            let tile = offset.as_uvec2();
            tile.y * self.tiles.x + tile.x
        }
    }

    pub fn indices(self, bins: &[UVec2], point: Vec2) -> UVec2 {
        let tile = self.tile(point);
        if tile == u32::MAX { UVec2::ZERO } else { bins[tile as usize] }
    }
}

#[derive(Clone, Copy, ShaderData)]
pub struct Source {
    pub center: Vec2,
    /// Exterior normal for window apertures; zero for electric fixtures.
    pub outward: Vec2,
    pub half_width: f32,
    pub height: f32,
    pub half_height: f32,
    pub radius: f32,
    pub color: Vec3,
}

pub fn geometry(map: Map, point: Vec2, marks: &[Mark], bins: &[UVec2], indices: &[u32]) -> Vec4 {
    let range = map.indices(bins, point);
    let mut distance = REACH;
    let mut reflectance = Vec3::ZERO;
    for offset in range.x..range.y {
        let mark = marks[indices[offset as usize] as usize];
        if mark.blocks_light() {
            let contour = Shape::rectangle(mark.light_footprint()).distance_at(point);
            if contour < distance {
                distance = contour;
                reflectance = mark.color;
            }
        }
    }
    reflectance.extend(distance)
}

pub fn receiver(map: Map, field: &Image, point: Vec2) -> Vec2 {
    let distance = field.sample_raw(map.uv(point)).w;
    if distance >= TEXEL * 0.55 {
        return point;
    }
    // Sample surface illumination just outside the blocker, including for pixels on its plan silhouette.
    let dx = Vec2::X * (TEXEL * 0.75);
    let dy = Vec2::Y * (TEXEL * 0.75);
    let normal = vec2(
        field.sample_raw(map.uv(point + dx)).w - field.sample_raw(map.uv(point - dx)).w,
        field.sample_raw(map.uv(point + dy)).w - field.sample_raw(map.uv(point - dy)).w,
    );
    point + normal.normalize_or_zero() * (TEXEL * 0.65 - distance)
}

pub fn bounce(map: Map, field: &Image, incoming: &Image, direct: &Image, point: Vec2, phase: f32, prior: f32) -> Vec3 {
    let start = receiver(map, field, point);
    let normal = (start - point).normalize_or_zero();
    let mut reflected = Vec3::ZERO;
    // Uniform angular quadrature. A hit reads the prior pass on the incident side of the contour.
    for ray in 0..12 {
        let direction = Vec2::from_angle(ray as f32 * (TAU / 12.0) + phase);
        if direction.dot(normal) < 0.0 {
            continue;
        }
        let mut travel = TEXEL * 0.7;
        for _ in 0..22 {
            let sample = start + direction * travel;
            let hit = field.sample_raw(map.uv(sample));
            if hit.w <= TEXEL * 0.24 {
                let surface = field.sample_raw(map.uv(sample + direction * (TEXEL * 0.52)));
                let uv = map.uv(sample - direction * (TEXEL * 0.62));
                let irradiance = direct.sample_raw(uv).truncate() + incoming.sample_raw(uv).truncate() * prior;
                reflected += irradiance * surface.truncate() * (1.0 / (1.0 + travel * 0.55));
                break;
            }
            if travel >= 2.9 {
                break;
            }
            travel += (hit.w - TEXEL * 0.16).max(TEXEL * 0.42);
        }
    }
    reflected * (1.10 / 12.0)
}
