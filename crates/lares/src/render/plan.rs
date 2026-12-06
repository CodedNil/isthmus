//! Screen-resolution direct lighting with a world-space cache for diffuse bounce light.
use super::{
    Frame, Globals, LightDimmer, PowerGraph, Renderer, Scene, Sun, WALL_HEIGHT, dimmer, forecast,
    geometry::{layout, motion::Mover},
    illumination::{self, Blocker, Map, Source},
    light::photometry,
    plants::is_plant,
    projection::{self, Surface},
    shadows,
    style::{self, FLOOR, FURNITURE, HEIGHT_SCALE, Mark, RUG, WALL, WALL_TOP},
    weather::{self, WeatherCondition},
};
use crate::{
    home::{Kind, Object},
    net::{EnergyReadings, POWER_BUCKETS},
    presence::Ghost,
};
use isthmus::{RenderError, Resident, SurfaceHandle, prelude::*};
use isthmus_2d::{Line, Quad, Rect, Sdf as _, Shape, Text, install_fonts};
use std::{array, ops::Range, sync::OnceLock};

const POWER_MISSING: f32 = f32::MIN;

fn smooth_power(history: &[Option<f32>], index: usize) -> f32 {
    let Some(center) = history.get(index).copied().flatten() else { return POWER_MISSING };
    let before = index.checked_sub(1).and_then(|index| history[index]).unwrap_or(center);
    let after = history.get(index + 1).copied().flatten().unwrap_or(center);
    center * 0.5 + (before + after) * 0.25
}

