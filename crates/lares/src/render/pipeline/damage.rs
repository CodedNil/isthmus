//! Dependencies of the cached plan image during object motion.
use super::{
    Perspective, Rect,
    illumination::{CONTACT_REACH, Map, Slice, TEXEL, TILE, load},
};
use isthmus_2d::prelude::*;

pub(super) const BLOCK: u32 = 16;

#[derive(Clone, Copy, ShaderData)]
pub(super) struct Bin {
    pub geometry: u32,
    pub shadows: u32,
    pub curved: Rect,
}

pub(super) fn changed(
    map: Map,
    camera: Perspective,
    screen: Rect,
    pixel_scale: f32,
    heights: Vec2,
    movers: u32,
    dependencies: Slice<'_, Bin>,
    previous: &Image,
    current: &Image,
) -> bool {
    let (a, da, pixel) = camera.sightline(screen.min);
    let (b, db, _) = camera.sightline(screen.max);
    let ground = Rect::new(a.min(b), a.max(b));
    let (first, end) = cells(map, ground);
    let mut curved = Rect::EMPTY;
    for y in first.y..=end.y {
        for x in first.x..=end.x {
            let bin = load(dependencies, (y * map.tiles.x + x) as usize);
            if bin.geometry & movers != 0 {
                return true;
            }
            curved = curved.union(bin.curved);
        }
    }
    let low = Rect::new((a - da * heights.x).min(b - db * heights.x), (a - da * heights.x).max(b - db * heights.x));
    let high = Rect::new((a - da * heights.y).min(b - db * heights.y), (a - da * heights.y).max(b - db * heights.y));
    // The planar side shader admits a half-pixel past a face, tested only for
    // ray slopes >= 0.002. Curved sides use a minimum slope of 0.12 and wall
    // receivers are offset 0.014 m away from the face.
    let lean = da.abs().max(db.abs()).length();
    // Rounded faces use the front intersection, even when it lies above the
    // object's cap. Their indexed footprints bound those receivers directly.
    let aa = pixel * pixel_scale;
    let receiver = low.union(high).expanded(0.015 + aa * 250.0 * lean).union(curved.expanded(0.015 + aa));

    if cfg!(not(feature = "android")) && affected(map, receiver, dependencies, movers, true) {
        return true;
    }
    // Visibility rays travel at most 1.5 probe cells in either axis. Include
    // the adjacent cells for bilinear fetches and the offset of thin surfaces.
    let neighborhood = receiver.expanded((2.7 * TEXEL).max(CONTACT_REACH));
    if affected(map, neighborhood, dependencies, movers, false) {
        return true;
    }
    let last = map.probes.as_ivec2() - IVec2::ONE;
    let first = ((neighborhood.min - map.origin) / TEXEL).floor().as_ivec2().clamp(IVec2::ZERO, last);
    let end = ((neighborhood.max - map.origin) / TEXEL).floor().as_ivec2().clamp(IVec2::ZERO, last);
    for y in first.y..=end.y {
        for x in first.x..=end.x {
            let cell = ivec2(x, y);
            if previous.texel(cell) != current.texel(cell) {
                return true;
            }
        }
    }
    false
}

fn affected(map: Map, world: Rect, dependencies: Slice<'_, Bin>, movers: u32, shadows: bool) -> bool {
    if movers == 0 {
        return false;
    }
    let (first, end) = cells(map, world);
    for y in first.y..=end.y {
        for x in first.x..=end.x {
            let dependencies = load(dependencies, (y * map.tiles.x + x) as usize);
            let flags = if shadows { dependencies.shadows } else { dependencies.geometry };
            if flags & movers != 0 {
                return true;
            }
        }
    }
    false
}

fn cells(map: Map, bounds: Rect) -> (UVec2, UVec2) {
    let last = (map.tiles - 1).as_vec2();
    let first = ((bounds.min - map.origin) / TILE).clamp(Vec2::ZERO, last).as_uvec2();
    let end = ((bounds.max - map.origin) / TILE).clamp(Vec2::ZERO, last).as_uvec2();
    (first, end)
}
