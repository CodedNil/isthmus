//! Screen-resolution direct lighting with a world-space cache for diffuse bounce light.
use super::{
    Frame, Globals, Renderer, Scene, Sun,
    geometry::{layout, motion::Mover},
    illumination::{self, Map, Source},
    plants::is_plant,
    projection::{self, Surface},
    shadows,
    style::{self, FLOOR, FURNITURE, Mark, RUG, WALL, WALL_COLOR, WALL_TOP},
};
use crate::{home::Kind, presence::Ghost};
use isthmus::{RenderError, Resident, SurfaceHandle, prelude::*};
use isthmus_2d::{Rect, Sdf as _, Shape};

fn marks(scene: &Scene, order: &[usize]) -> Vec<(Mark, f32)> {
    let mut marks: Vec<_> = scene.floors.iter().map(|&item| (Mark::new(item, FLOOR), -1.0)).collect();
    marks.extend(scene.walls.iter().map(|&item| (Mark::new(item, WALL), -1.0)));
    for &index in order {
        let item = scene.objects[index];
        let layer = match item.kind {
            Kind::Rug => RUG,
            _ => FURNITURE,
        };
        let reach = scene.movers().iter().find(|mover| mover.index() == index).map_or(-1.0, Mover::reach);
        let mut mark = Mark::new(item, layer);
        if is_plant(mark.kind) {
            let reach = mark.quad.size.min_element() * 0.55 + 0.07;
            mark.plant_clearance = layout::plant_clearance(mark.quad.center, reach, &scene.walls);
        }
        match mark.kind {
            Kind::Bed => marks.extend(mark.bed().into_iter().map(|part| (part, reach))),
            Kind::Sofa => marks.extend(mark.sofa().into_iter().map(|part| (part, reach))),
            Kind::Chair => marks.extend(mark.desk_chair().into_iter().map(|part| (part, reach))),
            Kind::DiningChair => marks.extend(mark.dining_chair().into_iter().map(|part| (part, reach))),
            Kind::Toilet => marks.extend(mark.toilet().into_iter().map(|part| (part, reach))),
            Kind::Window => marks.extend(mark.window().into_iter().map(|part| (part, reach))),
            _ => marks.push((mark, reach)),
        }
    }
    marks
}

