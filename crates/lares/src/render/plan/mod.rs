//! Screen-resolution direct lighting with a world-space cache for diffuse bounce light.
use super::{
    Frame, Globals, Renderer, layout,
    light::{
        illumination::{self, Blocker, Floor, Grid, Map, Source, TILE},
        photometry,
        shadows::{self, Lights},
    },
    motion::Mover,
    overlay::{Overlays, air_quality, airflow, badges, dimmer, forecast, heater, monitor, power, presence},
    scene::Scene,
    surface::{FLOOR, FURNITURE, HEIGHT_SCALE, Mark, RUG, WALL, plants::is_plant},
    weather::WeatherCondition,
};
use crate::{
    home::{Kind, Object},
    presence::Ghost,
};
use isthmus::{RenderError, Resident, SurfaceHandle};
use isthmus_2d::{install_fonts, prelude::*};
use paint::{background, shade};
use std::{ops::Range, sync::Once};

mod paint;

/// Items with a list of the ones in each tile: a range into the same buffer per tile, then their indices.
struct Spatial<T: ShaderData> {
    items: Resident<T>,
    tiles: Resident<u32>,
}

impl<T: ShaderData> Spatial<T> {
    fn new(renderer: &mut Renderer, map: Map, objects: impl Iterator<Item = (T, Rect)>) -> Self {
        let mut items = Vec::new();
        let mut contents = vec![Vec::new(); (map.tiles.x * map.tiles.y) as usize];
        let tile = |p: Vec2| ((p - map.origin) / TILE).as_uvec2().min(map.tiles - 1);
        for (item, bounds) in objects {
            let (min, max) = (tile(bounds.min), tile(bounds.max));
            for y in min.y..=max.y {
                for x in min.x..=max.x {
                    contents[(y * map.tiles.x + x) as usize].push(items.len() as u32);
                }
            }
            items.push(item);
        }
        let mut tiles = vec![0; contents.len() * 2];
        for (tile, contents) in contents.into_iter().enumerate() {
            tiles[tile * 2] = tiles.len() as u32;
            tiles.extend(contents);
            tiles[tile * 2 + 1] = tiles.len() as u32;
        }
        Self { items: renderer.resident(items), tiles: renderer.resident(tiles) }
    }
}

fn object_marks(item: Object, obstacles: &[Rect]) -> impl Iterator<Item = Mark> {
    let mut mark = Mark::new(item, if item.kind == Kind::Rug { RUG } else { FURNITURE });
    if is_plant(mark.kind) {
        let reach = mark.quad.size.min_element() * 0.55 + 0.07;
        mark.plant_clearance = layout::plant_clearance(mark.quad.center, reach, obstacles);
    }
    mark.parts()
}

fn blocker(mark: Mark) -> Option<Blocker> {
    let solid = mark.solid
        && mark.layer == FURNITURE
        && !matches!(mark.kind, Kind::GlassPane | Kind::Lamp | Kind::Bedcover | Kind::BedPillow)
        && mark.top - mark.base >= HEIGHT_SCALE * 0.045;
    (solid || mark.blocks_light()).then(|| {
        let quad = mark.light_footprint();
        Blocker {
            quad,
            radius: mark.radius.min(quad.size.min_element() * 0.5),
            heights: vec2(mark.base, mark.top) / HEIGHT_SCALE,
            albedo: illumination::reflectance(mark.color),
        }
    })
}

/// Encloses a moving object wherever it goes.
fn motion_bounds(quad: Quad, reach: Option<f32>) -> Rect {
    reach.map_or_else(
        || quad.into(),
        |reach| Rect::from_center_size(quad.center, Vec2::splat(quad.size.length() + 2.0 * reach)),
    )
}

