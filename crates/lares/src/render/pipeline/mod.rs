//! Screen-resolution direct lighting with a world-space cache for diffuse bounce light.
use super::{
    Frame, Globals, Renderer,
    geometry::{camera::Perspective, layout, motion::Mover},
    light::{
        illumination::{self, Blocker, Floor, Grid, Map, Source, TILE},
        photometry,
        shadows::{self, Lights},
    },
    overlay::{Overlays, airflow, badges, bulbs, climate_controls, dimmer, equipment, forecast, monitor, presence},
    scene::Scene,
    surface::{HEIGHT_SCALE, Layer, Mark, plants::is_plant},
};
use crate::{
    client::{calibration::Calibration, presence::Ghost},
    floor_plan::model::{Kind, Object},
};
use isthmus::{RenderError, Resident, SurfaceHandle};
use isthmus_2d::{install_fonts, prelude::*};
use paint::{background, shade, sky_field};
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
    let mut mark = Mark::new(item, if item.kind == Kind::Rug { Layer::Rug } else { Layer::Furniture });
    if is_plant(mark.kind) {
        let reach = mark.quad.size.min_element() * 0.55 + 0.07;
        mark.plant_clearance = layout::plant_clearance(mark.quad.center, reach, obstacles);
    }
    mark.parts()
}