fn bins(map: Map, marks: &[(Mark, f32)]) -> (Vec<UVec2>, Vec<u32>) {
    let mut tile_contents = vec![Vec::new(); (map.tiles.x * map.tiles.y) as usize];
    for (index, &(mark, reach)) in marks.iter().enumerate() {
        let quad = mark.quad;
        // Moving silhouettes may turn while they slide. Bin their whole sweep once.
        let bounds = if reach >= 0.0 {
            Rect::from_center_size(quad.center, Vec2::splat(quad.size.length() + 2.0 * reach))
        } else {
            Rect::from(quad)
        };
        // Cover both the distance-field search radius and the maximum perspective cap displacement.
        let bounds = bounds.expanded(illumination::REACH + 0.08);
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
    scene
        .objects
        .iter()
        .filter_map(|item| {
            let center = item.pos.truncate();
            if item.kind == Kind::Window {
                let outward = vec2(-item.rotation.x, item.rotation.y);
                // Put the emitting line just inside the reveal.
                Some(Source {
                    center: center - outward * 0.075,
                    outward,
                    half_width: item.size.x * 0.48,
                    height: item.pos.z,
                    half_height: item.size.z * 0.48,
                    radius: 0.0,
                    color: Vec3::ZERO,
                })
            } else if item.is_light() {
                let (radius, power) = if item.kind == Kind::Lamp { (0.24, 0.68) } else { (0.22, 0.54) };
                Some(Source {
                    center,
                    outward: Vec2::ZERO,
                    half_width: 0.0,
                    height: item.pos.z,
                    half_height: 0.0,
                    radius,
                    color: item.emission_color * (item.emission * power),
                })
            } else {
                None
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
    field: (SurfaceHandle, Image),
    direct: (SurfaceHandle, Image),
    bounce: [(SurfaceHandle, Image); 2],
    order: Vec<usize>,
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
        let marks = marks(scene, &order);
        let (bins, indices) = bins(map, &marks);
        let sources = sources(scene);
        let paths = shadows::paths(map, &sources, &marks);
        let mut image = || gpu.add_image_format(pixels.to_array(), TextureFormat::Rgba16Float);
        let (field, direct, bounce) = (image(), image(), [image(), image()]);
        Self {
            map,
            field,
            direct,
            bounce,
            marks: gpu.resident(marks.into_iter().map(|(mark, _)| mark).collect()),
            bins: gpu.resident(bins),
            indices: gpu.resident(indices),
            sources: gpu.resident(sources),
            paths: gpu.resident(paths),
            order,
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
        let relight = self.rendered_revisions.is_none_or(|(_, light)| light != revisions.1);
        let rebuild_field = self.rendered_revisions.is_none_or(|(geometry, _)| relight && geometry != revisions.0);
        if self.rendered_revisions != Some(revisions) {
            let marks = marks(scene, &self.order);
            self.marks.update(0..marks.len(), |target| {
                for (slot, (mark, _)) in target.iter_mut().zip(marks) {
                    *slot = mark;
                }
            });
        }
        if relight {
            let sources = sources(scene);
            self.sources.update(0..sources.len(), |target| target.copy_from_slice(&sources));
        }
        let map: Map = self.map;
        let marks: &[Mark] = &self.marks;
        let bins: &[UVec2] = &self.bins;
        let indices: &[u32] = &self.indices;
        let sources: &[Source] = &self.sources;
        let paths: &[UVec3] = &self.paths;
        let field: &Image = &self.field.1;
        let direct: &Image = &self.direct.1;
        let result = gpu.render(|render| {
            let bounds = Rect::new(Vec2::ZERO, map.size);
            if rebuild_field {
                render.surface("2D distance field", self.field.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan field")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((map, marks, bins, indices))
                        .bounds(bounds)
                        .paint(|_frame, surface| {
                            illumination::geometry(map, map.origin + surface.pixel, marks, bins, indices)
                        });
                });
            }
            if relight {
                render.surface("2D bounce input", self.direct.0, map.size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan direct")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((map, field, marks, paths, sources))
                        .bounds(bounds)
                        .paint(|frame, surface| {
                            let point = illumination::receiver(map, field, map.origin + surface.pixel);
                            shadows::direct(map, paths, marks, sources, point, frame.globals.sun).extend(1.0)
                        });
                });
                for (index, target) in self.bounce.iter().enumerate() {
                    let incoming: &Image = if index == 0 { direct } else { &self.bounce[index - 1].1 };
                    let phase: f32 = 0.09 + index as f32 * 0.26;
                    let prior: f32 = index as f32;
                    let label = if index == 0 { "2D first bounce" } else { "2D second bounce" };
                    render.surface(label, target.0, map.size, globals, |mut frame: Frame<'_>| {
                        frame
                            .shader("plan bounce")
                            .format(TextureFormat::Rgba16Float)
                            .blend(Blend::Raw)
                            .with((map, field, incoming, direct, phase, prior))
                            .bounds(bounds)
                            .paint(|_frame, surface| {
                                illumination::bounce(
                                    map,
                                    field,
                                    incoming,
                                    direct,
                                    map.origin + surface.pixel,
                                    phase,
                                    prior,
                                )
                                .extend(1.0)
                            });
                    });
                }
            }
            let light: &Image = &self.bounce[1].1;
            render.surface("2D plan", output, size, globals, |mut frame: Frame<'_>| {
                frame
                    .shader("plan color")
                    .blend(Blend::Replace)
                    .with((map, marks, bins, indices, paths, sources, light))
                    .bounds(Rect::new(Vec2::ZERO, size))
                    .paint(|frame, surface| {
                        let (point, sweep, pixel) =
                            frame.globals.camera.sightline(surface.pixel - frame.screen_size * 0.5);
                        shade(map, marks, bins, indices, paths, sources, light, point, sweep, pixel, frame.globals.sun)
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
                    frame
                        .shader("plan presence")
                        .with((center, radius, opacity))
                        .bounds(Rect::from_center_size(center, Vec2::splat(radius * 2.0 + 4.0)))
                        .paint(|_frame, surface| {
                            let d = Shape::circle(center, radius).distance_at(surface.pixel);
                            let ring = style::coverage(d.abs() - 1.10, 1.0);
                            let dot = style::coverage(d + radius * 0.67, 1.0);
                            vec3(0.57, 0.96, 0.84).extend(opacity * (ring * 0.79 + dot * 0.94))
                        });
                }
            });
        });
        self.rendered_revisions = result.is_ok().then_some(revisions);
        result
    }
}

fn shade(
    map: Map,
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
    let mut shadow: f32 = 0.0;
    let mut foreground = Surface::EMPTY;
    let mut behind = Surface::EMPTY;
    let mut glass = Surface::EMPTY;
    let mut wall_cap = 0.0;
    let mut contact_distance: f32 = 0.18;
    for offset in range.x..range.y {
        let mark = marks[indices[offset as usize] as usize];
        if mark.layer == FLOOR {
            let d = mark.distance(point);
            let fill = style::coverage(d, pixel);
            shadow = shadow.max((1.0 - (d / 0.44).clamp(0.0, 1.0)).powi(3));
            if fill > 0.0 {
                let (albedo, finish, sheen) = style::floor_sample(mark, point, lean, pixel);
                floor += albedo * fill;
                floor_finish += finish * fill;
                floor_sheen += sheen * fill;
                floor_alpha += fill;
            }
        } else {
            if mark.layer == WALL {
                let gap = mark.distance(point - vec2(0.034, 0.055));
                shadow = shadow.max((1.0 - (gap / 0.42).clamp(0.0, 1.0)).powi(3));
                if mark.blocks_light() {
                    wall_cap += style::coverage(mark.distance(point - lean * WALL_TOP), pixel);
                }
            }
            if mark.solid && mark.kind != Kind::GlassPane {
                contact_distance = contact_distance.min(mark.distance(point));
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
        let cap = Surface { color: WALL_COLOR, alpha: wall_cap.min(1.0), height: WALL_TOP, ..Surface::EMPTY };
        if cap.height >= foreground.height {
            behind = foreground;
            foreground = cap;
        } else if cap.height >= behind.height {
            behind = cap;
        }
    }

    let receive = |point: Vec2| {
        shadows::direct(map, paths, marks, sources, point, sun) + light.sample_raw(map.uv(point)).truncate()
    };
    let contact = 0.72 + 0.28 * (contact_distance / 0.18).clamp(0.0, 1.0);
    let mut color = paper * (1.0 - shadow * 0.83);
    if foreground.alpha < 1.0 && behind.alpha < 1.0 && floor_alpha > 0.0 {
        let lit = vec3(0.18, 0.22, 0.25) + receive(point);
        color = color * (1.0 - floor_alpha.min(1.0))
            + (floor + vec3(0.80, 0.76, 0.68) * floor_sheen) * (lit * contact / floor_alpha.max(1.0));
    }
    if foreground.alpha < 1.0 && behind.alpha > 0.0 {
        color = color.lerp(behind.lit(receive(behind.receiver)), behind.alpha);
    }
    if foreground.alpha > 0.0 {
        let irradiance =
            if foreground.response.max_element() > 0.0 { receive(foreground.receiver) } else { Vec3::ZERO };
        let lit = foreground.lit(irradiance);
        color = color.lerp(if foreground.height < 0.004 { lit * contact } else { lit }, foreground.alpha);
    }
    // Only the dominant visible surface needs a specular evaluation at an antialiased edge.
    let mut reflective = foreground;
    let mut weight = if foreground.finish.w > 0.0 { foreground.alpha } else { 0.0 };
    let behind_weight = behind.alpha * (1.0 - foreground.alpha);
    if behind.finish.w > 0.0 && behind_weight > weight {
        reflective = behind;
        weight = behind_weight;
    }
    let floor_weight = floor_alpha.min(1.0) * (1.0 - foreground.alpha) * (1.0 - behind.alpha);
    if floor_finish.w > 0.0 && floor_weight > weight {
        let finish = floor_finish.truncate().normalize_or_zero().extend(floor_finish.w / floor_alpha);
        reflective = Surface { receiver: point, height: 0.0, finish, ..Surface::EMPTY };
        weight = floor_weight * 0.14;
    }
    if weight > 0.0 {
        let view = (-lean).extend(1.0).normalize();
        color += shadows::reflection(map, paths, marks, sources, reflective, view, sun) * weight;
    }
    if glass.alpha > 0.0 && glass.height >= foreground.height {
        color = color.lerp(glass.lit(receive(glass.receiver)), glass.alpha);
    }

    // A gentle shoulder keeps the wood and fabric colors intact under bright window light.
    let mapped = color / (Vec3::ONE + color * 0.72);
    mapped.max(Vec3::ZERO).sqrt()
}
