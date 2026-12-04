//! The live renderer.
//!
//! Visibility is found in two coherent steps that share a depth buffer: one walk of the acceleration grid over
//! analytic surfaces, then one draw per model over its projected bounds, each marching only that model's SDF.
//! Shading then reads the light cache once per pixel, and edges gather three subpixel samples.
use crate::{
    home::{Kind, Object},
    lighting::{
        Chart,
        solver::Lighting,
        volume::{self, Field, Volume},
    },
    presence::Ghost,
    render::{
        Frame, Globals, Renderer,
        geometry::grid::{self, Grid, Shape},
        pipeline::ghosts,
    },
    scene::view,
};
use core::array::from_fn;
use isthmus::{Image, RenderError, Resident, SurfaceHandle, TextureFormat, prelude::*, spirv_std::arch::kill};
use isthmus_2d::Rect;
use std::{env, time::Instant};

/// Scene and lighting data that stays on the GPU; only what changes is uploaded again.
pub struct Resources {
    pub space: Grid,
    pub cells: Resident<u32>,
    pub candidates: Resident<u32>,
    pub objects: Resident<Object>,
    pub shapes: Resident<Shape>,
    pub charts: Resident<Chart>,
    pub headers: Resident<u32>,
    pub layers: Resident<u32>,
    pub light: Resident<u32>,
    /// The whole scene's grid, which the mirror's reflections walk.
    pub reflected: (Grid, Resident<u32>, Resident<u32>),
    /// Glass panes, which models seen through them are tinted by.
    pub glass: Resident<u32>,
    /// Distances to everything that casts shadows, sampled over the house, which shadow cones march through.
    pub field: Field,
    pub volume: Resident<u32>,
    /// Whether direct light is traced per pixel through the distance field (`LARES_CONE_SHADOWS=1`), rather than
    /// read from the light cache: more accurate, and for now far slower.
    pub cones: bool,
    /// The light fixtures, traced from every pixel.
    pub fixtures: Resident<u32>,
    /// How far walls stand from each fixture in every direction, so pixels skip lights walled off from them.
    pub walls: Resident<u32>,
    /// The models drawn over their projected bounds, and the mirror among them.
    models: Vec<u32>,
    mirror: Option<u32>,
}

impl Resources {
    pub fn new(gpu: &mut Renderer, objects: &[Object], lighting: &Lighting) -> Self {
        let baked = &lighting.baked;
        let glass = (0..objects.len() as u32).filter(|&i| objects[i as usize].kind == Kind::GlassPane).collect();
        let models: Vec<u32> = (0..objects.len() as u32)
            .filter(|&i| grid::procedural(objects[i as usize].kind) && objects[i as usize].kind != Kind::Mirror)
            .collect();
        let mirror = (0..objects.len() as u32).find(|&i| objects[i as usize].kind == Kind::Mirror);
        // The distance field and wall maps serve only the traced direct light.
        let cones = env::var("LARES_CONE_SHADOWS").is_ok_and(|value| value == "1");
        let started = Instant::now();
        let volume = if cones {
            Volume::build(objects, (baked.light.0, &baked.light.1, &baked.light.2), 0.04)
        } else {
            Volume { field: Field::default(), words: vec![0] }
        };
        tracing::debug!(megabytes = volume.words.len() * 4 / 1_000_000, "distance field in {:?}", started.elapsed());
        let fixtures: Vec<u32> = (0..objects.len() as u32).filter(|&i| objects[i as usize].is_light()).collect();
        let walls = if cones {
            volume::wall_maps(objects, (baked.light.0, &baked.light.1, &baked.light.2), &fixtures)
        } else {
            vec![0]
        };
        Self {
            space: baked.view.0,
            cells: gpu.resident(baked.view.1.clone()),
            candidates: gpu.resident(baked.view.2.clone()),
            objects: gpu.resident(objects.to_vec()),
            shapes: gpu.resident(objects.iter().map(|&item| Shape::of(item)).collect()),
            charts: gpu.resident(baked.charts.clone()),
            headers: gpu.resident(baked.headers.clone()),
            layers: gpu.resident(baked.layers.clone()),
            light: gpu.resident(lighting.words.clone()),
            glass: gpu.resident(glass),
            reflected: (baked.light.0, gpu.resident(baked.light.1.clone()), gpu.resident(baked.light.2.clone())),
            field: volume.field,
            volume: gpu.resident(volume.words),
            fixtures: gpu.resident(fixtures),
            cones,
            walls: gpu.resident(walls),
            models,
            mirror,
        }
    }