fn object_marks(scene: &Scene, index: usize) -> impl Iterator<Item = Mark> {
    let item = scene.objects[index];
    let layer = if item.kind == Kind::Rug { RUG } else { FURNITURE };
    let mut mark = Mark::new(item, layer);
    if is_plant(mark.kind) {
        let reach = mark.quad.size.min_element() * 0.55 + 0.07;
        let walls = scene.walls.iter().map(|wall| Rect::from_center_size(wall.pos.truncate(), wall.size.truncate()));
        let panes = scene
            .objects
            .iter()
            .filter(|item| item.kind == Kind::Window)
            .flat_map(|&item| Mark::new(item, FURNITURE).parts())
            .filter(|part| part.kind == Kind::GlassPane)
            .map(|pane| Rect::from(pane.quad));
        mark.plant_clearance = layout::plant_clearance(mark.quad.center, reach, walls.chain(panes));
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

fn bins(map: Map, bounds: impl Iterator<Item = Rect>) -> (Vec<UVec2>, Vec<u32>) {
    let mut tile_contents = vec![Vec::new(); (map.tiles.x * map.tiles.y) as usize];
    for (index, bounds) in bounds.enumerate() {
        let tile = |p: Vec2| ((p - map.origin) / illumination::TILE).as_uvec2().min(map.tiles - 1);
        let (min, max) = (tile(bounds.min), tile(bounds.max));
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                tile_contents[(y * map.tiles.x + x) as usize].push(index as u32);
            }
        }
    }
    let mut indices = Vec::new();
    let bins = tile_contents
        .into_iter()
        .map(|tile| {
            let start = indices.len() as u32;
            indices.extend(tile);
            UVec2::new(start, indices.len() as u32)
        })
        .collect();
    (bins, indices)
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

pub struct View {
    map: Map,
    marks: Resident<Mark>,
    bins: Resident<UVec2>,
    indices: Resident<u32>,
    sources: Resident<Source>,
    paths: Resident<UVec3>,
    blockers: Resident<Blocker>,
    blocker_bins: Resident<UVec2>,
    blocker_indices: Resident<u32>,
    blocker_slots: Vec<Option<usize>>,
    transport: (SurfaceHandle, Image),
    indirect: (SurfaceHandle, Image),
    objects: Vec<(Object, Range<usize>)>,
    rendered_revisions: Option<(u64, u64)>,
    power_samples: Resident<f32>,
    room_vertices: Resident<Vec2>,
    room_ranges: Vec<UVec2>,
}

impl View {
    pub fn new(gpu: &mut Renderer, scene: &Scene) -> Self {
        static PLAN_FONT: OnceLock<()> = OnceLock::new();
        PLAN_FONT.get_or_init(|| {
            install_fonts([include_bytes!("../../../cantus/assets/NotoSans-Variable.ttf").as_slice()]);
        });
        let (min, max) = scene.bounds;
        let extent = max - min + 1.8;
        let pixels = (extent / illumination::TEXEL).ceil().as_uvec2();
        let size = pixels.as_vec2() * illumination::TEXEL;
        let map = Map { origin: (min + max - size) * 0.5, size, tiles: (size / illumination::TILE).ceil().as_uvec2() };
        let mut order: Vec<_> = (0..scene.objects.len()).collect();
        let top = |index: usize| scene.objects[index].pos.z + scene.objects[index].size.z * 0.5;
        order.sort_by(|&a, &b| top(a).total_cmp(&top(b)));
        let mut marks: Vec<_> = scene.floors.iter().map(|&item| (Mark::new(item, FLOOR), -1.0)).collect();
        marks.extend(scene.walls.iter().map(|&item| (Mark::new(item, WALL), -1.0)));
        marks.extend(scene.wall_faces.iter().map(|&item| (Mark::new(item, WALL), -1.0)));
        let mut objects: Vec<_> = scene.objects.iter().copied().map(|item| (item, 0..0)).collect();
        for index in order {
            let start = marks.len();
            let reach = scene.movers().iter().find(|mover| mover.index() == index).map_or(-1.0, Mover::reach);
            marks.extend(object_marks(scene, index).map(|mark| (mark, reach)));
            objects[index].1 = start..marks.len();
        }
        let (draw_bins, indices) = bins(
            map,
            marks.iter().map(|(mark, reach)| {
                let margin = match mark.layer {
                    WALL => 0.49,
                    FLOOR => 0.44,
                    _ => (mark.top * 0.525).max(0.18) + 0.04,
                };
                motion_bounds(mark.quad, *reach).expanded(margin)
            }),
        );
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
        let (blocker_bins, blocker_indices) = bins(map, walls.iter().map(|(_, rect, _)| rect.expanded(0.13)));
        let sources = sources(scene);
        let paths = shadows::paths(map, &sources, &walls);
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
            transport,
            indirect,
            marks: gpu.resident(marks.into_iter().map(|(mark, _)| mark).collect()),
            bins: gpu.resident(draw_bins),
            indices: gpu.resident(indices),
            sources: gpu.resident(sources),
            paths: gpu.resident(paths),
            blockers: gpu.resident(walls.into_iter().map(|(blocker, ..)| blocker).collect()),
            blocker_bins: gpu.resident(blocker_bins),
            blocker_indices: gpu.resident(blocker_indices),
            blocker_slots,
            objects,
            rendered_revisions: None,
            power_samples: gpu.resident(vec![POWER_MISSING; POWER_BUCKETS]),
            room_vertices: gpu.resident(room_vertices),
            room_ranges,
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
        let revisions = (scene.geometry_revision, scene.lighting_revision);
        let lights_changed = self.rendered_revisions.is_none_or(|(_, light)| light != revisions.1);
        let mut dirty = lights_changed;
        if self.rendered_revisions != Some(revisions) {
            for (index, (prior, marks)) in self.objects.iter_mut().enumerate() {
                let item = scene.objects[index];
                if *prior != item {
                    self.marks.update(marks.clone(), |target| {
                        for (index, (slot, mark)) in target.iter_mut().zip(object_marks(scene, index)).enumerate() {
                            *slot = mark;
                            if let Some(slot) = self.blocker_slots[marks.start + index] {
                                dirty = true;
                                self.blockers.update(slot..slot + 1, |target| {
                                    if let Some(updated) = blocker(mark) {
                                        target[0] = updated;
                                    }
                                });
                            }
                        }
                    });
                    *prior = item;
                }
            }
        }
        if lights_changed {
            let sources = sources(scene);
            self.sources.update(0..sources.len(), |target| target.copy_from_slice(&sources));
        }
        let map: Map = self.map;
        let house_bounds: Rect = Rect::new(scene.bounds.0, scene.bounds.1);
        let marks: &[Mark] = &self.marks;
        let bins: &[UVec2] = &self.bins;
        let indices: &[u32] = &self.indices;
        let sources: &[Source] = &self.sources;
        let paths: &[UVec3] = &self.paths;
        let blockers: &[Blocker] = &self.blockers;
        let blocker_bins: &[UVec2] = &self.blocker_bins;
        let blocker_indices: &[u32] = &self.blocker_indices;
        let dimmer = globals.dimmer;
        let power_range = if globals.power_hover > 0.0
            && let Some(history) = &scene.power_history
            && history.iter().flatten().next().is_some()
        {
            let samples: [f32; POWER_BUCKETS] = array::from_fn(|index| smooth_power(history, index));
            if self.power_samples.iter().zip(samples).any(|(old, next)| old.to_bits() != next.to_bits()) {
                self.power_samples.update(0..POWER_BUCKETS, |target| target.copy_from_slice(&samples));
            }
            let (low, high) = history
                .iter()
                .flatten()
                .fold((0.0f32, 100.0f32), |(low, high), &watts| (low.min(watts), high.max(watts)));
            Some(vec2((low / 100.0).floor(), (high / 100.0).ceil()) * 100.0)
        } else {
            None
        };
        let power_samples: &[f32] = &self.power_samples;
        let room_vertices: &[Vec2] = &self.room_vertices;
        let result = gpu.render(|render| {
            if dirty {
                render.surface("Diffuse transport", self.transport.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan transport")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((map, blockers, blocker_bins, blocker_indices, paths, sources, marks, bins, indices))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|frame, surface| {
                            illumination::transport(
                                map,
                                blockers,
                                blocker_bins,
                                blocker_indices,
                                marks,
                                bins,
                                indices,
                                paths,
                                sources,
                                frame.globals.sun,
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
                        .with((map, blockers, blocker_bins, blocker_indices, transport))
                        .bounds(Rect::new(Vec2::ZERO, map.size))
                        .paint(|_frame, surface| {
                            illumination::filter(
                                map,
                                blockers,
                                blocker_bins,
                                blocker_indices,
                                transport,
                                map.origin + surface.pixel,
                            )
                        });
                });
            }
            let light: &Image = &self.indirect.1;
            render.surface("2D plan", output, size, globals, |mut frame: Frame<'_>| {
                frame
                    .shader("plan color")
                    .blend(Blend::Replace)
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
                        house_bounds,
                    ))
                    .bounds(Rect::new(Vec2::ZERO, size))
                    .paint(|frame, surface| {
                        let (point, sweep, pixel) =
                            frame.globals.camera.sightline(surface.pixel - frame.screen_size * 0.5);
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
                            point,
                            sweep,
                            pixel,
                            frame.globals.sun,
                            frame.globals.dimmer,
                            frame.globals.weather,
                            frame.globals.weather_time,
                            house_bounds,
                        )
                        .extend(1.0)
                    });
                for (index, (room, &glow)) in scene.room_regions.iter().zip(&scene.room_glows).enumerate() {
                    if glow <= 0.0 {
                        continue;
                    }
                    let room_range: UVec2 = self.room_ranges[index];
                    let strength: f32 = glow * glow * (3.0 - 2.0 * glow);
                    let min = size * 0.5 + globals.camera.project(room.bounds.min).0;
                    let max = size * 0.5 + globals.camera.project(room.bounds.max).0;
                    frame
                        .shader("room hover wash")
                        .with((room_vertices, room_range, strength))
                        .bounds(Rect::new(min, max).expanded(7.0))
                        .paint(|frame, surface| {
                            let (point, _, pixel) =
                                frame.globals.camera.sightline(surface.pixel - frame.screen_size * 0.5);
                            let mut nearest = f32::MAX;
                            let mut inside = false;
                            for index in room_range.x..room_range.y {
                                let start = room_vertices[index as usize];
                                let end = room_vertices[index as usize + 1];
                                let edge = Shape::segment(start, end, 0.0).distance_at(point);
                                nearest = nearest.min(edge);
                                if (start.y > point.y) != (end.y > point.y) {
                                    let x = start.x + (point.y - start.y) * (end.x - start.x) / (end.y - start.y);
                                    inside = inside != (x > point.x);
                                }
                            }
                            let distance = nearest / pixel;
                            let halo = (1.0 - distance / (3.0 + strength * 6.0)).clamp(0.0, 1.0);
                            let line = style::coverage(distance - 0.45, 1.0) * 0.10;
                            let wash = if inside {
                                let inner = (1.0 - distance / (8.0 + strength * 28.0)).clamp(0.0, 1.0);
                                0.042 + inner * inner * 0.038
                            } else {
                                0.0
                            };
                            vec3(0.79, 0.96, 0.90).extend((wash + line + halo * halo * 0.075) * strength)
                        });
                }
                for person in people {
                    let (projected, scale) = globals.camera.project(person.position);
                    if !scale.is_finite() || scale <= 0.0 || !projected.is_finite() {
                        continue;
                    }
                    let center: Vec2 = size * 0.5 + projected;
                    let footprint: Vec2 = person.profile * (0.54 * scale);
                    let opacity: f32 = person.opacity;
                    let dot_strength: f32 = if person.height_bounds.is_some() { 0.20 } else { 0.94 };
                    frame
                        .shader("plan presence")
                        .with((center, footprint, opacity, dot_strength))
                        .bounds(Rect::from_center_size(center, footprint + 4.0))
                        .paint(|_frame, surface| {
                            let radius = footprint.min_element() * 0.5;
                            let d = Shape::rounded_rect(Quad::new(center, footprint, Vec2::X), radius)
                                .distance_at(surface.pixel);
                            let ring = style::coverage(d.abs() - 1.10, 1.0);
                            let dot = style::coverage(d + radius * 0.67, 1.0);
                            vec3(0.57, 0.96, 0.84).extend(opacity * (ring * 0.79 + dot * dot_strength))
                        });
                    if let Some(height) = person.height_bounds {
                        let height = height.min(Vec2::splat(WALL_HEIGHT));
                        let (low, _) = globals.camera.project_at(person.position, height.x * HEIGHT_SCALE);
                        let (high, scale) = globals.camera.project_at(person.position, height.y * HEIGHT_SCALE);
                        let start: Vec2 = size * 0.5 + low;
                        let tip: Vec2 = size * 0.5 + high;
                        let width: f32 = (0.105 * scale).max(2.0);
                        let cap_size: Vec2 = person.profile * (width * 2.0);
                        let bounds = Rect::new(center.min(start).min(tip), center.max(start).max(tip))
                            .expanded(cap_size.max_element() * 0.5 + 2.0);
                        frame
                            .shader("presence height")
                            .with((center, start, tip, width, cap_size, opacity))
                            .bounds(bounds)
                            .paint(|_, surface| {
                                let distance = |a: Vec2, b: Vec2| {
                                    let axis = b - a;
                                    let t = ((surface.pixel - a).dot(axis) / axis.length_squared().max(0.001))
                                        .clamp(0.0, 1.0);
                                    (surface.pixel - a - axis * t).length()
                                };
                                let guide = style::coverage(distance(center, start) - width * 0.16, 1.0) * 0.32;
                                let body = style::coverage(distance(start, tip) - width * 0.44, 1.0) * 0.51;
                                let marker = Shape::rounded_rect(
                                    Quad::new(tip, cap_size, Vec2::X),
                                    cap_size.min_element() * 0.5,
                                );
                                let cap = style::coverage(marker.distance_at(surface.pixel), 1.0) * 0.86;
                                vec3(0.57, 0.96, 0.84).extend(guide.max(body).max(cap) * opacity)
                            });
                    }
                }
                if let Some(floor) = PowerGraph::floor_bounds(scene, globals.camera, size)
                    && scene.energy != EnergyReadings::default()
                    && (!floor.intersection(Rect::new(Vec2::ZERO, size)).is_empty() || globals.power_hover > 0.0)
                {
                    let progress = globals.power_hover;
                    let opacity: f32 = progress * progress * (3.0 - 2.0 * progress);
                    if opacity < 1.0 && !floor.is_empty() {
                        let watts = scene.energy.watts.map_or_else(|| "— W".into(), |v| format!("{v:.0} W"));
                        let usage = scene.energy.today_kwh.map_or_else(|| "— kWh".into(), |v| format!("{v:.1} kWh"));
                        let cost = scene.energy.today_gbp.map_or_else(|| "£—".into(), |v| format!("£{v:.2}"));
                        let mut readings = vec![watts];
                        let available = floor.size() * vec2(0.91, 0.91);
                        if available.y >= 54.0 {
                            readings.extend([usage, cost]);
                        } else if available.y >= 29.0 {
                            let summary = format!("{usage} · {cost}");
                            if Line::new(&summary, 9.0, 550.0).text.width <= available.x {
                                readings.push(summary);
                            } else {
                                readings.push(usage);
                            }
                        }
                        let slot = available.y / readings.len() as f32;
                        let top = floor.center().y - available.y * 0.5;
                        for (index, label) in readings.into_iter().enumerate() {
                            let (font_size, weight) =
                                if index == 0 { (slot * 0.86, 700.0) } else { (slot * 0.73, 550.0) };
                            let line = Line::new(&label, font_size, weight);
                            let line = if line.text.width > available.x {
                                Line::new(&label, font_size * available.x / line.text.width, weight)
                            } else {
                                line
                            };
                            let center = vec2(floor.center().x, top + (index as f32 + 0.5) * slot);
                            let text: Text = line.at(Vec2::ZERO).centered(center);
                            let color: Vec4 = if index == 0 { vec3(1.0, 0.88, 0.71) } else { vec3(0.90, 0.86, 0.80) }
                                .extend(1.0 - opacity);
                            frame.shader("power meter text").with((text, color)).shape(|_| text).paint(|_, _| color);
                        }
                    }
                    if opacity > 0.0
                        && let Some(graph) = PowerGraph::new(scene, globals.camera, size, opacity)
                    {
                        let panel_size = graph.panel.size();
                        let panel: Quad = Quad::new(graph.panel.center(), panel_size, Vec2::X);
                        let corner: f32 = (panel_size.y * 0.045).clamp(2.5, 17.0);
                        frame
                            .shader("power graph panel")
                            .with((panel, opacity, corner))
                            .shape(|_| Shape::rounded_rect(panel, corner))
                            .paint(|_, surface| {
                                let local = panel.local(surface.pixel) / panel.size;
                                vec3(0.067, 0.092, 0.098)
                                    .lerp(vec3(0.112, 0.148, 0.143), 0.5 - local.y)
                                    .extend(opacity * 0.97)
                            });
                        let origin = graph.panel.min;
                        let pad = panel_size.x * 0.065;
                        let chart_min: Vec2 = graph.plot.min;
                        let chart_size: Vec2 = graph.plot.size();
                        let probe: f32 = globals.power_probe;
                        if let Some(range) = power_range {
                            let vertical_range: Vec2 = range;
                            frame
                                .shader("power graph trace")
                                .with((power_samples, chart_min, chart_size, vertical_range, opacity, probe))
                                .bounds(graph.plot)
                                .paint(|_, surface| {
                                    let uv = ((surface.pixel - chart_min) / chart_size).clamp(Vec2::ZERO, Vec2::ONE);
                                    let grid = ((uv.y * 3.0 + 0.5).fract_gl() - 0.5).abs() * chart_size.y / 3.0;
                                    let axis = if probe >= 0.0 {
                                        style::coverage((uv.x - probe).abs() * chart_size.x - 0.55, 1.0) * 0.70
                                    } else {
                                        0.0
                                    };
                                    let grid = (style::coverage(grid - 0.42, 1.0) * 0.25).max(axis);
                                    let x = uv.x * (POWER_BUCKETS - 1) as f32;
                                    let index = (x as usize).min(POWER_BUCKETS - 2);
                                    let a = power_samples[index];
                                    let b = power_samples[index + 1];
                                    if a <= POWER_MISSING || b <= POWER_MISSING {
                                        return vec4(0.50, 0.65, 0.64, grid * opacity);
                                    }
                                    let t = x - index as f32;
                                    let span = vertical_range.y - vertical_range.x;
                                    let y = 1.0 - (a.lerp(b, t) - vertical_range.x) / span;
                                    let distance = (uv.y - y) * chart_size.y;
                                    let slope =
                                        (b - a) * chart_size.y * (POWER_BUCKETS - 1) as f32 / (span * chart_size.x);
                                    let line_distance = distance.abs() / (1.0 + slope * slope).sqrt();
                                    let reveal = ((opacity - uv.x) * chart_size.x + 0.5).clamp(0.0, 1.0);
                                    let stroke = style::coverage(line_distance - 1.2, 1.0) * reveal;
                                    let fill = style::coverage(-distance, 1.0) * (1.0 - uv.y) * 0.52 * reveal;
                                    vec4(0.49, 0.91, 0.77, grid.max(stroke).max(fill) * opacity)
                                });
                        }
                        let label = match (&scene.power_history, power_range) {
                            (_, Some(_)) => "24-hour power",
                            (None, None) => "Loading power history…",
                            _ => "Power history unavailable",
                        };
                        let ceiling = power_range.map_or_else(String::new, |range| format!("{:.0} W", range.y));
                        let inspected = (probe >= 0.0 && power_range.is_some()).then(|| {
                            let x = probe * (POWER_BUCKETS - 1) as f32;
                            let index = (x as usize).min(POWER_BUCKETS - 2);
                            let (a, b) = (power_samples[index], power_samples[index + 1]);
                            let watts = (a > POWER_MISSING && b > POWER_MISSING).then(|| a.lerp(b, x - index as f32));
                            let minutes = ((1.0 - probe) * 24.0 * 60.0).round() as u32;
                            let time = format!("{} h {:02} m ago", minutes / 60, minutes % 60);
                            (watts.map_or_else(|| "No reading".into(), |watts| format!("{watts:.0} W")), time)
                        });
                        let current = inspected.as_ref().map_or_else(
                            || scene.energy.watts.map_or_else(String::new, |watts| format!("{watts:.0} W")),
                            |(watts, _)| watts.clone(),
                        );
                        let title_size = (panel_size.y * 0.089).clamp(9.0, 30.0);
                        let tick_size = (panel_size.y * 0.066).clamp(8.0, 24.0);
                        let right = panel_size.x - pad;
                        let title_y = panel_size.y * 0.115;
                        let footer_y = panel_size.y * 0.927;
                        let labels = [
                            (label, origin + vec2(pad, title_y), title_size, 650.0, false),
                            (current.as_str(), origin + vec2(right, title_y), title_size, 700.0, true),
                            (ceiling.as_str(), origin + vec2(pad, panel_size.y * 0.225), tick_size, 550.0, false),
                            (
                                if inspected.is_some() { "" } else { "−24 h" },
                                origin + vec2(pad, footer_y),
                                tick_size,
                                550.0,
                                false,
                            ),
                            (
                                inspected.as_ref().map_or("Now", |(_, time)| time),
                                origin + vec2(right, footer_y),
                                tick_size,
                                550.0,
                                true,
                            ),
                        ];
                        for (label, position, size, weight, right) in labels {
                            if label.is_empty() {
                                continue;
                            }
                            let line = Line::new(label, size, weight);
                            if line.text.width > panel_size.x * if size > tick_size { 0.60 } else { 0.85 } {
                                continue;
                            }
                            let text: Text =
                                if right { line.at(Vec2::ZERO).right(position) } else { line.at(position) };
                            let color: Vec4 = vec4(0.82, 0.91, 0.87, opacity);
                            frame.shader("power graph label").with((text, color)).shape(|_| text).paint(|_, _| color);
                        }
                    }
                }
                forecast::draw(&mut frame, globals, scene, size);
                if dimmer.active() {
                    let margin = dimmer.marker_radius.max(dimmer.radius * 3.2) + 32.0;
                    let bounds = Rect::new(
                        vec2(dimmer.handle.x - margin, dimmer.track.x.min(dimmer.anchor.y) - margin),
                        vec2(dimmer.handle.x + margin, dimmer.track.y.max(dimmer.anchor.y) + margin),
                    );
                    frame
                        .shader("light dimmer")
                        .bounds(bounds)
                        .paint(|frame, surface| dimmer::paint(frame.globals.dimmer, surface.pixel));
                }
            });
        });
        self.rendered_revisions = result.is_ok().then_some(revisions);
        result
    }
}