fn blocker(mark: Mark) -> Option<Blocker> {
    let solid = mark.solid
        && mark.layer == Layer::Furniture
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

struct PlanImage {
    camera: Perspective,
    region: Rect,
    surface: SurfaceHandle,
    image: Image,
    sky: (SurfaceHandle, Image),
    sky_stamp: Option<[f32; 5]>,
}

impl PlanImage {
    fn new(gpu: &mut Renderer, camera: Perspective, map: Map) -> Self {
        let bounds = Rect::new(map.origin, map.origin + map.tiles.as_vec2() * TILE);
        let projected = camera.project_rect(bounds, 0.0);
        let region = Rect::new(projected.min.floor(), projected.max.ceil()).intersection(camera.screen());
        // Keep the costly floor-plan pass within the mobile fragment budget. The final
        // composite and controls still use the window's native resolution.
        let size = region.size();
        let raster = if cfg!(feature = "android") { size * (1100.0 / size.max_element()).min(1.0) } else { size };
        let (surface, image) =
            gpu.add_image_format(raster.round().max(Vec2::ONE).as_uvec2().to_array(), TextureFormat::Rgba16Float);
        // Cloud and fog colour are smooth across several pixels. Keep grid and precipitation at full resolution.
        let sky_size = camera.viewport.as_uvec2().to_array().map(|length| length.div_ceil(4));
        let sky = gpu.add_image_format(sky_size, TextureFormat::Rgba16Float);
        Self { camera, region, surface, image, sky, sky_stamp: None }
    }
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
    probe_visibility: (SurfaceHandle, Image),
    transport: (SurfaceHandle, Image),
    indirect: (SurfaceHandle, Image),
    plan: Option<PlanImage>,
    rendered: Option<(u64, u64)>,
    /// The objects that move or light up, as last drawn, and their marks.
    dynamic_objects: Vec<(usize, Object, Range<usize>)>,
}

pub fn prepare_font() {
    static PLAN_FONT: Once = Once::new();
    PLAN_FONT.call_once(|| {
        install_fonts([include_bytes!("../../../../cantus/assets/NotoSans-Variable.ttf").as_slice()]);
    });
}

impl View {
    pub fn new(gpu: &mut Renderer, scene: &Scene) -> Self {
        prepare_font();
        let pixels = ((scene.bounds.size() + 1.8) / illumination::TEXEL).ceil().as_uvec2();
        let size = pixels.as_vec2() * illumination::TEXEL;
        let map = Map {
            origin: scene.bounds.center() - size * 0.5,
            size,
            tiles: (size / TILE).ceil().as_uvec2(),
            probes: pixels,
        };
        let mut marks: Vec<_> = scene.floors.iter().map(|&item| (Mark::new(item, Layer::Floor), None)).collect();
        let floors = marks.iter().map(|(mark, _)| Floor {
            center: mark.quad.center,
            half: mark.quad.size * 0.5,
            reflectance: illumination::reflectance(mark.color),
        });
        let floors = gpu.resident(floors.collect());
        marks.extend(scene.walls.iter().map(|&item| (Mark::new(item, Layer::Wall), None)));
        let architecture = uvec2(floors.len() as u32, marks.len() as u32);
        marks.extend(scene.wall_faces.iter().map(|&item| (Mark::new(item, Layer::Wall), None)));
        let panes = scene.objects.iter().filter(|item| item.kind == Kind::Window);
        let panes = panes.map(|&item| Rect::from(Mark::new(item, Layer::Furniture).window()[1].quad));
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
                let fixed = reach.is_none() && mark.layer == Layer::Wall && mark.blocks_light();
                walls.push((blocker, motion_bounds(blocker.quad, reach), fixed));
                Some(walls.len() - 1)
            })
            .collect();
        walls.extend(scene.opening_walls.iter().map(|wall| {
            let quad = Quad::new(wall.pos.truncate(), wall.size.truncate(), wall.axis);
            let heights = Vec2::splat(wall.pos.z) + vec2(-0.5, 0.5) * wall.size.z;
            (
                Blocker { quad, radius: 0.0, heights, albedo: Mark::new(*wall, Layer::Wall).color },
                Rect::from(quad),
                false,
            )
        }));
        let sources = sources(scene);
        let mut paths = shadows::paths(map, &sources, &walls);
        let headers = shadows::active_headers(map, &paths, &sources);
        paths[..headers.len()].copy_from_slice(&headers);
        let [probe_heights, probe_visibility, transport, indirect] = [
            TextureFormat::Rgba32Float,
            TextureFormat::Rgba32Float,
            TextureFormat::Rgba16Float,
            TextureFormat::Rgba16Float,
        ]
        .map(|format| gpu.add_image_format(pixels.to_array(), format));
        let marks = marks.into_iter().map(|(mark, reach)| {
            let margin = match mark.layer {
                Layer::Wall => 0.49,
                Layer::Floor => 0.44,
                Layer::Rug | Layer::Furniture => (mark.top * 0.525).max(0.18) + 0.04,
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
            probe_visibility,
            transport,
            indirect,
            plan: None,
            rendered: None,
            dynamic_objects,
        }
    }

    pub fn invalidate(&mut self) {
        self.rendered = None;
        if let Some(plan) = &mut self.plan {
            plan.sky_stamp = None;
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
        calibration: &Calibration,
    ) -> Result<(), RenderError> {
        let camera = globals.camera;
        let size = camera.viewport;
        let tower_yaw = climate_controls::tower_angle(globals.weather_time, overlays.tower_sweep);
        let revisions = (scene.geometry_revision, scene.lighting_revision);
        let geometry_changed = self.rendered.is_none_or(|(geometry, _)| geometry != revisions.0);
        let lights_changed = self.rendered.is_none_or(|(_, lights)| lights != revisions.1);
        let mut blockers_changed = self.rendered.is_none();
        if geometry_changed || lights_changed {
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
        let resized = self.plan.as_ref().is_none_or(|plan| plan.camera != camera);
        if resized {
            if let Some(plan) = self.plan.take() {
                gpu.remove_surface(plan.surface);
                gpu.remove_surface(plan.sky.0);
            }
            self.plan = Some(PlanImage::new(gpu, camera, map));
        }
        let plan = self.plan.as_mut().expect("a plan target for this viewport");
        let plan_region: Rect = plan.region;
        let interior: &Image = &plan.image;
        let plan_size: Vec2 = UVec2::from_array(interior.size()).as_vec2();
        let plan_scale: Vec2 = plan_region.size() / plan_size;
        let sky: &Image = &plan.sky.1;
        let sky_size: Vec2 = UVec2::from_array(sky.size()).as_vec2();
        let weather = globals.weather;
        let sky_time = if weather.cloud > 0.0 || weather.fog > 0.0 { globals.weather_time } else { 0.0 };
        let sky_stamp = [globals.sun.direction.z, weather.cloud, weather.fog, weather.rain, sky_time];
        let redraw_sky = plan.sky_stamp != Some(sky_stamp);
        let redraw_plan = resized || geometry_changed || lights_changed;
        let marks: &[Mark] = &self.mesh.items;
        let tiles: &[u32] = &self.mesh.tiles;
        let sources: &[Source] = &self.sources;
        let paths: &[u32] = &self.paths;
        let blockers: &[Blocker] = &self.blockers.items;
        let blocker_tiles: &[u32] = &self.blockers.tiles;
        let heights: &Image = &self.probe_heights.1;
        let visibility: &Image = &self.probe_visibility.1;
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
                render.surface(
                    "Probe visibility",
                    self.probe_visibility.0,
                    map.size,
                    globals,
                    |mut frame: Frame<'_>| {
                        frame
                            .shader("plan probe visibility")
                            .format(TextureFormat::Rgba32Float)
                            .blend(Blend::Raw)
                            .with((map, blockers, blocker_tiles, floors, tiles, heights))
                            .bounds(Rect::new(Vec2::ZERO, map.size))
                            .paint(|_, surface| {
                                illumination::filter_visibility(
                                    map,
                                    Grid::new(blockers, blocker_tiles),
                                    Grid::new(floors, tiles),
                                    heights,
                                    map.origin + surface.pixel,
                                )
                            });
                    },
                );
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
                        .with((map, visibility, transport))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|_frame, surface| {
                            let cell = (surface.pixel / illumination::TEXEL).as_ivec2();
                            illumination::filter(map, visibility, transport, map.origin + surface.pixel, cell)
                        });
                });
            }
            let light: &Image = &self.indirect.1;
            if redraw_plan {
                render.surface("Lit floor plan", plan.surface, plan_size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan color")
                        .format(TextureFormat::Rgba16Float)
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
                            plan_scale,
                            architecture,
                        ))
                        .bounds(Rect::new(Vec2::ZERO, plan_size))
                        .paint(|frame, surface| {
                            let geometry = Grid::new(blockers, blocker_tiles);
                            let lights = Lights { map, geometry, paths, sources, sun: frame.globals.sun };
                            let (point, lean, pixel) =
                                frame.globals.camera.sightline(surface.pixel * plan_scale + plan_region.min);
                            shade(
                                lights,
                                Grid::new(marks, tiles),
                                light,
                                heights,
                                (point, lean, pixel * plan_scale.max_element()),
                                architecture,
                            )
                        });
                });
            }
            if redraw_sky {
                render.surface("Sky field", plan.sky.0, sky_size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan sky field")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((house_bounds, sky_size))
                        .bounds(Rect::new(Vec2::ZERO, sky_size))
                        .paint(|frame, surface| {
                            let camera = frame.globals.camera;
                            let point = camera.sightline(surface.pixel * (camera.viewport / sky_size)).0;
                            sky_field(house_bounds, point, frame.globals).extend(1.0)
                        });
                });
            }
            render.surface("2D plan", output, size, globals, |mut frame: Frame<'_>| {
                frame
                    .shader("plan composite")
                    .blend(Blend::Replace)
                    .with((map, house_bounds, interior, plan_region, sky))
                    .bounds(camera.screen())
                    .paint(|frame, surface| {
                        let plan = if plan_region.contains(surface.pixel) {
                            #[cfg(feature = "android")]
                            let sample = interior.sample_raw(plan_region.uv(surface.pixel));
                            #[cfg(not(feature = "android"))]
                            let sample = interior.texel((surface.pixel - plan_region.min).as_ivec2());
                            sample
                        } else {
                            Vec4::W
                        };
                        let mut color = plan.truncate();
                        if plan.w > 0.0 {
                            let (point, _, footprint) = frame.globals.camera.sightline(surface.pixel);
                            let sky = sky.sample_raw(surface.pixel / frame.globals.camera.viewport).truncate();
                            color += background(map, house_bounds, point, footprint, frame.globals, sky) * plan.w;
                        }
                        let mapped = color / (Vec3::ONE + color * 0.72);
                        mapped.max(Vec3::ZERO).sqrt().extend(1.0)
                    });
                presence::rooms(&mut frame, scene, camera, overlays);
                airflow::draw(&mut frame, scene, camera, overlays, tower_yaw);
                climate_controls::draw_tower_fan(&mut frame, scene, camera, tower_yaw);
                presence::people(&mut frame, camera, people);
                bulbs::draw_lenses(&mut frame, scene, camera);
                climate_controls::draw_heater(&mut frame, scene, camera);
                badges::draw(&mut frame, scene, camera);
                badges::overrides(&mut frame, scene, camera);
                equipment::draw_badges(&mut frame, scene, camera);
                forecast::draw(&mut frame, scene, camera);
                monitor::draw_badges(&mut frame, scene, camera);
                overlays.draw_details(&mut frame, scene, camera);
                dimmer::draw(&mut frame, overlays.dimmer);
                calibration.draw(&mut frame, camera);
            });
        });
        plan.sky_stamp = result.is_ok().then_some(sky_stamp);
        self.rendered = result.is_ok().then_some(revisions);
        result
    }
}