    /// Uploads objects that moved or changed emission.
    pub fn update_objects(&mut self, objects: &[Object]) {
        let changed = |a: &Object, b: &Object| {
            a.pos != b.pos
                || a.rotation != b.rotation
                || a.emission.to_bits() != b.emission.to_bits()
                || a.emission_color != b.emission_color
        };
        let first = self.objects.iter().zip(objects).position(|(a, b)| changed(a, b));
        let last = self.objects.iter().zip(objects).rposition(|(a, b)| changed(a, b));
        if let (Some(first), Some(last)) = (first, last) {
            self.objects.update(first..last + 1, |range| range.copy_from_slice(&objects[first..=last]));
            self.shapes.update(first..last + 1, |range| {
                for (shape, &item) in range.iter_mut().zip(&objects[first..=last]) {
                    *shape = Shape::of(item);
                }
            });
        }
    }

    /// Uploads freshly composed cache words.
    pub fn update_light(&mut self, words: &[u32]) {
        self.light.update(0..words.len(), |range| range.copy_from_slice(words));
    }

    /// Swaps the camera's grid, such as for one that also holds ceilings.
    pub fn set_grid(&mut self, gpu: &mut Renderer, (space, cells, candidates): (Grid, Vec<u32>, Vec<u32>)) {
        self.space = space;
        self.cells = gpu.resident(cells);
        self.candidates = gpu.resident(candidates);
    }
}

/// The screen rectangle an object's bounds project to, padded by two pixels, or `None` when it is off screen.
/// The corners of a shape's box, in world space.
fn corners(shape: Shape) -> [Vec3; 8] {
    from_fn(|corner| {
        let sign = vec3((corner & 1) as f32, ((corner >> 1) & 1) as f32, (corner >> 2) as f32) * 2.0 - 1.0;
        let local = shape.extent * sign;
        let (sin, cos) = (shape.rotation.x, shape.rotation.y);
        shape.pos + vec3(local.x * cos - local.y * sin, local.x * sin + local.y * cos, local.z)
    })
}

/// The screen rectangle points project to, padded by two pixels, or `None` when it is off screen.
fn project(globals: Globals, size: Vec2, points: &[Vec3]) -> Option<Rect> {
    let mut low = Vec2::splat(f32::MAX);
    let mut high = Vec2::splat(f32::MIN);
    for &point in points {
        let offset = point - globals.eye;
        let depth = offset.dot(globals.forward) / globals.forward.length_squared();
        // Bounds reaching behind the eye could cover any pixel.
        if depth <= 0.01 {
            return Some(Rect::new(Vec2::ZERO, size));
        }
        let ndc = vec2(
            offset.dot(globals.right) / (depth * globals.right.length_squared()),
            -offset.dot(globals.up) / (depth * globals.up.length_squared()),
        );
        let pixel = (ndc * 0.5 + 0.5) * size;
        low = low.min(pixel);
        high = high.max(pixel);
    }
    let low = (low - 2.0).max(Vec2::ZERO);
    let high = (high + 2.0).min(size);
    (low.x < high.x && low.y < high.y).then(|| Rect::new(low, high))
}

