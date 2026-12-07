//! Tile lists for both visible marks and their world-space occluders.
use crate::render::{
    Renderer,
    light::illumination::{Map, TILE},
};
use isthmus::{Resident, prelude::*};
use isthmus_2d::Rect;

pub(super) struct Spatial<T: ShaderData> {
    pub(super) items: Resident<T>,
    pub(super) bins: Resident<UVec2>,
    pub(super) indices: Resident<u32>,
}

impl<T: ShaderData> Spatial<T> {
    pub(super) fn new(renderer: &mut Renderer, map: Map, objects: impl Iterator<Item = (T, Rect)>) -> Self {
        let mut items = Vec::new();
        let mut tile_contents = vec![Vec::new(); (map.tiles.x * map.tiles.y) as usize];
        let tile = |p: Vec2| ((p - map.origin) / TILE).as_uvec2().min(map.tiles - 1);
        for (item, bounds) in objects {
            let index = items.len() as u32;
            let (min, max) = (tile(bounds.min), tile(bounds.max));
            for y in min.y..=max.y {
                for x in min.x..=max.x {
                    tile_contents[(y * map.tiles.x + x) as usize].push(index);
                }
            }
            items.push(item);
        }
        let mut indices = Vec::new();
        let bins = tile_contents
            .into_iter()
            .map(|tile| {
                let start = indices.len() as u32;
                indices.extend(tile);
                uvec2(start, indices.len() as u32)
            })
            .collect();
        Self { items: renderer.resident(items), bins: renderer.resident(bins), indices: renderer.resident(indices) }
    }
}