fn shade(
    map: Map,
    blockers: &[Blocker],
    blocker_bins: &[UVec2],
    blocker_indices: &[u32],
    marks: &[Mark],
    bins: &[UVec2],
    indices: &[u32],
    paths: &[UVec3],
    sources: &[Source],
    light: &Image,
    point: Vec2,
    lean: Vec2,
    pixel: f32,
    sun: Sun,
    dimmer: LightDimmer,
    outside_weather: WeatherCondition,
    weather_time: f32,
    house_bounds: Rect,
) -> Vec3 {
    let range = map.indices(bins, point);
    let uv = map.uv(point);
    let falloff = ((uv - 0.5) * vec2(1.3, 0.9)).length_squared();
    let grid = ((point + 0.5).fract_gl() - 0.5).abs().min_element();

    let mut floor = Vec3::ZERO;
    let mut floor_finish = Vec4::ZERO;
    let mut floor_sheen = 0.0;
    let mut floor_alpha = 0.0;
    let mut foreground = Surface::EMPTY;
    let mut behind = Surface::EMPTY;
    let mut glass = Surface::EMPTY;
    let mut wall_cap = 0.0;
    let mut exterior_cap = 0.0;
    let mut bevel = Vec2::ZERO;
    let cap_point = point - lean * WALL_TOP;
    let edge_samples = vec2(0.006, 0.008);
    for offset in range.x..range.y {
        let mark = marks[indices[offset as usize] as usize];
        if dimmer.active() && mark.quad.center == dimmer.fixture && matches!(mark.kind, Kind::Downlight | Kind::Lamp) {
            continue;
        }
        if mark.layer == FLOOR {
            let d = mark.distance(point);
            let fill = style::coverage(d, pixel);
            if fill > 0.0 {
                let (albedo, finish, sheen) = style::floor_sample(mark, point, lean, pixel);
                floor += albedo * fill;
                floor_finish += finish * fill;
                floor_sheen += sheen * fill;
                floor_alpha += fill;
            }
        } else {
            if mark.layer == WALL && mark.blocks_light() {
                let sample = style::coverage(mark.distance(cap_point), pixel);
                wall_cap += sample;
                if mark.kind == Kind::ExteriorWall {
                    exterior_cap += sample;
                }
                bevel += vec2(
                    style::coverage(mark.distance(cap_point - edge_samples), pixel),
                    style::coverage(mark.distance(cap_point + edge_samples), pixel),
                );
                continue;
            }
            let surface = projection::paint(mark, point, lean, pixel);
            if surface.alpha > 0.0 {
                if mark.kind == Kind::GlassPane {
                    if surface.height >= glass.height {
                        glass = surface;
                    }
                } else if surface.height >= foreground.height {
                    behind = foreground;
                    foreground = surface;
                } else if surface.height >= behind.height {
                    behind = surface;
                }
            }
        }
    }

    // The wall runs partition one cap. Add their antialias coverage at shared edges.
    if wall_cap > 0.0 {
        let shade = 1.0 + 0.15 * (bevel.y.min(1.0) - bevel.x.min(1.0));
        let cap = Surface {
            color: style::wall_top(cap_point, pixel, exterior_cap / wall_cap) * shade,
            alpha: wall_cap.min(1.0),
            height: WALL_TOP,
            ..Surface::EMPTY
        };
        if cap.height >= foreground.height {
            behind = foreground;
            foreground = cap;
        } else if cap.height >= behind.height {
            behind = cap;
        }
    }

    let floor = if floor_alpha > 0.0 {
        let response = (floor + vec3(0.80, 0.76, 0.68) * floor_sheen) / floor_alpha;
        Surface {
            alpha: floor_alpha.min(1.0),
            color: response * vec3(0.18, 0.22, 0.25),
            response,
            receiver: point,
            normal: Vec3::Z,
            finish: floor_finish.truncate().normalize_or_zero().extend(floor_finish.w / floor_alpha),
            height: 0.0,
            ..Surface::EMPTY
        }
    } else {
        Surface::EMPTY
    };
    if glass.height < foreground.height {
        glass.alpha = 0.0;
    }

    let mut color = if floor.alpha < 1.0 && behind.alpha < 1.0 && foreground.alpha < 1.0 {
        let shade = 0.55 + 0.45 / (1.0 + falloff);
        let grid = style::coverage(grid - 0.0028, pixel) * (1.0 - pixel * 32.0).clamp(0.0, 1.0);
        let distance = (house_bounds.min - point).max(point - house_bounds.max).max(Vec2::ZERO).length();
        let fade = distance.smoothstep(0.0, 2.0);
        let sky = weather::scene(
            weather_time,
            point - house_bounds.center(),
            pixel,
            weather::sky_phase(sun.direction.z),
            outside_weather,
            fade,
        );
        (vec3(0.012, 0.018, 0.026) + sky * 0.48) * shade + vec3(0.016, 0.021, 0.022) * grid * (1.0 - 0.55 * fade)
    } else {
        Vec3::ZERO
    };
    // Select the gloss sample before compositing. Flat materials only need diffuse lighting.
    let front_weight = if foreground.finish.w > 0.0 { foreground.alpha } else { 0.0 };
    let behind_weight = if behind.finish.w > 0.0 { behind.alpha * (1.0 - foreground.alpha) } else { 0.0 };
    let floor_weight =
        if floor.finish.w > 0.0 { floor.alpha * (1.0 - foreground.alpha) * (1.0 - behind.alpha) } else { 0.0 };
    let (reflection, reflect_weight) = if floor_weight > front_weight.max(behind_weight) {
        (0, floor_weight * 0.14)
    } else if behind_weight > front_weight {
        (1, behind_weight)
    } else {
        (2, front_weight)
    };
    let mut highlight = Vec3::ZERO;
    for index in 0..4 {
        let mut surface = match index {
            0 => floor,
            1 => behind,
            2 => foreground,
            _ => glass,
        };
        if surface.alpha <= 0.0 || (index < 2 && foreground.alpha >= 1.0) || (index == 0 && behind.alpha >= 1.0) {
            continue;
        }
        let glossy = index == reflection && reflect_weight > 0.0;
        if !glossy {
            surface.finish = Vec4::ZERO;
        }
        let mut irradiance = Vec3::ZERO;
        if glossy || surface.response.max_element() > 0.0 {
            let view = (-lean).extend(1.0).normalize();
            let (direct, specular) = shadows::evaluate(map, paths, blockers, sources, surface, view, sun);
            let height = surface.height / HEIGHT_SCALE + surface.normal.z * 0.004;
            let bounce = if surface.thin_cap || surface.normal.z == 0.0 {
                // The cache stores upward-facing probes. Interpolate on thin caps
                // and sample in front of vertical faces to keep contact shading smooth.
                let receiver = surface.receiver + surface.normal.truncate() * (illumination::TEXEL * 0.5);
                light.sample_raw(map.uv(receiver))
            } else {
                illumination::sample(
                    map,
                    blockers,
                    blocker_bins,
                    blocker_indices,
                    light,
                    surface.receiver.extend(height),
                )
            };
            let indirect = bounce.truncate();
            // Lift the low end of the indirect response so faint reflected
            // light reads in shadow, with diminishing gain in bright rooms.
            let fill = 1.0 + 3.8 / (1.0 + indirect.max_element() * 22.0);
            irradiance = direct + indirect * fill;
            surface.color *= 0.48 + 0.52 * bounce.w;
            if glossy {
                highlight = specular * reflect_weight;
            }
        }
        color = color.lerp(surface.lit(irradiance), surface.alpha);
    }
    color += highlight * (1.0 - glass.alpha);

    // A gentle shoulder keeps the wood and fabric colors intact under bright window light.
    let mapped = color / (Vec3::ONE + color * 0.72);
    mapped.max(Vec3::ZERO).sqrt()
}