/// The screen rectangle an object's bounds project to, and the nearest depth any of it can be at.
fn projected(globals: Globals, size: Vec2, shape: Shape) -> Option<(Rect, f32)> {
    // No point of the box is nearer the eye than its nearest point, so neither is any depth a draw of it writes.
    let (sin, cos) = (shape.rotation.x, shape.rotation.y);
    let relative = globals.eye - shape.pos;
    let local = vec3(relative.x * cos + relative.y * sin, -relative.x * sin + relative.y * cos, relative.z);
    let gap = (local.abs() - shape.extent).max(Vec3::ZERO).length();
    let near = ((gap - 0.01).max(0.0) / view::DEPTH_RANGE).min(1.0);
    project(globals, size, &corners(shape)).map(|rect| (rect, near))
}

/// Where a model's mirror image shows inside the mirror's rectangle, for models in front of the mirror.
fn reflected(globals: Globals, size: Vec2, mirror: Shape, frame: Rect, shape: Shape) -> Option<Rect> {
    let normal = vec3(-mirror.rotation.x, mirror.rotation.y, 0.0);
    let plane = mirror.pos + normal * 0.012;
    let side = (globals.eye - plane).dot(normal).signum();
    if (shape.pos - plane).dot(normal) * side <= 0.0 || shape.pos.distance(plane) > 6.0 {
        return None;
    }
    let images = corners(shape).map(|point| point - normal * (2.0 * (point - plane).dot(normal)));
    let rect = project(globals, size, &images)?;
    let low = rect.min.max(frame.min);
    let high = rect.max.min(frame.max);
    (low.x < high.x && low.y < high.y).then(|| Rect::new(low, high))
}

/// The offscreen images for one view size: each pixel's first surface, three more for edge pixels, and the shaded
/// colour of the first.
pub struct View {
    records: [(SurfaceHandle, Image); 4],
    colors: (SurfaceHandle, Image),
    /// Light reflected by polished surfaces, traced in its own pass.
    reflections: (SurfaceHandle, Image),
    /// Direct light from fixtures and the sun, traced per pixel in its own pass.
    direct: (SurfaceHandle, Image),
    size: [u32; 2],
}

impl View {
    pub fn new(gpu: &mut Renderer, size: [u32; 2]) -> Self {
        Self {
            records: from_fn(|_| gpu.add_image_format(size, TextureFormat::Rgba32Float)),
            colors: gpu.add_image_format(size, TextureFormat::Rgba16Float),
            reflections: gpu.add_image_format(size, TextureFormat::Rgba16Float),
            direct: gpu.add_image_format(size, TextureFormat::Rgba32Float),
            size,
        }
    }

    pub const fn size(&self) -> [u32; 2] {
        self.size
    }

    pub fn resize(&mut self, gpu: &mut Renderer, size: [u32; 2]) {
        for record in &self.records {
            gpu.remove_surface(record.0);
        }
        gpu.remove_surface(self.colors.0);
        gpu.remove_surface(self.reflections.0);
        gpu.remove_surface(self.direct.0);
        *self = Self::new(gpu, size);
    }

