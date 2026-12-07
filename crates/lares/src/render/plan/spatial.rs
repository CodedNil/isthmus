//! Tile lists for both visible marks and their world-space occluders.
use crate::render::{
    Renderer,
    light::illumination::{Map, TILE},
};
use isthmus::Resident;
use isthmus_2d::prelude::*;

pub(super) struct Spatial<T: ShaderData> {
    pub(super) items: Resident<T>,
    pub(super) tiles: Resident<u32>,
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
        // The prefix contains ranges into the same buffer, followed by each tile's indices.
        let mut tiles = vec![0; tile_contents.len() * 2];
        for (tile, contents) in tile_contents.into_iter().enumerate() {
            tiles[tile * 2] = tiles.len() as u32;
            tiles.extend(contents);
            tiles[tile * 2 + 1] = tiles.len() as u32;
        }
        Self { items: renderer.resident(items), tiles: renderer.resident(tiles) }
    }
}
