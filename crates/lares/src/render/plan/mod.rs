//! Screen-resolution direct lighting with a world-space cache for diffuse bounce light.
mod paint;
mod spatial;

use super::{
    Frame, Globals, Perspective, Renderer, Scene, Sun,
    geometry::{layout, motion::Mover},
    light::{
        illumination::{self, Blocker, Floor, Map, Source},
        photometry, shadows,
    },
    overlay::{air_quality, airflow, badges, dimmer, forecast, heater, monitor, power::PowerPlot, presence},
    surface::{FLOOR, FURNITURE, HEIGHT_SCALE, Mark, RUG, WALL, plants::is_plant},
};
use crate::{
    home::{Kind, Object},
    presence::Ghost,
};
use isthmus::{RenderError, Resident, SurfaceHandle, prelude::*};
use isthmus_2d::{Quad, Rect, install_fonts};
use paint::{background, shade};
use spatial::Spatial;
use std::{ops::Range, sync::OnceLock};

fn plant_obstacles(scene: &Scene) -> Vec<Rect> {
    let walls = scene.walls.iter().map(|wall| Rect::from_center_size(wall.pos.truncate(), wall.size.truncate()));
    let panes = scene
        .objects
        .iter()
        .filter(|item| item.kind == Kind::Window)
        .map(|&item| Rect::from(Mark::new(item, FURNITURE).window()[1].quad));
    walls.chain(panes).collect()
}

fn object_marks(item: Object, obstacles: &[Rect]) -> impl Iterator<Item = Mark> {
    let mut mark = Mark::new(item, if item.kind == Kind::Rug { RUG } else { FURNITURE });
    if is_plant(mark.kind) {
        let reach = mark.quad.size.min_element() * 0.55 + 0.07;
        mark.plant_clearance = layout::plant_clearance(mark.quad.center, reach, obstacles.iter().copied());
    }
    mark.parts()
}

fn blocker(mark: Mark) -> Option<Blocker> {
    let architectural = mark.blocks_light();
    let solid = mark.solid
        && mark.layer == FURNITURE
        && mark.kind != Kind::GlassPane
        && !matches!(mark.kind, Kind::Lamp | Kind::Downlight | Kind::Bedcover | Kind::BedPillow);
    if !architectural && (!solid || mark.top - mark.base < HEIGHT_SCALE * 0.045) {
        return None;
    }
    let heights = vec2(mark.base, mark.top) / HEIGHT_SCALE;
    let quad = mark.light_footprint();
    Some(Blocker {
        quad,
        radius: mark.radius.min(quad.size.min_element() * 0.5),
        heights,
        albedo: illumination::reflectance(mark.color),
    })
}

fn motion_bounds(quad: Quad, reach: f32) -> Rect {
    if reach >= 0.0 {
        Rect::from_center_size(quad.center, Vec2::splat(quad.size.length() + 2.0 * reach))
    } else {
        Rect::from(quad)
    }
}