    /// Records one complete frame into `output`.
    pub fn record(
        &self,
        gpu: &mut Renderer,
        globals: Globals,
        resources: &Resources,
        mirror: u32,
        people: &[Ghost],
        output: SurfaceHandle,
    ) -> Result<(), RenderError> {
        let size = Vec2::from_array(self.size.map(|value| value as f32));
        // Nearest first, so the depth test rejects what nearer models already hide.
        let mut models: Vec<(u32, Rect, f32)> = resources
            .models
            .iter()
            .filter_map(|&index| {
                projected(globals, size, resources.shapes[index as usize]).map(|(rect, near)| (index, rect, near))
            })
            .collect();
        models.sort_unstable_by(|a, b| a.2.total_cmp(&b.2));
        let mirror_rect = resources.mirror.and_then(|index| {
            projected(globals, size, resources.shapes[index as usize]).map(|(rect, near)| (index, rect, near))
        });
        let centres = &self.records[0].1;
        // Models in front of the mirror are drawn again where their mirror images show in it.
        let reflections: Vec<(u32, Rect)> = mirror_rect
            .map(|(index, frame, _)| {
                let mirror = resources.shapes[index as usize];
                let shapes = &resources.shapes;
                resources
                    .models
                    .iter()
                    .filter_map(|&model| {
                        reflected(globals, size, mirror, frame, shapes[model as usize]).map(|rect| (model, rect))
                    })
                    .collect()
            })
            .unwrap_or_default();
        gpu.render(|render| {
            for (sample, record) in self.records.iter().enumerate() {
                let name = if sample == 0 { "visibility" } else { "edge visibility" };
                render.surface(name, record.0, size, globals, |mut frame: Frame<'_>| {
                    // The first pass writes the centres, so it is handed another image it never reads.
                    let edges = if sample == 0 { &self.colors.1 } else { centres };
                    visibility(&mut frame, resources, edges, sample as u32, &models, mirror_rect, &reflections);
                });
            }
            render.surface("reflection", self.reflections.0, size, globals, |mut frame: Frame<'_>| {
                reflect(&mut frame, resources, centres, mirror);
            });
            if resources.cones {
                render.surface("direct", self.direct.0, size, globals, |mut frame: Frame<'_>| {
                    direct(&mut frame, resources, centres, mirror);
                });
            }
            render.surface("shade", self.colors.0, size, globals, |mut frame: Frame<'_>| {
                shade(&mut frame, resources, centres, &self.reflections.1, &self.direct.1, mirror);
            });
            render.surface("resolve", output, size, globals, |mut frame: Frame<'_>| {
                resolve(&mut frame, &self.records, &self.colors.1, people);
            });
        })
    }
}

/// Draws one visibility sample: the centre of every pixel for sample 0, otherwise a subpixel of edge pixels only.
fn visibility(
    frame: &mut Frame<'_>,
    resources: &Resources,
    centres: &Image,
    sample: u32,
    models: &[(u32, Rect, f32)],
    mirror: Option<(u32, Rect, f32)>,
    reflections: &[(u32, Rect)],
) {
    let space: Grid = resources.space;
    let cells: &[u32] = &resources.cells;
    let candidates: &[u32] = &resources.candidates;
    let shapes: &[Shape] = &resources.shapes;
    let glass: &[u32] = &resources.glass;
    let bounds = Rect::new(Vec2::ZERO, frame.screen_size);
    let first: bool = sample == 0;
    let offset: Vec2 = if first { Vec2::ZERO } else { view::subsample(sample - 1) };
    if first {
        frame
            .shader("analytic")
            .format(TextureFormat::Rgba32Float)
            .blend(Blend::Raw)
            .depth()
            .with((space, cells, candidates, shapes))
            .bounds(bounds)
            .paint(|frame, surface| {
                view::analytic(frame.globals, space, cells, candidates, shapes, surface.pixel, frame.screen_size)
            });
    } else {
        // Settles every pixel off an edge at the nearest depth, so later draws there are rejected before shading.
        frame
            .shader("edge mask")
            .format(TextureFormat::Rgba32Float)
            .blend(Blend::Raw)
            .depth()
            .with(centres)
            .bounds(bounds)
            .paint(|frame, surface| {
                if view::edge(centres, surface.pixel.as_ivec2(), frame.screen_size) {
                    kill();
                }
                (Vec4::ZERO, 0.0)
            });
        frame
            .shader("analytic edge")
            .format(TextureFormat::Rgba32Float)
            .blend(Blend::Raw)
            .depth()
            .with((shapes, centres, offset))
            .bounds(bounds)
            .paint(|frame, surface| {
                let texel = surface.pixel.as_ivec2();
                if !view::edge(centres, texel, frame.screen_size) {
                    kill();
                }
                let pixel = surface.pixel + offset * frame.pixel_size();
                view::analytic_edge(frame.globals, shapes, centres, texel, pixel, frame.screen_size)
            });
    }
    for &(model, rect, near) in models {
        let index: u32 = model;
        frame
            .shader("model")
            .format(TextureFormat::Rgba32Float)
            .blend(Blend::Raw)
            .depth()
            .with((shapes, glass, centres, index, first, offset))
            .near(near)
            .bounds(rect)
            .paint(|frame, surface| {
                let texel = surface.pixel.as_ivec2();
                let size = frame.screen_size;
                if !first && (!view::edge(centres, texel, size) || !view::nearby(centres, texel, size, index)) {
                    kill();
                }
                let pixel = surface.pixel + offset * frame.pixel_size();
                let (record, depth) = view::model(frame.globals, shapes, glass, index, pixel, frame.screen_size);
                if depth > 1.0 {
                    kill();
                }
                (record, depth)
            });
    }
    if let Some((model, rect, near)) = mirror {
        let index: u32 = model;
        let space: Grid = resources.reflected.0;
        let cells: &[u32] = &resources.reflected.1;
        let candidates: &[u32] = &resources.reflected.2;
        frame
            .shader("mirror")
            .format(TextureFormat::Rgba32Float)
            .blend(Blend::Raw)
            .depth()
            .with((space, cells, candidates, shapes, centres, index, first, offset))
            .near(near)
            .bounds(rect)
            .paint(|frame, surface| {
                let texel = surface.pixel.as_ivec2();
                let size = frame.screen_size;
                if !first && (!view::edge(centres, texel, size) || !view::nearby(centres, texel, size, index)) {
                    kill();
                }
                let pixel = surface.pixel + offset * frame.pixel_size();
                let globals = frame.globals;
                let (record, depth) =
                    view::mirror(globals, space, cells, candidates, shapes, index, pixel, frame.screen_size);
                if depth > 1.0 {
                    kill();
                }
                (record, depth)
            });
    }
    if let Some((mirror, ..)) = mirror {
        for &(model, rect) in reflections {
            let index: u32 = model;
            let surface: u32 = mirror;
            frame
                .shader("reflected model")
                .format(TextureFormat::Rgba32Float)
                .blend(Blend::Raw)
                .depth()
                .with((shapes, centres, index, surface, first, offset))
                .bounds(rect)
                .paint(|frame, fragment| {
                    let texel = fragment.pixel.as_ivec2();
                    let size = frame.screen_size;
                    if !first && (!view::edge(centres, texel, size) || !view::nearby(centres, texel, size, surface)) {
                        kill();
                    }
                    let pixel = fragment.pixel + offset * frame.pixel_size();
                    let (record, depth) = view::reflected_model(frame.globals, shapes, surface, index, pixel, size);
                    if depth > 1.0 {
                        kill();
                    }
                    (record, depth)
                });
        }
    }
}

