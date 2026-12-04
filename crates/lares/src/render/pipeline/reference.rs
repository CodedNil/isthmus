//! The GPU path-traced reference: paths accumulated into a floating-point image, a frame at a time.
use crate::{
    home::{Kind, Object},
    lighting::{Chart, path, solver::Lighting, volume},
    render::{
        Frame, Globals, Renderer,
        geometry::grid::{self, Grid, Query, Shape},
    },
};
use core::array::from_fn;
use isthmus::{Image, RenderError, Resident, SurfaceHandle, TextureFormat, prelude::*};
use isthmus_2d::Rect;
use std::{
    thread,
    time::{Duration, Instant},
};

/// The scene as the path tracer reads it, and the image paths accumulate in.
pub struct PathTracer {
    objects: Resident<Object>,
    shapes: Resident<Shape>,
    view: (Grid, Resident<u32>, Resident<u32>),
    light: (Grid, Resident<u32>, Resident<u32>),
    fixtures: Resident<u32>,
    walls: Resident<u32>,
    windows: Resident<u32>,
    window_walls: Resident<u32>,
    /// The renderer's light cache, which the second mode reads to score it against the paths.
    charts: Resident<Chart>,
    headers: Resident<u32>,
    layers: Resident<u32>,
    words: Resident<u32>,
    target: (SurfaceHandle, Image),
    size: [u32; 2],
    /// Paths accumulated so far.
    pub paths: u32,
}

impl PathTracer {
    pub fn new(
        gpu: &mut Renderer,
        objects: &[Object],
        bounds: (Vec3, Vec3),
        lighting: &Lighting,
        size: [u32; 2],
    ) -> Self {
        let baked = &lighting.baked;
        let (grid, cells, candidates) = grid::build(objects, bounds.0, bounds.1, Query::Eye);
        let indices =
            |keep: fn(&Object) -> bool| (0..objects.len() as u32).filter(|&i| keep(&objects[i as usize])).collect();
        let fixtures: Vec<u32> = indices(|item| item.is_light());
        let windows: Vec<u32> = indices(|item| item.kind == Kind::Window);
        // Each fixture's wall depths, so paths sample only fixtures that can reach them.
        let walls = volume::wall_maps(objects, (baked.light.0, &baked.light.1, &baked.light.2), &fixtures);
        Self {
            objects: gpu.resident(objects.to_vec()),
            shapes: gpu.resident(objects.iter().map(|&item| Shape::of(item)).collect()),
            view: (grid, gpu.resident(cells), gpu.resident(candidates)),
            light: (baked.light.0, gpu.resident(baked.light.1.clone()), gpu.resident(baked.light.2.clone())),
            fixtures: gpu.resident(fixtures),
            walls: gpu.resident(walls),
            window_walls: gpu.resident(volume::wall_maps(
                objects,
                (baked.light.0, &baked.light.1, &baked.light.2),
                &windows,
            )),
            windows: gpu.resident(windows),
            charts: gpu.resident(baked.charts.clone()),
            headers: gpu.resident(baked.headers.clone()),
            layers: gpu.resident(baked.layers.clone()),
            words: gpu.resident(lighting.words.clone()),
            target: gpu.add_image_format(size, TextureFormat::Rgba32Float),
            size,
            paths: 0,
        }
    }

    /// Takes the light cache's current words, for the cached mode.
    pub fn set_light(&mut self, words: &[u32]) {
        self.words.update(0..words.len(), |range| range.copy_from_slice(words));
    }

    /// Takes the fixtures' current emission, and starts accumulating afresh.
    pub fn restart(&mut self, gpu: &mut Renderer, objects: &[Object]) {
        self.objects.update(0..objects.len(), |range| range.copy_from_slice(objects));
        gpu.remove_surface(self.target.0);
        self.target = gpu.add_image_format(self.size, TextureFormat::Rgba32Float);
        self.paths = 0;
    }

    /// Adds one path through every pixel. The image is traced in bands of rows, each waited for, so the desktop
    /// keeps drawing in between; after each band the GPU rests so it is busy at most `duty` of the time. With
    /// `cached`, each pixel's surface is lit from the renderer's light cache instead of by paths.
    pub fn accumulate(
        &mut self,
        gpu: &mut Renderer,
        globals: Globals,
        duty: f32,
        cached: bool,
    ) -> Result<(), RenderError> {
        const BAND: u32 = 32;

        let size = Vec2::from_array(self.size.map(|value| value as f32));
        let objects: &[Object] = &self.objects;
        let shapes: &[Shape] = &self.shapes;
        let (view_grid, view_cells, view_candidates): (Grid, &[u32], &[u32]) =
            (self.view.0, &self.view.1, &self.view.2);
        let (grid, cells, candidates): (Grid, &[u32], &[u32]) = (self.light.0, &self.light.1, &self.light.2);
        let fixtures: &[u32] = &self.fixtures;
        let walls: &[u32] = &self.walls;
        let windows: &[u32] = &self.windows;
        let window_walls: &[u32] = &self.window_walls;
        let charts: &[Chart] = &self.charts;
        let headers: &[u32] = &self.headers;
        let layers: &[u32] = &self.layers;
        let words: &[u32] = &self.words;
        let mode: u32 = u32::from(cached);
        let round: u32 = self.paths;
        let mut top = 0;
        while top < self.size[1] {
            let bottom = (top + BAND).min(self.size[1]);
            let band = Rect::new(Vec2::new(0.0, top as f32), Vec2::new(size.x, bottom as f32));
            top += BAND;
            let started = Instant::now();
            gpu.render(|render| {
                render.surface("path", self.target.0, size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("path")
                        .format(TextureFormat::Rgba32Float)
                        .blend(Blend::Accumulate)
                        .with((
                            objects,
                            shapes,
                            view_grid,
                            view_cells,
                            view_candidates,
                            grid,
                            cells,
                            candidates,
                            fixtures,
                            walls,
                            windows,
                            window_walls,
                            charts,
                            headers,
                            layers,
                            words,
                            mode,
                            round,
                        ))
                        .bounds(band)
                        .paint(|frame, surface| {
                            let pixel = surface.pixel;
                            let index = pixel.y as u32 * frame.screen_size.x as u32 + pixel.x as u32;
                            path::radiance(
                                frame.globals,
                                objects,
                                shapes,
                                view_grid,
                                view_cells,
                                view_candidates,
                                grid,
                                cells,
                                candidates,
                                fixtures,
                                walls,
                                windows,
                                window_walls,
                                charts,
                                headers,
                                layers,
                                words,
                                mode,
                                pixel.floor(),
                                frame.screen_size,
                                index,
                                round,
                            )
                        });
                });
            })?;
            gpu.wait(Duration::from_secs(10))?;
            let busy = started.elapsed();
            thread::sleep(busy.mul_f32((1.0 - duty.clamp(0.05, 1.0)) / duty.clamp(0.05, 1.0)));
        }
        self.paths += 1;
        Ok(())
    }

    /// The mean of the paths so far, as linear RGB and coverage, one `[f32; 4]` per pixel.
    pub fn read(&self, gpu: &mut Renderer) -> Result<Vec<[f32; 4]>, RenderError> {
        let bytes = gpu.read_image(&self.target.1)?;
        let scale = 1.0 / self.paths.max(1) as f32;
        Ok(bytes
            .as_chunks::<16>()
            .0
            .iter()
            .map(|pixel| {
                from_fn(|channel| {
                    f32::from_le_bytes(pixel[channel * 4..channel * 4 + 4].try_into().unwrap_or_default()) * scale
                })
            })
            .collect())
    }
}