fn sources(scene: &Scene) -> Vec<Source> {
    // IKEA TRÅDFRI GU10 colour and white spectrum. Keep the existing soft shadow radius.
    let (beam_exponent, peak) = photometry::spotlight(345.0, 40.0);
    scene
        .light_sources()
        .map(|item| {
            let (center, height) = (item.pos.truncate(), item.pos.z);
            if item.kind == Kind::Window {
                let outward = item.axis.perp();
                Source {
                    center: center - outward * 0.075,
                    outward,
                    half_width: item.size.x * 0.48,
                    height,
                    half_height: item.size.z * 0.48,
                    ..Source::default()
                }
            } else {
                // Expose the electric lighting for an indoor-adapted view.
                let color = item.emission_color * (item.emission * peak * 1.65);
                Source { center, height, radius: 0.22, beam_exponent, color, ..Source::default() }
            }
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
struct PlanStamp {
    globals: Globals,
    revisions: (u64, u64),
}

pub struct View {
    map: Map,
    mesh: Spatial<Mark>,
    floors: Resident<Floor>,
    /// Where the marks of the floors end, then those of the walls.
    architecture: UVec2,
    sources: Resident<Source>,
    paths: Resident<u32>,
    blockers: Spatial<Blocker>,
    /// The blocker for each mark.
    blocker_slots: Vec<Option<usize>>,
    probe_heights: (SurfaceHandle, Image),
    transport: (SurfaceHandle, Image),
    indirect: (SurfaceHandle, Image),
    plan: Option<(SurfaceHandle, Image)>,
    rendered_plan: Option<PlanStamp>,
    /// The objects that move or light up, as last drawn, and their marks.
    dynamic_objects: Vec<(usize, Object, Range<usize>)>,
}

impl View {
    pub fn new(gpu: &mut Renderer, scene: &Scene) -> Self {
        static PLAN_FONT: Once = Once::new();
        PLAN_FONT.call_once(|| {
            install_fonts([include_bytes!("../../../../cantus/assets/NotoSans-Variable.ttf").as_slice()]);
        });
        let pixels = ((scene.bounds.size() + 1.8) / illumination::TEXEL).ceil().as_uvec2();
        let size = pixels.as_vec2() * illumination::TEXEL;
        let map = Map {
            origin: scene.bounds.center() - size * 0.5,
            size,
            tiles: (size / TILE).ceil().as_uvec2(),
            probes: pixels,
        };
        let mut marks: Vec<_> = scene.floors.iter().map(|&item| (Mark::new(item, FLOOR), None)).collect();
        let floors = marks.iter().map(|(mark, _)| Floor {
            center: mark.quad.center,
            half: mark.quad.size * 0.5,
            reflectance: illumination::reflectance(mark.color),
        });
        let floors = gpu.resident(floors.collect());
        marks.extend(scene.walls.iter().map(|&item| (Mark::new(item, WALL), None)));
        let architecture = uvec2(floors.len() as u32, marks.len() as u32);
        marks.extend(scene.wall_faces.iter().map(|&item| (Mark::new(item, WALL), None)));
        let panes = scene.objects.iter().filter(|item| item.kind == Kind::Window);
        let panes = panes.map(|&item| Rect::from(Mark::new(item, FURNITURE).window()[1].quad));
        let obstacles: Vec<_> = scene.walls.iter().map(layout::footprint).chain(panes).collect();
        let mut order: Vec<_> = scene.objects.iter().copied().enumerate().collect();
        let top = |item: Object| item.pos.z + item.size.z * 0.5;
        order.sort_by(|a, b| top(a.1).total_cmp(&top(b.1)));
        let mut dynamic_objects = Vec::new();
        for (index, object) in order {
            let start = marks.len();
            let reach = scene.movers.iter().find(|mover| mover.index == index).map(Mover::reach);
            marks.extend(object_marks(object, &obstacles).map(|mark| (mark, reach)));
            if reach.is_some() || scene.light_fixtures().any(|light| light == index) {
                dynamic_objects.push((index, object, start..marks.len()));
            }
        }
        // Each blocker with its bounds, and whether it is a wall that never moves.
        let mut walls = Vec::new();
        let blocker_slots = marks
            .iter()
            .map(|&(mark, reach)| {
                let blocker = blocker(mark)?;
                let fixed = reach.is_none() && mark.layer == WALL && mark.blocks_light();
                walls.push((blocker, motion_bounds(blocker.quad, reach), fixed));
                Some(walls.len() - 1)
            })
            .collect();
        walls.extend(scene.opening_walls.iter().map(|wall| {
            let quad = Quad::new(wall.pos.truncate(), wall.size.truncate(), wall.axis);
            let heights = Vec2::splat(wall.pos.z) + vec2(-0.5, 0.5) * wall.size.z;
            (Blocker { quad, radius: 0.0, heights, albedo: Mark::new(*wall, WALL).color }, Rect::from(quad), false)
        }));
        let sources = sources(scene);
        let mut paths = shadows::paths(map, &sources, &walls);
        let headers = shadows::active_headers(map, &paths, &sources);
        paths[..headers.len()].copy_from_slice(&headers);
        let [probe_heights, transport, indirect] =
            [TextureFormat::Rgba32Float, TextureFormat::Rgba16Float, TextureFormat::Rgba16Float]
                .map(|format| gpu.add_image_format(pixels.to_array(), format));
        let marks = marks.into_iter().map(|(mark, reach)| {
            let margin = match mark.layer {
                WALL => 0.49,
                FLOOR => 0.44,
                _ => (mark.top * 0.525).max(0.18) + 0.04,
            };
            (mark, motion_bounds(mark.quad, reach).expanded(margin))
        });
        Self {
            map,
            mesh: Spatial::new(gpu, map, marks),
            floors,
            architecture,
            sources: gpu.resident(sources),
            paths: gpu.resident(paths),
            blockers: Spatial::new(gpu, map, walls.into_iter().map(|(wall, rect, _)| (wall, rect.expanded(0.13)))),
            blocker_slots,
            probe_heights,
            transport,
            indirect,
            plan: None,
            rendered_plan: None,
            dynamic_objects,
        }
    }

    pub fn record(
        &mut self,
        gpu: &mut Renderer,
        globals: Globals,
        scene: &Scene,
        overlays: &Overlays,
        people: &[Ghost],
        output: SurfaceHandle,
    ) -> Result<(), RenderError> {
        let camera = globals.camera;
        let size = camera.viewport;
        // The weather is composited behind the cached plan.
        let plan_stamp = PlanStamp {
            globals: Globals { weather: WeatherCondition::default(), weather_time: 0.0, ..globals },
            revisions: (scene.geometry_revision, scene.lighting_revision),
        };
        let rendered = self.rendered_plan.map(|stamp| stamp.revisions);
        let lights_changed = rendered.is_none_or(|(_, light)| light != scene.lighting_revision);
        let mut blockers_changed = rendered.is_none();
        for &mut (index, ref mut drawn, ref marks) in &mut self.dynamic_objects {
            let item = scene.objects[index];
            if *drawn == item {
                continue;
            }
            *drawn = item;
            for (slot, mark) in marks.clone().zip(object_marks(item, &[])) {
                self.mesh.items.update(slot..slot + 1, |target| target[0] = mark);
                if let Some((slot, blocker)) = self.blocker_slots[slot].zip(blocker(mark)) {
                    blockers_changed = true;
                    self.blockers.items.update(slot..slot + 1, |target| target[0] = blocker);
                }
            }
        }
        if lights_changed {
            let sources = sources(scene);
            if shadows::activity_changed(&self.sources, &sources) {
                let headers = shadows::active_headers(self.map, &self.paths, &sources);
                self.paths.update(0..headers.len(), |target| target.copy_from_slice(&headers));
            }
            if *self.sources != *sources {
                self.sources.update(0..sources.len(), |target| target.copy_from_slice(&sources));
            }
        }
        let map: Map = self.map;
        let house_bounds: Rect = scene.bounds;
        let projected = camera.project_rect(Rect::new(map.origin, map.origin + map.tiles.as_vec2() * TILE));
        let plan_region: Rect = Rect::new(projected.min.floor(), projected.max.ceil()).intersection(camera.screen());
        let extent = plan_region.size().max(Vec2::ONE).as_uvec2();
        // Give small pans headroom to reuse the texture when the plan meets the viewport edge.
        let capacity = UVec2::from_array(extent.to_array().map(|length| length.next_multiple_of(128)));
        let capacity = capacity.min(size.as_uvec2());
        if self.plan.as_ref().is_none_or(|(_, image)| {
            let allocated = UVec2::from_array(image.size());
            allocated.cmplt(extent).any() || allocated.cmpgt(capacity * 2).any()
        }) {
            if let Some((surface, _)) = self.plan.take() {
                gpu.remove_surface(surface);
            }
            self.rendered_plan = None;
        }
        let (plan, interior) =
            self.plan.get_or_insert_with(|| gpu.add_image_format(capacity.to_array(), TextureFormat::Rgba32Float));
        let interior: &Image = interior;
        let redraw_plan = self.rendered_plan != Some(plan_stamp);
        let marks: &[Mark] = &self.mesh.items;
        let tiles: &[u32] = &self.mesh.tiles;
        let sources: &[Source] = &self.sources;
        let paths: &[u32] = &self.paths;
        let blockers: &[Blocker] = &self.blockers.items;
        let blocker_tiles: &[u32] = &self.blockers.tiles;
        let heights: &Image = &self.probe_heights.1;
        let floors: &[Floor] = &self.floors;
        let architecture: UVec2 = self.architecture;
        let result = gpu.render(|render| {
            if blockers_changed {
                render.surface("Probe heights", self.probe_heights.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan probe heights")
                        .format(TextureFormat::Rgba32Float)
                        .blend(Blend::Raw)
                        .with((map, blockers, blocker_tiles))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|_, surface| {
                            let point = map.origin + surface.pixel;
                            let height = illumination::probe_height(map, Grid::new(blockers, blocker_tiles), point);
                            vec4(height, 0.0, 0.0, 0.0)
                        });
                });
            }
            if blockers_changed || lights_changed {
                let has_light: bool = sources.iter().any(|source| source.color.max_element() > 0.0)
                    || globals.sun.sky.max_element() > 0.0
                    || globals.sun.radiance.max_element() > 0.0;
                render.surface("Diffuse transport", self.transport.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan transport")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((map, blockers, blocker_tiles, paths, sources, floors, tiles, heights, has_light))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|frame, surface| {
                            let geometry = Grid::new(blockers, blocker_tiles);
                            let lights = Lights { map, geometry, paths, sources, sun: frame.globals.sun };
                            let point = map.origin + surface.pixel;
                            illumination::transport(lights, Grid::new(floors, tiles), heights, has_light, point)
                        });
                });
                let transport: &Image = &self.transport.1;
                render.surface("Filter light probes", self.indirect.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan filter")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((map, blockers, blocker_tiles, heights, transport))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|_frame, surface| {
                            let geometry = Grid::new(blockers, blocker_tiles);
                            illumination::filter(map, geometry, heights, transport, map.origin + surface.pixel)
                        });
                });
            }
            let light: &Image = &self.indirect.1;
            if redraw_plan {
                let cache_size = UVec2::from_array(interior.size()).as_vec2();
                render.surface("Lit floor plan", *plan, cache_size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan color")
                        .format(TextureFormat::Rgba32Float)
                        .blend(Blend::Raw)
                        .with((
                            map,
                            marks,
                            tiles,
                            paths,
                            blockers,
                            sources,
                            light,
                            blocker_tiles,
                            heights,
                            plan_region,
                            architecture,
                        ))
                        .bounds(Rect::new(Vec2::ZERO, plan_region.size()))
                        .paint(|frame, surface| {
                            let geometry = Grid::new(blockers, blocker_tiles);
                            let lights = Lights { map, geometry, paths, sources, sun: frame.globals.sun };
                            let ray = frame.globals.camera.sightline(surface.pixel + plan_region.min);
                            shade(lights, Grid::new(marks, tiles), light, heights, ray, architecture)
                        });
                });
            }
            render.surface("2D plan", output, size, globals, |mut frame: Frame<'_>| {
                frame
                    .shader("plan composite")
                    .blend(Blend::Replace)
                    .with((map, house_bounds, interior, plan_region))
                    .bounds(camera.screen())
                    .paint(|frame, surface| {
                        let plan = if plan_region.contains(surface.pixel) {
                            interior.texel((surface.pixel - plan_region.min).as_ivec2())
                        } else {
                            Vec4::W
                        };
                        let mut color = plan.truncate();
                        if plan.w > 0.0 {
                            let (point, _, footprint) = frame.globals.camera.sightline(surface.pixel);
                            color += background(map, house_bounds, point, footprint, frame.globals) * plan.w;
                        }
                        let mapped = color / (Vec3::ONE + color * 0.72);
                        mapped.max(Vec3::ZERO).sqrt().extend(1.0)
                    });
                presence::rooms(&mut frame, scene, camera, overlays);
                airflow::draw(&mut frame, scene, camera, overlays);
                presence::people(&mut frame, camera, people);
                heater::draw(&mut frame, scene, camera);
                badges::draw(&mut frame, scene, camera);
                power::draw(&mut frame, scene, camera, overlays);
                forecast::draw(&mut frame, scene, camera);
                air_quality::draw(&mut frame, scene, camera, overlays);
                monitor::draw(&mut frame, scene, camera, overlays);
                dimmer::draw(&mut frame, overlays.dimmer);
            });
        });
        self.rendered_plan = result.is_ok().then_some(plan_stamp);
        result
    }
}