fn sources(scene: &Scene) -> Vec<Source> {
    // IKEA TRÅDFRI GU10 colour and white spectrum. Keep the existing soft shadow radius.
    let (gu10_beam, gu10_peak) = photometry::spotlight(345.0, 40.0);
    // Expose the electric lighting for an indoor-adapted view.
    let gu10_intensity = gu10_peak * 1.65;
    scene
        .light_sources()
        .map(|item| {
            let window = item.kind == Kind::Window;
            let outward = if window { vec2(-item.rotation.x, item.rotation.y) } else { Vec2::ZERO };
            let (radius, beam_exponent, intensity) = match item.kind {
                Kind::Lamp => (0.24, 0.0, 2.584),
                Kind::Downlight => (0.22, gu10_beam, gu10_intensity),
                _ => (0.0, 0.0, 0.0),
            };
            let aperture = if window { item.size.xz() * 0.48 } else { Vec2::ZERO };
            Source {
                center: item.pos.truncate() - outward * 0.075,
                outward,
                half_width: aperture.x,
                height: item.pos.z,
                half_height: aperture.y,
                radius,
                beam_exponent,
                color: item.emission_color * (item.emission * intensity),
            }
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
struct PlanStamp {
    camera: Perspective,
    viewport: Vec2,
    sun: Sun,
    revisions: (u64, u64),
}

pub struct View {
    map: Map,
    mesh: Spatial<Mark>,
    floors: Resident<Floor>,
    architecture: UVec2,
    sources: Resident<Source>,
    paths: Resident<u32>,
    blockers: Spatial<Blocker>,
    blocker_slots: Vec<Option<usize>>,
    probe_heights: (SurfaceHandle, Image),
    transport: (SurfaceHandle, Image),
    indirect: (SurfaceHandle, Image),
    plan: Option<(SurfaceHandle, Image)>,
    rendered_plan: Option<PlanStamp>,
    dynamic_objects: Vec<(usize, Object, Range<usize>)>,
    power: PowerPlot,
    room_vertices: Resident<Vec2>,
    room_ranges: Vec<UVec2>,
    collection_bins: [Option<Mark>; 2],
}

impl View {
    pub fn new(gpu: &mut Renderer, scene: &Scene) -> Self {
        static PLAN_FONT: OnceLock<()> = OnceLock::new();
        PLAN_FONT.get_or_init(|| {
            install_fonts([include_bytes!("../../../../cantus/assets/NotoSans-Variable.ttf").as_slice()]);
        });
        let (min, max) = scene.bounds;
        let extent = max - min + 1.8;
        let pixels = (extent / illumination::TEXEL).ceil().as_uvec2();
        let size = pixels.as_vec2() * illumination::TEXEL;
        let map = Map {
            origin: (min + max - size) * 0.5,
            size,
            tiles: (size / illumination::TILE).ceil().as_uvec2(),
            probes: pixels,
        };
        let mut order: Vec<_> = (0..scene.objects.len()).collect();
        let top = |index: usize| scene.objects[index].pos.z + scene.objects[index].size.z * 0.5;
        order.sort_by(|&a, &b| top(a).total_cmp(&top(b)));
        let mut marks: Vec<_> = scene.floors.iter().map(|&item| (Mark::new(item, FLOOR), -1.0)).collect();
        let floors = gpu.resident(
            marks
                .iter()
                .map(|(mark, _)| Floor {
                    center: mark.quad.center,
                    half: mark.quad.size * 0.5,
                    reflectance: illumination::reflectance(mark.color),
                })
                .collect(),
        );
        marks.extend(scene.walls.iter().map(|&item| (Mark::new(item, WALL), -1.0)));
        let architecture = uvec2(floors.len() as u32, marks.len() as u32);
        marks.extend(scene.wall_faces.iter().map(|&item| (Mark::new(item, WALL), -1.0)));
        let mut dynamic_objects = Vec::new();
        let obstacles = plant_obstacles(scene);
        for index in order {
            let object = scene.objects[index];
            let start = marks.len();
            let reach = scene.movers().iter().find(|mover| mover.index() == index).map_or(-1.0, Mover::reach);
            marks.extend(object_marks(object, &obstacles).map(|mark| (mark, reach)));
            if reach >= 0.0 || scene.controls(index) {
                dynamic_objects.push((index, object, start..marks.len()));
            }
        }
        let mut blocker_slots = vec![None; marks.len()];
        let mut walls = Vec::new();
        for (index, &(mark, reach)) in marks.iter().enumerate() {
            if let Some(blocker) = blocker(mark) {
                blocker_slots[index] = Some(walls.len());
                walls.push((
                    blocker,
                    motion_bounds(blocker.quad, reach),
                    reach < 0.0 && mark.layer == WALL && mark.blocks_light(),
                ));
            }
        }
        for wall in &scene.opening_walls {
            let quad = Quad::new(wall.pos.truncate(), wall.size.truncate(), wall.rotation.yx());
            let heights = Vec2::splat(wall.pos.z) + vec2(-0.5, 0.5) * wall.size.z;
            let albedo = Mark::new(*wall, FURNITURE).color;
            walls.push((Blocker { quad, radius: 0.0, heights, albedo }, Rect::from(quad), false));
        }
        let sources = sources(scene);
        let mut paths = shadows::paths(map, &sources, &walls);
        let headers = shadows::active_headers(map, &paths, &sources);
        paths[..headers.len()].copy_from_slice(&headers);
        let probe_heights = gpu.add_image_format(pixels.to_array(), TextureFormat::Rgba32Float);
        let transport = gpu.add_image_format(pixels.to_array(), TextureFormat::Rgba16Float);
        let indirect = gpu.add_image_format(pixels.to_array(), TextureFormat::Rgba16Float);
        let mut room_vertices = Vec::new();
        let room_ranges = scene
            .room_regions
            .iter()
            .map(|room| {
                let start = room_vertices.len() as u32;
                room_vertices.extend(room.rounded_outline());
                room_vertices.push(room_vertices[start as usize]);
                UVec2::new(start, room_vertices.len() as u32 - 1)
            })
            .collect();
        Self {
            map,
            probe_heights,
            transport,
            indirect,
            plan: None,
            rendered_plan: None,
            floors,
            architecture,
            mesh: Spatial::new(
                gpu,
                map,
                marks.into_iter().map(|(mark, reach)| {
                    let margin = match mark.layer {
                        WALL => 0.49,
                        FLOOR => 0.44,
                        _ => (mark.top * 0.525).max(0.18) + 0.04,
                    };
                    (mark, motion_bounds(mark.quad, reach).expanded(margin))
                }),
            ),
            sources: gpu.resident(sources),
            paths: gpu.resident(paths),
            blockers: Spatial::new(
                gpu,
                map,
                walls.into_iter().map(|(blocker, rect, _)| (blocker, rect.expanded(0.13))),
            ),
            blocker_slots,
            dynamic_objects,
            power: PowerPlot::new(gpu),
            room_vertices: gpu.resident(room_vertices),
            room_ranges,
            collection_bins: [Kind::BlueBin, Kind::BlackBin].map(|kind| {
                scene.objects.iter().find(|item| item.kind == kind).map(|&item| Mark::new(item, FURNITURE))
            }),
        }
    }

    pub fn record(
        &mut self,
        gpu: &mut Renderer,
        globals: Globals,
        scene: &Scene,
        people: &[Ghost],
        output: SurfaceHandle,
        size: Vec2,
    ) -> Result<(), RenderError> {
        if !size.is_finite() || size.min_element() < 1.0 {
            return Ok(());
        }
        let plan_stamp = PlanStamp {
            camera: globals.camera,
            viewport: size,
            sun: globals.sun,
            revisions: (scene.geometry_revision, scene.lighting_revision),
        };
        let rendered_revisions = self.rendered_plan.map(|stamp| stamp.revisions);
        let lights_changed = rendered_revisions.is_none_or(|(_, light)| light != scene.lighting_revision);
        let mut blockers_changed = rendered_revisions.is_none();
        if rendered_revisions != Some(plan_stamp.revisions) {
            let mut obstacles = None;
            for &mut (index, ref mut prior, ref marks) in &mut self.dynamic_objects {
                let item = scene.objects[index];
                if *prior != item {
                    let obstacles = if is_plant(item.kind) {
                        obstacles.get_or_insert_with(|| plant_obstacles(scene)).as_slice()
                    } else {
                        &[]
                    };
                    self.mesh.items.update(marks.clone(), |target| {
                        for (index, (slot, mark)) in target.iter_mut().zip(object_marks(item, obstacles)).enumerate() {
                            *slot = mark;
                            if let Some(slot) = self.blocker_slots[marks.start + index] {
                                blockers_changed = true;
                                if let Some(updated) = blocker(mark) {
                                    self.blockers.items.overwrite(slot, &[updated]);
                                }
                            }
                        }
                    });
                    *prior = item;
                }
            }
        }
        if lights_changed {
            let sources = sources(scene);
            if let Some(first) = self.sources.iter().zip(&sources).position(|(old, new)| old != new) {
                if shadows::activity_changed(&self.sources, &sources) {
                    let headers = shadows::active_headers(self.map, &self.paths, &sources);
                    self.paths.overwrite(0, &headers);
                }
                let end =
                    sources.len() - self.sources.iter().zip(&sources).rev().take_while(|(old, new)| old == new).count();
                self.sources.overwrite(first, &sources[first..end]);
            }
        }
        let map: Map = self.map;
        let house_bounds: Rect = Rect::new(scene.bounds.0, scene.bounds.1);
        let plan_min = globals.camera.project(map.origin).0 + size * 0.5;
        let plan_max = globals.camera.project(map.origin + map.tiles.as_vec2() * illumination::TILE).0 + size * 0.5;
        let plan_region: Rect = Rect::new(plan_min.floor(), plan_max.ceil()).intersection(Rect::new(Vec2::ZERO, size));
        let extent = plan_region.size().max(Vec2::ONE).as_uvec2();
        // Give small pans headroom to reuse the texture when the plan meets the viewport edge.
        let capacity =
            UVec2::from_array(extent.to_array().map(|length| length.next_multiple_of(128))).min(size.as_uvec2());
        if self.plan.as_ref().is_none_or(|(_, image)| {
            let allocated = UVec2::from_array(image.size());
            allocated.cmplt(extent).any() || allocated.cmpgt(capacity * 2).any()
        }) {
            if let Some((surface, _)) = self.plan.take() {
                gpu.remove_surface(surface);
            }
            self.plan = Some(gpu.add_image_format(capacity.to_array(), TextureFormat::Rgba32Float));
            self.rendered_plan = None;
        }
        let (plan, interior) = self.plan.as_ref().unwrap();
        let plan = *plan;
        let interior: &Image = interior;
        let redraw_plan = self.rendered_plan != Some(plan_stamp);
        let marks: &[Mark] = &self.mesh.items;
        let bins: &[UVec2] = &self.mesh.bins;
        let indices: &[u32] = &self.mesh.indices;
        let sources: &[Source] = &self.sources;
        let paths: &[u32] = &self.paths;
        let blockers: &[Blocker] = &self.blockers.items;
        let blocker_bins: &[UVec2] = &self.blockers.bins;
        let blocker_indices: &[u32] = &self.blockers.indices;
        let heights: &Image = &self.probe_heights.1;
        let floors: &[Floor] = &self.floors;
        let architecture: UVec2 = self.architecture;
        self.power.refresh(scene, globals.power_hover);
        let room_vertices: &[Vec2] = &self.room_vertices;
        let result = gpu.render(|render| {
            if blockers_changed {
                render.surface("Probe heights", self.probe_heights.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan probe heights")
                        .format(TextureFormat::Rgba32Float)
                        .blend(Blend::Raw)
                        .with((map, blockers, blocker_bins, blocker_indices))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|_, surface| {
                            let point = map.origin + surface.pixel;
                            let height =
                                illumination::probe_height(map, blockers, blocker_bins, blocker_indices, point);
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
                        .with((
                            map,
                            blockers,
                            blocker_bins,
                            blocker_indices,
                            paths,
                            sources,
                            floors,
                            bins,
                            indices,
                            heights,
                            has_light,
                        ))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|frame, surface| {
                            illumination::transport(
                                map,
                                blockers,
                                blocker_bins,
                                blocker_indices,
                                floors,
                                bins,
                                indices,
                                paths,
                                sources,
                                heights,
                                frame.globals.sun,
                                has_light,
                                map.origin + surface.pixel,
                            )
                        });
                });
                let transport: &Image = &self.transport.1;
                render.surface("Filter light probes", self.indirect.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan filter")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((map, blockers, blocker_bins, blocker_indices, heights, transport))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|_frame, surface| {
                            illumination::filter(
                                map,
                                blockers,
                                blocker_bins,
                                blocker_indices,
                                heights,
                                transport,
                                map.origin + surface.pixel,
                            )
                        });
                });
            }
            let light: &Image = &self.indirect.1;
            if redraw_plan {
                let cache_size = UVec2::from_array(interior.size()).as_vec2();
                let screen_offset: Vec2 = plan_region.min - size * 0.5;
                render.surface("Lit floor plan", plan, cache_size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan color")
                        .format(TextureFormat::Rgba32Float)
                        .blend(Blend::Raw)
                        .with((
                            map,
                            marks,
                            bins,
                            indices,
                            paths,
                            blockers,
                            sources,
                            light,
                            blocker_bins,
                            blocker_indices,
                            heights,
                            screen_offset,
                            architecture,
                        ))
                        .bounds(Rect::new(Vec2::ZERO, plan_region.size()))
                        .paint(|frame, surface| {
                            let (point, sweep, pixel) = frame.globals.camera.sightline(surface.pixel + screen_offset);
                            shade(
                                map,
                                blockers,
                                blocker_bins,
                                blocker_indices,
                                marks,
                                bins,
                                indices,
                                paths,
                                sources,
                                light,
                                heights,
                                point,
                                sweep,
                                pixel,
                                frame.globals.sun,
                                architecture,
                            )
                        });
                });
            }
            render.surface("2D plan", output, size, globals, |mut frame: Frame<'_>| {
                frame
                    .shader("plan composite")
                    .blend(Blend::Replace)
                    .with((map, house_bounds, interior, plan_region))
                    .bounds(Rect::new(Vec2::ZERO, size))
                    .paint(|frame, surface| {
                        let pixel = surface.pixel;
                        let plan = if plan_region.contains(pixel) {
                            interior.texel((pixel - plan_region.min).as_ivec2())
                        } else {
                            Vec4::W
                        };
                        let color = if plan.w > 0.0 {
                            let (point, _, footprint) = frame.globals.camera.sightline(pixel - frame.screen_size * 0.5);
                            let sky = background(map, house_bounds, point, footprint, frame.globals);
                            plan.truncate() + sky * plan.w
                        } else {
                            plan.truncate()
                        };
                        let mapped = color / (Vec3::ONE + color * 0.72);
                        mapped.max(Vec3::ZERO).sqrt().extend(1.0)
                    });
                presence::rooms(&mut frame, scene, globals, size, room_vertices, &self.room_ranges);
                airflow::draw(&mut frame, scene, globals.camera, size, globals.airflow, globals.airflow_phase);
                presence::people(&mut frame, people, globals, size);
                heater::controls(&mut frame, scene, globals.camera, size);
                badges::collections(&mut frame, scene.bin_days, globals, size, &self.collection_bins);
                self.power.draw(&mut frame, scene, globals, size);
                forecast::draw(&mut frame, globals, scene, size);
                air_quality::draw(&mut frame, scene, globals, size);
                monitor::draw(&mut frame, scene, globals, size);
                dimmer::draw(&mut frame, globals.dimmer);
            });
        });
        self.rendered_plan = result.is_ok().then_some(plan_stamp);
        result
    }
}
