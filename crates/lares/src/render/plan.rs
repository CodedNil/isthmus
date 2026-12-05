//! Screen-resolution direct lighting with a world-space cache for diffuse bounce light.
use super::{
    Frame, Globals, LightDimmer, Renderer, Scene, Sun, WALL_HEIGHT, dimmer,
    geometry::{layout, motion::Mover},
    illumination::{self, Blocker, Map, Source},
    light::photometry,
    plants::is_plant,
    projection::{self, Surface},
    shadows,
    style::{self, FLOOR, FURNITURE, HEIGHT_SCALE, Mark, RUG, WALL, WALL_TOP},
};
use crate::{
    home::{Kind, Object},
    net::EnergyReadings,
    presence::Ghost,
};
use isthmus::{RenderError, Resident, SurfaceHandle, prelude::*};
use isthmus_2d::{Line, Quad, Rect, Sdf as _, Shape, Text, install_fonts};
use std::{ops::Range, sync::OnceLock};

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
}

impl View {
    pub fn new(gpu: &mut Renderer, scene: &Scene) -> Self {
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
        let marks: &[Mark] = &self.marks;
        let bins: &[UVec2] = &self.bins;
        let indices: &[u32] = &self.indices;
        let sources: &[Source] = &self.sources;
        let paths: &[UVec3] = &self.paths;
        let blockers: &[Blocker] = &self.blockers;
        let blocker_bins: &[UVec2] = &self.blocker_bins;
        let blocker_indices: &[u32] = &self.blocker_indices;
        let dimmer = globals.dimmer;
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
                    .with((map, marks, bins, indices, paths, blockers, sources, light, blocker_bins, blocker_indices))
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
                        )
                        .extend(1.0)
                    });
                for person in people {
                    let (projected, scale) = globals.camera.project(person.position);
                    if !scale.is_finite() || scale <= 0.0 || !projected.is_finite() {
                        continue;
                    }
                    let center: Vec2 = size * 0.5 + projected;
                    let radius: f32 = 0.27 * scale;
                    let opacity: f32 = person.opacity;
                    let dot_strength: f32 = if person.height_bounds.is_some() { 0.20 } else { 0.94 };
                    frame
                        .shader("plan presence")
                        .with((center, radius, opacity, dot_strength))
                        .bounds(Rect::from_center_size(center, Vec2::splat(radius * 2.0 + 4.0)))
                        .paint(|_frame, surface| {
                            let d = Shape::circle(center, radius).distance_at(surface.pixel);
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
                        let bounds =
                            Rect::new(center.min(start).min(tip), center.max(start).max(tip)).expanded(width + 2.0);
                        frame
                            .shader("presence height")
                            .with((center, start, tip, width, opacity))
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
                                let cap = style::coverage((surface.pixel - tip).length() - width, 1.0) * 0.86;
                                vec3(0.57, 0.96, 0.84).extend(guide.max(body).max(cap) * opacity)
                            });
                    }
                }
                if let Some(anchor) = scene.power_meter
                    && scene.energy != EnergyReadings::default()
                {
                    let (offset, scale) = globals.camera.project(anchor);
                    let scale: f32 = scale;
                    let center: Vec2 = size * 0.5 + offset;
                    let extent: Vec2 = vec2(0.91, 0.72) * scale;
                    if extent.x >= 34.0
                        && !Rect::from_center_size(center, extent).intersection(Rect::new(Vec2::ZERO, size)).is_empty()
                    {
                        static POWER_METER_FONT: OnceLock<()> = OnceLock::new();
                        POWER_METER_FONT.get_or_init(|| {
                            install_fonts([include_bytes!("../../../cantus/assets/NotoSans-Variable.ttf").as_slice()]);
                        });
                        let readings = [
                            (
                                scene.energy.watts.map_or_else(|| "— W".into(), |v| format!("{v:.0} W")),
                                -0.18,
                                0.23,
                                700.0,
                            ),
                            (
                                scene.energy.today_kwh.map_or_else(|| "— kWh".into(), |v| format!("{v:.1} kWh")),
                                0.045,
                                0.17,
                                550.0,
                            ),
                            (
                                scene.energy.today_gbp.map_or_else(|| "£—".into(), |v| format!("£{v:.2}")),
                                0.23,
                                0.17,
                                550.0,
                            ),
                        ];
                        for (index, (label, y, font_size, weight)) in readings.into_iter().enumerate() {
                            let line = Line::new(&label, font_size * scale, weight);
                            let text: Text = line.at(Vec2::ZERO).centered(center + vec2(0.0, y * scale));
                            let color: Vec4 =
                                if index == 0 { vec4(1.0, 0.88, 0.71, 1.0) } else { vec4(0.90, 0.86, 0.80, 1.0) };
                            frame.shader("power meter text").with((text, color)).shape(|_| text).paint(|_, _| color);
                        }
                    }
                }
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
) -> Vec3 {
    let range = map.indices(bins, point);
    let uv = map.uv(point);
    let falloff = ((uv - 0.5) * vec2(1.3, 0.9)).length_squared();
    let grid = ((point + 0.5).fract_gl() - 0.5).abs().min_element();
    let paper = vec3(0.015, 0.026, 0.031) * (0.55 + 0.45 / (1.0 + falloff))
        + vec3(0.011, 0.015, 0.014) * style::coverage(grid - 0.0028, pixel) * (1.0 - pixel * 32.0).clamp(0.0, 1.0);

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

    // Select the gloss sample before compositing. Flat materials only need diffuse lighting.
    let mut color = paper;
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