/// Traces the reflection each polished surface shows, for [`shade`] to read.
fn reflect(frame: &mut Frame<'_>, resources: &Resources, records: &Image, mirror: u32) {
    let space: Grid = resources.reflected.0;
    let cells: &[u32] = &resources.reflected.1;
    let candidates: &[u32] = &resources.reflected.2;
    let shapes: &[Shape] = &resources.shapes;
    let objects: &[Object] = &resources.objects;
    let charts: &[Chart] = &resources.charts;
    let headers: &[u32] = &resources.headers;
    let layers: &[u32] = &resources.layers;
    let light: &[u32] = &resources.light;
    let bounds = Rect::new(Vec2::ZERO, frame.screen_size);
    frame
        .shader("reflection")
        .format(TextureFormat::Rgba16Float)
        .blend(Blend::Raw)
        .with((space, cells, candidates, shapes, objects, charts, headers, layers, light, records, mirror))
        .bounds(bounds)
        .paint(|frame, surface| {
            let globals = frame.globals;
            let hit = view::decode(globals, objects, mirror, records.texel(surface.pixel.as_ivec2()));
            view::reflection(globals, space, cells, candidates, shapes, objects, charts, headers, layers, light, hit)
        });
}

/// Shades each pixel's first surface into linear display colour.
fn shade(frame: &mut Frame<'_>, resources: &Resources, records: &Image, reflections: &Image, lit: &Image, mirror: u32) {
    let traced: u32 = u32::from(resources.cones);
    let objects: &[Object] = &resources.objects;
    let charts: &[Chart] = &resources.charts;
    let headers: &[u32] = &resources.headers;
    let layers: &[u32] = &resources.layers;
    let light: &[u32] = &resources.light;
    let bounds = Rect::new(Vec2::ZERO, frame.screen_size);
    frame
        .shader("shade")
        .format(TextureFormat::Rgba16Float)
        .blend(Blend::Raw)
        .with((objects, charts, headers, layers, light, records, reflections, lit, traced, mirror))
        .bounds(bounds)
        .paint(|frame, surface| {
            let globals = frame.globals;
            let texel = surface.pixel.as_ivec2();
            let hit = view::decode(globals, objects, mirror, records.texel(texel));
            let (reflection, direct) = (reflections.texel(texel), lit.texel(texel));
            let color = view::surface(
                globals, objects, charts, headers, layers, light, hit, reflection, direct, traced, frame.time,
            );
            color.powf(2.2).extend(1.0)
        });
}

/// Traces each pixel's direct light from fixtures and the sun, for [`shade`] to read.
fn direct(frame: &mut Frame<'_>, resources: &Resources, records: &Image, mirror: u32) {
    let objects: &[Object] = &resources.objects;
    let grid: Grid = resources.reflected.0;
    let cells: &[u32] = &resources.reflected.1;
    let candidates: &[u32] = &resources.reflected.2;
    let shapes: &[Shape] = &resources.shapes;
    let field: Field = resources.field;
    let volume: &[u32] = &resources.volume;
    let fixtures: &[u32] = &resources.fixtures;
    let walls: &[u32] = &resources.walls;
    let bounds = Rect::new(Vec2::ZERO, frame.screen_size);
    frame
        .shader("direct")
        .format(TextureFormat::Rgba32Float)
        .blend(Blend::Raw)
        .with((objects, grid, cells, candidates, shapes, field, volume, fixtures, walls, records, mirror))
        .bounds(bounds)
        .paint(|frame, surface| {
            let globals = frame.globals;
            let hit = view::decode(globals, objects, mirror, records.texel(surface.pixel.as_ivec2()));
            view::direct_light(globals, objects, grid, cells, candidates, shapes, field, volume, fixtures, walls, hit)
        });
}

/// Antialiases edges from their subpixel samples, composites people and encodes for display.
fn resolve(frame: &mut Frame<'_>, records: &[(SurfaceHandle, Image); 4], colors: &Image, people: &[Ghost]) {
    let centres: &Image = &records[0].1;
    let first: &Image = &records[1].1;
    let second: &Image = &records[2].1;
    let third: &Image = &records[3].1;
    let has_people: bool = !people.is_empty();
    let bounds = Rect::new(Vec2::ZERO, frame.screen_size);
    frame
        .shader("resolve")
        .blend(Blend::Replace)
        .with((centres, first, second, third, colors, people, has_people))
        .bounds(bounds)
        .paint(|frame, surface| {
            let globals = frame.globals;
            let texel = surface.pixel.as_ivec2();
            let size = frame.screen_size;
            let mut linear = colors.texel(texel).truncate();
            if view::edge(centres, texel, size) {
                linear += view::sample_color(globals, centres, colors, texel, size, first.texel(texel));
                linear += view::sample_color(globals, centres, colors, texel, size, second.texel(texel));
                linear += view::sample_color(globals, centres, colors, texel, size, third.texel(texel));
                linear *= 0.25;
            }
            if !has_people {
                return linear.powf(1.0 / 2.2).extend(1.0);
            }
            let ndc = surface.pixel / size * 2.0 - 1.0;
            let ray = (globals.forward + globals.right * ndc.x - globals.up * ndc.y).normalize();
            let record = centres.texel(texel);
            let height = if record.w < 0.0 { 0.0 } else { record.z };
            let color = ghosts::composite(linear, people, globals.eye, ray, height, globals.pixel_angle);
            color.powf(1.0 / 2.2).extend(1.0)
        });
}
