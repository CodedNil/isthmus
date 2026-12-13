//! Screen-resolution direct lighting with a world-space cache for diffuse bounce light.
use super::{
    Frame, Globals, Program, Renderer,
    geometry::{camera::Perspective, layout},
    light::{
        illumination::{self, Blocker, Floor, Grid, Map, Source, TILE},
        photometry,
        shadows::{self, Lights},
        sun::Sun,
    },
    overlay::{Overlays, airflow, badges, bulbs, climate_controls, dimmer, equipment, forecast, monitor, presence},
    scene::Scene,
    surface::{HEIGHT_SCALE, Layer, Mark, plants::is_plant},
    weather::sky_phase,
};
use crate::{
    client::{calibration::Calibration, presence::Ghost},
    floor_plan::model::{Kind, Object},
};
use groups::GroupFields;
use isthmus::{Render, RenderError, Resident, SurfaceHandle};
use isthmus_2d::{install_fonts, prelude::*};
use paint::{background, floor_cache, shade, sky_field};
use std::{
    array,
    hash::{DefaultHasher, Hasher},
    mem::swap,
    ops::Range,
    sync::Once,
    time::Instant,
};

mod damage;
mod groups;
mod materials;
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

fn blocker(mark: Mark, moving: bool) -> Option<Blocker> {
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
            moving,
        }
    })
}

fn update_blockers(
    items: &mut Resident<Blocker>,
    slots: Range<usize>,
    marks: impl Iterator<Item = Mark>,
    moving: bool,
) {
    items.update(slots, |target| {
        for (slot, block) in target.iter_mut().zip(marks.filter_map(|mark| blocker(mark, moving))) {
            *slot = block;
        }
    });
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
        .map(|(item, target)| {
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
                let color = target.truncate() * (target.w * peak * 1.65);
                let direct_color = if cfg!(feature = "android") {
                    Vec3::ZERO
                } else {
                    item.emission_color * (item.emission * peak * 1.65)
                };
                Source { center, height, radius: 0.22, beam_exponent, color, direct_color, ..Source::default() }
            }
        })
        .collect()
}

const MOBILE_PLAN_SIZE: f32 = 960.0;

struct PlanImage {
    camera: Perspective,
    region: Rect,
    surface: SurfaceHandle,
    image: Image,
    flooring: (SurfaceHandle, Image),
    damage: (SurfaceHandle, Image),
    damage_movers: Option<u32>,
    previous: (SurfaceHandle, Image),
    scratch: (SurfaceHandle, Image),
    mix: f32,
    fading: bool,
    target_lighting: bool,
    sky: (SurfaceHandle, Image),
    sky_stamp: Option<(Vec3, [f32; 4])>,
}

impl PlanImage {
    fn new(gpu: &mut Renderer, camera: Perspective, map: Map) -> Self {
        let bounds = Rect::new(map.origin, map.origin + map.tiles.as_vec2() * TILE);
        let projected = camera.project_rect(bounds, 0.0);
        let region = Rect::new(projected.min.floor(), projected.max.ceil()).intersection(camera.screen());
        // Keep the costly floor-plan pass within the mobile fragment budget. The final
        // composite and controls still use the window's native resolution.
        let size = region.size();
        let raster =
            if cfg!(feature = "android") { size * (MOBILE_PLAN_SIZE / size.max_element()).min(3.0) } else { size };
        let raster = raster.round().max(Vec2::ONE).as_uvec2().to_array();
        let (surface, image) = gpu.add_image_format(raster, TextureFormat::Rgba16Float);
        let damage = gpu.add_image_format(raster.map(|side| side.div_ceil(damage::BLOCK)), TextureFormat::Rgba16Float);
        let flooring = gpu.add_image_format(raster, TextureFormat::Rgba32Float);
        let previous = gpu.add_image_format(raster, TextureFormat::Rgba16Float);
        let scratch = gpu.add_image_format(raster, TextureFormat::Rgba16Float);
        // Cloud and fog colour are smooth across several pixels. Keep grid and precipitation at full resolution.
        let sky_size = camera.viewport.as_uvec2().to_array().map(|length| length.div_ceil(4));
        let sky = gpu.add_image_format(sky_size, TextureFormat::Rgba16Float);
        Self {
            camera,
            region,
            surface,
            image,
            flooring,
            damage,
            damage_movers: None,
            previous,
            scratch,
            mix: 1.0,
            fading: false,
            target_lighting: false,
            sky,
            sky_stamp: None,
        }
    }
}

pub struct View {
    map: Map,
    mesh: Spatial<Mark>,
    materials: Option<Image>,
    floors: Resident<Floor>,
    /// Where the marks of the floors end, then those of the walls.
    architecture: UVec2,
    sources: Resident<Source>,
    paths: Resident<u32>,
    blockers: Spatial<Blocker>,
    /// Bounce lighting uses the endpoints so it can be blended during motion.
    probe_blockers: Resident<Blocker>,
    damage_dependencies: Resident<damage::Bin>,
    damage_heights: Vec2,
    probe_heights: (SurfaceHandle, Image),
    probe_visibility: (SurfaceHandle, Image),
    startup_rows: u32,
    transport: (SurfaceHandle, Image),
    indirect: (SurfaceHandle, Image),
    fade: LightFade,
    groups: GroupFields,
    rendered_sun: Option<Sun>,
    rendered_blockers: Option<u64>,
    plan: Option<PlanImage>,
    rendered: Option<(u64, u64)>,
    dynamic_objects: Vec<DynamicObject>,
}

struct DynamicObject {
    index: usize,
    drawn: Object,
    probe_pose: Option<(usize, Object)>,
    marks: Range<usize>,
    blockers: Range<usize>,
}

struct LightFade {
    previous: (SurfaceHandle, Image),
    mixed: (SurfaceHandle, Image),
    recent: [CachedField; 3],
    next: usize,
    since: Option<Instant>,
    mix: f32,
    target_queued: bool,
    traced: bool,
    motion: Vec<(usize, f32)>,
}

fn copy_mix(frame: &mut Frame<'_>, first: &Image, second: &Image, amount: f32, size: Vec2, texel: f32) {
    frame
        .shader("plan copy or blend")
        .format(TextureFormat::Rgba16Float)
        .blend(Blend::Raw)
        .with((first, second, amount, texel))
        .bounds(Rect::new(Vec2::ZERO, size))
        .paint(|_, surface| {
            let cell = (surface.pixel / texel).as_ivec2();
            if amount <= 0.0 {
                first.texel(cell)
            } else if amount >= 1.0 {
                second.texel(cell)
            } else {
                let from = first.texel(cell);
                // Equal samples stay bit-identical across a lighting fade.
                from + (second.texel(cell) - from) * amount
            }
        });
}

struct CachedField {
    field: (SurfaceHandle, Image),
    stamp: Option<(u64, Sun, Vec<Vec3>)>,
}

enum FieldUpdate {
    Reuse,
    Compose(groups::Composition),
    Trace(Option<groups::Learning>),
}

impl LightFade {
    fn exchange(
        &mut self,
        current: &mut (SurfaceHandle, Image),
        groups: &GroupFields,
        (geometry, sun): (u64, Sun),
        (previous_geometry, previous_sun): (u64, Sun),
        (old, new): (&[Source], &[Source]),
    ) -> (Image, FieldUpdate) {
        let compare_sun =
            |sun: Sun| Sun { direction: if sun.radiance == Vec3::ZERO { Vec3::ZERO } else { sun.direction }, ..sun };
        let previous_sun = compare_sun(previous_sun);
        let sun = compare_sun(sun);
        let previous_colors: Vec<_> = old.iter().map(|source| source.color).collect();
        let target_colors: Vec<_> = new.iter().map(|source| source.color).collect();
        let matches = |revision, cached_sun| revision == geometry && cached_sun == sun;
        let hit = self.recent.iter().position(|entry| {
            entry.stamp.as_ref().is_some_and(|(revision, cached_sun, colors)| {
                matches(*revision, *cached_sun) && *colors == target_colors
            })
        });
        let mut slot = hit.unwrap_or(self.next);
        let mut update = FieldUpdate::Reuse;
        let mut sampled = None;
        if hit.is_none() {
            update = FieldUpdate::Trace(None);
            let anchors: Vec<_> = self
                .recent
                .iter()
                .filter_map(|entry| {
                    let (revision, cached_sun, colors) = entry.stamp.as_ref()?;
                    matches(*revision, *cached_sun).then_some((&entry.field, colors.as_slice()))
                })
                .chain(
                    (self.traced && previous_geometry == geometry && previous_sun == sun)
                        .then_some((&*current, previous_colors.as_slice())),
                )
                .collect();
            if let Some((reference, composition)) = anchors
                .iter()
                .filter_map(|&(field, colors)| {
                    groups.compose(geometry, &field.1, colors, &target_colors).map(|result| (field.0, result))
                })
                .min_by_key(|(_, result)| result.terms.len())
            {
                sampled = Some(reference);
                update = FieldUpdate::Compose(composition);
            } else if let Some((before, learning)) = anchors.iter().rev().find_map(|&(field, colors)| {
                groups.learn(geometry, &field.1, colors, &target_colors).map(|result| (field.0, result))
            }) {
                sampled = Some(before);
                update = FieldUpdate::Trace(Some(learning));
            }
            if sampled == Some(self.recent[slot].field.0) {
                slot = (slot + 1) % self.recent.len();
            }
            self.next = (slot + 1) % self.recent.len();
        }
        let previous = current.1.clone();
        let entry = &mut self.recent[slot];
        swap(current, &mut entry.field);
        entry.stamp = self.traced.then_some((previous_geometry, previous_sun, previous_colors));
        self.traced = matches!(update, FieldUpdate::Trace(_) | FieldUpdate::Reuse);
        (previous, update)
    }
}

#[derive(Clone, Copy)]
struct LightingInputs<'data> {
    map: Map,
    probe_blockers: &'data [Blocker],
    blocker_tiles: &'data [u32],
    paths: &'data [u32],
    sources: &'data [Source],
    floors: &'data [Floor],
    tiles: &'data [u32],
    heights: &'data Image,
    visibility: &'data Image,
}

fn probe_geometry(
    render: &mut Render<'_, Program>,
    globals: Globals,
    inputs: LightingInputs<'_>,
    (height_target, visibility_target): (SurfaceHandle, SurfaceHandle),
) {
    let map: Map = inputs.map;
    let probe_blockers: &[Blocker] = inputs.probe_blockers;
    let blocker_tiles: &[u32] = inputs.blocker_tiles;
    let floors: &[Floor] = inputs.floors;
    let tiles: &[u32] = inputs.tiles;
    let heights: &Image = inputs.heights;
    render.surface("Probe heights", height_target, map.size, globals, |mut frame: Frame<'_>| {
        frame
            .shader("plan probe heights")
            .format(TextureFormat::Rgba32Float)
            .blend(Blend::Raw)
            .with((map, probe_blockers, blocker_tiles))
            .bounds(Rect::new(Vec2::ZERO, map.size))
            .paint(|_, surface| {
                let point = map.origin + surface.pixel;
                let anchor = illumination::probe_anchor(map, Grid::new(probe_blockers, blocker_tiles), point);
                anchor.extend(0.0).extend(0.0)
            });
    });
    render.surface("Probe visibility", visibility_target, map.size, globals, |mut frame: Frame<'_>| {
        frame
            .shader("plan probe visibility")
            .format(TextureFormat::Rgba32Float)
            .blend(Blend::Raw)
            .with((map, probe_blockers, blocker_tiles, floors, tiles, heights))
            .bounds(Rect::new(Vec2::ZERO, map.size))
            .paint(|_, surface| {
                illumination::filter_visibility(
                    map,
                    Grid::new(probe_blockers, blocker_tiles),
                    Grid::new(floors, tiles),
                    heights,
                    map.origin + surface.pixel,
                )
            });
    });
}

fn trace_probes(
    render: &mut Render<'_, Program>,
    globals: Globals,
    inputs: LightingInputs<'_>,
    (trace_target, transport, indirect_target): (SurfaceHandle, &Image, SurfaceHandle),
    band: Rect,
    complete: bool,
) {
    let map: Map = inputs.map;
    let probe_blockers: &[Blocker] = inputs.probe_blockers;
    let blocker_tiles: &[u32] = inputs.blocker_tiles;
    let paths: &[u32] = inputs.paths;
    let sources: &[Source] = inputs.sources;
    let floors: &[Floor] = inputs.floors;
    let tiles: &[u32] = inputs.tiles;
    let heights: &Image = inputs.heights;
    let visibility: &Image = inputs.visibility;
    let has_light: bool =
        sources.iter().any(|source| source.color.max_element() > 0.0) || globals.sun.reaches_windows();
    render.surface("Diffuse transport", trace_target, map.size, globals, |mut frame: Frame<'_>| {
        frame
            .shader("plan transport")
            .format(TextureFormat::Rgba16Float)
            .blend(Blend::Raw)
            .with((map, probe_blockers, blocker_tiles, paths, sources, floors, tiles, heights, has_light))
            .bounds(band)
            .paint(|frame, surface| {
                let geometry = Grid::new(probe_blockers, blocker_tiles);
                let lights = Lights { map, geometry, paths, sources, sun: frame.globals.sun };
                let point = map.origin + surface.pixel;
                illumination::transport(lights, Grid::new(floors, tiles), heights, has_light, point)
            });
    });
    if complete {
        render.surface("Filter light probes", indirect_target, map.size, globals, |mut frame: Frame<'_>| {
            frame
                .shader("plan filter")
                .format(TextureFormat::Rgba16Float)
                .blend(Blend::Raw)
                .with((map, visibility, transport, probe_blockers, blocker_tiles))
                .bounds(Rect::new(Vec2::ZERO, map.size))
                .paint(|_frame, surface| {
                    let cell = (surface.pixel / illumination::TEXEL).as_ivec2();
                    illumination::filter(map, Grid::new(probe_blockers, blocker_tiles), visibility, transport, cell)
                });
        });
    }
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
            let mover = scene.movers.iter().position(|mover| mover.index == index);
            let reach = mover.map(|mover| scene.movers[mover].reach());
            marks.extend(object_marks(object, &obstacles).map(|mark| (mark, reach)));
            if reach.is_some() || scene.light_fixtures().any(|light| light == index) {
                dynamic_objects.push(DynamicObject {
                    index,
                    drawn: object,
                    probe_pose: mover.map(|mover| (mover, object)),
                    marks: start..marks.len(),
                    blockers: 0..0,
                });
            }
        }
        // Each blocker with its bounds, and whether it is a wall that never moves.
        let mut walls = Vec::new();
        let mut offsets = Vec::with_capacity(marks.len() + 1);
        for &(mark, reach) in &marks {
            offsets.push(walls.len());
            if let Some(blocker) = blocker(mark, reach.is_some()) {
                let fixed = reach.is_none() && mark.layer == Layer::Wall && mark.blocks_light();
                walls.push((blocker, motion_bounds(blocker.quad, reach), fixed));
            }
        }
        offsets.push(walls.len());
        for object in &mut dynamic_objects {
            object.blockers = offsets[object.marks.start]..offsets[object.marks.end];
        }
        walls.extend(scene.opening_walls.iter().map(|wall| {
            let quad = Quad::new(wall.pos.truncate(), wall.size.truncate(), wall.axis);
            let heights = Vec2::splat(wall.pos.z) + vec2(-0.5, 0.5) * wall.size.z;
            (
                Blocker { quad, radius: 0.0, heights, albedo: Mark::new(*wall, Layer::Wall).color, moving: false },
                Rect::from(quad),
                false,
            )
        }));
        let sources = sources(scene);
        let mut paths = shadows::paths(map, &sources, &walls);
        let headers = shadows::active_headers(map, &paths, &sources, scene.sun.reaches_windows());
        paths[..headers.len()].copy_from_slice(&headers);
        let [probe_heights, probe_visibility, transport, indirect] = [
            TextureFormat::Rgba32Float,
            TextureFormat::Rgba32Float,
            TextureFormat::Rgba16Float,
            TextureFormat::Rgba16Float,
        ]
        .map(|format| gpu.add_image_format(pixels.to_array(), format));
        let damage_heights =
            marks.iter().fold(Vec2::ZERO, |height, &(mark, _)| vec2(height.x.min(mark.base), height.y.max(mark.top)));
        let curved_receivers: Vec<_> = marks
            .iter()
            .map(|&(mark, reach)| {
                if mark.solid && mark.radius > 0.0 {
                    // A moving chair's parts can shift around its centre as well as translating with it.
                    motion_bounds(mark.quad, reach).expanded(if reach.is_some() { TILE } else { 0.0 })
                } else {
                    Rect::EMPTY
                }
            })
            .collect();
        let materials = cfg!(feature = "android").then(|| materials::bake(&mut marks, scene.bounds));
        let marks = marks.into_iter().map(|(mark, reach)| {
            let margin = match mark.layer {
                Layer::Wall => 0.49,
                Layer::Floor => 0.44,
                Layer::Rug | Layer::Furniture => (mark.top * 0.525).max(0.18) + 0.04,
            };
            (mark, motion_bounds(mark.quad, reach).expanded(margin))
        });
        let mesh = Spatial::new(gpu, map, marks);
        assert!(scene.movers.len() <= u32::BITS as usize, "one damage bit per moving object");
        let mut mark_movers = vec![0; mesh.items.len()];
        let mut blocker_movers = vec![0; walls.len()];
        for object in &dynamic_objects {
            if let Some((mover, _)) = object.probe_pose {
                mark_movers[object.marks.clone()].fill(1 << mover);
                blocker_movers[object.blockers.clone()].fill(1 << mover);
            }
        }
        let damage_dependencies = (0..(map.tiles.x * map.tiles.y) as usize)
            .zip(shadows::moving_shadows(map, &paths, &blocker_movers))
            .map(|(tile, shadows)| {
                let range = mesh.tiles[tile * 2] as usize..mesh.tiles[tile * 2 + 1] as usize;
                let mut bin = damage::Bin { geometry: 0, shadows, curved: Rect::EMPTY };
                for &mark in &mesh.tiles[range] {
                    bin.geometry |= mark_movers[mark as usize];
                    bin.curved = bin.curved.union(curved_receivers[mark as usize]);
                }
                bin
            })
            .collect();
        let damage_dependencies = gpu.resident(damage_dependencies);
        let mut light_image = || gpu.add_image_format(pixels.to_array(), TextureFormat::Rgba16Float);
        let fade = LightFade {
            previous: light_image(),
            mixed: light_image(),
            recent: array::from_fn(|_| CachedField { field: light_image(), stamp: None }),
            next: 0,
            since: None,
            mix: 1.0,
            target_queued: false,
            traced: true,
            motion: Vec::new(),
        };
        let groups = GroupFields::new(gpu, scene, pixels.to_array());
        let blockers = Spatial::new(
            gpu,
            map,
            walls.into_iter().map(|(wall, rect, _)| {
                let margin = if wall.moving {
                    (4.25 * illumination::TEXEL).max(illumination::CONTACT_REACH)
                } else {
                    1.42 * illumination::TEXEL
                };
                (wall, rect.expanded(margin + 0.01))
            }),
        );
        let probe_blockers = gpu.resident(blockers.items.to_vec());
        Self {
            map,
            mesh,
            materials,
            floors,
            architecture,
            sources: gpu.resident(sources),
            paths: gpu.resident(paths),
            blockers,
            probe_blockers,
            damage_dependencies,
            damage_heights,
            probe_heights,
            probe_visibility,
            startup_rows: 0,
            transport,
            indirect,
            fade,
            groups,
            rendered_sun: None,
            rendered_blockers: None,
            plan: None,
            rendered: None,
            dynamic_objects,
        }
    }

    /// Warm the first field in bounded GPU submissions before presenting the lit plan.
    pub fn prepare_lighting(&mut self, gpu: &mut Renderer, globals: Globals) -> Result<bool, RenderError> {
        let map = self.map;
        if self.startup_rows == map.probes.y {
            return Ok(true);
        }
        let start = self.startup_rows;
        // Leave the compositor and touch loop room between submissions on phones.
        let end = if cfg!(feature = "android") { (start + 8).min(map.probes.y) } else { map.probes.y };
        let inputs = self.lighting_inputs();
        let band = Rect::new(
            vec2(0.0, start as f32 * illumination::TEXEL),
            vec2(map.size.x, end as f32 * illumination::TEXEL),
        );
        gpu.render(|render| {
            if start == 0 {
                probe_geometry(render, globals, inputs, (self.probe_heights.0, self.probe_visibility.0));
            }
            trace_probes(
                render,
                globals,
                inputs,
                (self.transport.0, &self.transport.1, self.indirect.0),
                band,
                end == map.probes.y,
            );
        })?;
        self.startup_rows = end;
        Ok(false)
    }

    fn lighting_inputs(&self) -> LightingInputs<'_> {
        LightingInputs {
            map: self.map,
            probe_blockers: &self.probe_blockers,
            blocker_tiles: &self.blockers.tiles,
            paths: &self.paths,
            sources: &self.sources,
            floors: &self.floors,
            tiles: &self.mesh.tiles,
            heights: &self.probe_heights.1,
            visibility: &self.probe_visibility.1,
        }
    }

    pub const fn invalidate(&mut self) {
        self.rendered = None;
        self.rendered_sun = None;
        self.rendered_blockers = None;
        self.startup_rows = 0;
        self.fade.since = None;
        self.fade.mix = 1.0;
        self.fade.target_queued = false;
        if let Some(plan) = &mut self.plan {
            plan.sky_stamp = None;
            plan.damage_movers = None;
            plan.fading = false;
            plan.mix = 1.0;
        }
    }

    pub const fn lighting_blending(&self) -> bool {
        self.fade.since.is_some()
    }

    fn blocker_key(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        for object in &self.dynamic_objects {
            for slot in object.blockers.clone() {
                let block = self.probe_blockers[slot];
                for value in block
                    .quad
                    .center
                    .to_array()
                    .into_iter()
                    .chain(block.quad.axis.to_array())
                    .chain(block.quad.size.to_array())
                    .chain(block.heights.to_array())
                    .chain(block.albedo.to_array())
                    .chain([block.radius])
                {
                    hash.write_u32(if value == 0.0 { 0 } else { value.to_bits() });
                }
            }
        }
        hash.finish()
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
        if self.rendered.is_none() {
            self.groups.clear();
            for entry in &mut self.fade.recent {
                entry.stamp = None;
            }
        }
        let geometry_changed = self.rendered.is_none_or(|(geometry, _)| geometry != revisions.0);
        let lights_changed = self.rendered.is_none_or(|(_, lights)| lights != revisions.1);
        let updated_sources = lights_changed.then(|| sources(scene));
        let target_changed = updated_sources
            .as_ref()
            .is_some_and(|sources| self.sources.iter().zip(sources).any(|(old, new)| old.color != new.color));
        let blend_plan = !geometry_changed
            && self.plan.as_ref().is_some_and(|plan| plan.camera == camera && (target_changed || plan.fading));
        let leave_plan_blend = !blend_plan && self.plan.as_ref().is_some_and(|plan| plan.fading);
        let mut blockers_changed = false;
        let mut motion = Vec::new();
        let mut moved = 0;
        if geometry_changed || lights_changed || leave_plan_blend {
            for object in &mut self.dynamic_objects {
                let item = scene.objects[object.index];
                let item = if blend_plan { scene.with_target_light(object.index, item) } else { item };
                if object.drawn != item {
                    if let Some((mover, _)) = object.probe_pose {
                        moved |= 1 << mover;
                    }
                    object.drawn = item;
                    self.mesh.items.update(object.marks.clone(), |target| {
                        for (slot, mark) in target.iter_mut().zip(object_marks(item, &[])) {
                            *slot = Mark { material_uv: slot.material_uv, ..mark };
                        }
                    });
                    if !object.blockers.is_empty() {
                        let marks = self.mesh.items[object.marks.clone()].iter().copied();
                        update_blockers(
                            &mut self.blockers.items,
                            object.blockers.clone(),
                            marks,
                            object.probe_pose.is_some(),
                        );
                    }
                }
                if let Some((mover, last_pose)) = &mut object.probe_pose {
                    let pose = scene.movers[*mover].target_pose();
                    if *last_pose != pose {
                        *last_pose = pose;
                        moved |= 1 << *mover;
                        if !object.blockers.is_empty() {
                            blockers_changed = true;
                            update_blockers(
                                &mut self.probe_blockers,
                                object.blockers.clone(),
                                object_marks(pose, &[]),
                                true,
                            );
                        }
                        motion.push((*mover, scene.movers[*mover].lighting_gap()));
                    }
                }
            }
        }
        let blockers_key = if blockers_changed || self.rendered.is_none() {
            self.blocker_key()
        } else {
            self.rendered_blockers.unwrap_or_default()
        };
        let mut old_field = None;
        let mut update = FieldUpdate::Trace(None);
        let new_sources = updated_sources.as_deref().unwrap_or(&self.sources);
        if let (Some(sun), Some(previous_geometry)) = (self.rendered_sun, self.rendered_blockers)
            && (target_changed || blockers_changed)
        {
            let (field, next) = self.fade.exchange(
                &mut self.indirect,
                &self.groups,
                (blockers_key, globals.sun),
                (previous_geometry, sun),
                (&self.sources, new_sources),
            );
            old_field = Some(field);
            update = next;
        }
        if let Some(sources) = updated_sources {
            let daylight = globals.sun.reaches_windows();
            if self.rendered_sun.is_none_or(|sun| sun.reaches_windows() != daylight)
                || shadows::activity_changed(&self.sources, &sources)
            {
                let headers = shadows::active_headers(self.map, &self.paths, &sources, daylight);
                self.paths.update(0..headers.len(), |target| target.copy_from_slice(&headers));
            }
            if *self.sources != *sources {
                self.sources.update(0..sources.len(), |target| target.copy_from_slice(&sources));
            }
        }
        let prepared =
            self.rendered.is_none() && self.startup_rows == self.map.probes.y && !blockers_changed && !target_changed;
        let transport_changed = !prepared
            && matches!(update, FieldUpdate::Trace(_))
            && (self.rendered.is_none()
                || blockers_changed
                || target_changed
                || (lights_changed && self.rendered_sun != Some(globals.sun)));
        if transport_changed {
            self.fade.traced = true;
        }
        let now = Instant::now();
        let blend_started = self.rendered.is_some() && (target_changed || blockers_changed);
        let was_blending = self.lighting_blending();
        if blend_started {
            self.fade.motion = motion;
        }
        let since = if blend_started || self.fade.target_queued { Some(now) } else { self.fade.since };
        let blend = since.map(|since| {
            if self.fade.motion.is_empty() {
                1.0 - (-28.0 * now.duration_since(since).as_secs_f32()).exp()
            } else {
                self.fade.motion.iter().fold(1.0f32, |progress, &(mover, start)| {
                    let mover = &scene.movers[mover];
                    let span = (mover.target_gap() - start).abs();
                    let phase = if span > 0.0 { (mover.lighting_gap() - start).abs() / span } else { 1.0 };
                    progress.min(phase)
                })
            }
        });
        let blending = blend.is_some_and(|blend| blend < 0.998);
        if blend_started {
            // Keep the old fade source available while snapshotting the current mix.
            swap(&mut self.fade.previous, &mut self.fade.mixed);
        }
        let map: Map = self.map;
        let house_bounds: Rect = scene.bounds;
        let resized = self.plan.as_ref().is_none_or(|plan| plan.camera != camera);
        if resized {
            if let Some(plan) = self.plan.take() {
                gpu.remove_surface(plan.surface);
                gpu.remove_surface(plan.flooring.0);
                gpu.remove_surface(plan.damage.0);
                gpu.remove_surface(plan.previous.0);
                gpu.remove_surface(plan.scratch.0);
                gpu.remove_surface(plan.sky.0);
            }
            self.plan = Some(PlanImage::new(gpu, camera, map));
        }
        let plan = self.plan.as_mut().expect("a plan target for this viewport");
        let plan_region: Rect = plan.region;
        let interior: &Image = &plan.image;
        let plan_size: Vec2 = UVec2::from_array(interior.size()).as_vec2();
        let save_plan = blend_plan && blend_started;
        if save_plan {
            swap(&mut plan.previous, &mut plan.scratch);
        }
        let before_plan: &Image = if blend_plan { &plan.previous.1 } else { interior };
        let plan_mix: f32 = if blend_plan { blend.filter(|_| blending).unwrap_or(1.0) } else { 1.0 };
        let old_mix: f32 = plan.mix;
        let target_lighting: bool = blend_plan;
        let plan_scale: Vec2 = plan_region.size() / plan_size;
        let flooring: &Image = &plan.flooring.1;
        let sky: &Image = &plan.sky.1;
        let sky_size: Vec2 = UVec2::from_array(sky.size()).as_vec2();
        let weather = globals.weather;
        let sky_time = if !weather.animates_sky() {
            0.0
        } else if cfg!(target_os = "android") {
            let interval = super::weather::SKY_TICK_MS as f32 * 0.001;
            (globals.weather_time / interval + 0.001).floor() * interval
        } else {
            globals.weather_time
        };
        let sky_stamp = (sky_phase(globals.sun.direction.z), [weather.cloud, weather.fog, weather.rain, sky_time]);
        let redraw_sky = plan.sky_stamp != Some(sky_stamp);
        let redraw_plan = if blend_plan {
            save_plan || (lights_changed && self.rendered_sun != Some(globals.sun))
        } else {
            resized || geometry_changed || lights_changed || was_blending || blending || leave_plan_blend
        };
        // The first frame shades in full after an endpoint or the probe heights change.
        // Subsequent frames can share one mask for the entire interpolation.
        let partial: bool = was_blending
            && !blend_started
            && !self.fade.motion.is_empty()
            && !resized
            && self.rendered.is_some()
            && !blend_plan
            && !leave_plan_blend
            && !lights_changed
            && !plan.target_lighting;
        let damage_field: &Image = &plan.damage.1;
        let damage_size: Vec2 = UVec2::from_array(damage_field.size()).as_vec2();
        let damage_heights: Vec2 = self.damage_heights;
        let dependencies: &[damage::Bin] = &self.damage_dependencies;
        let before_light: &Image = &self.fade.previous.1;
        let target_light: &Image = &self.indirect.1;
        let damage_movers: u32 = plan.damage_movers.unwrap_or_default() | moved;
        let update_damage = partial && plan.damage_movers != Some(damage_movers);
        let marks: &[Mark] = &self.mesh.items;
        let tiles: &[u32] = &self.mesh.tiles;
        let sources: &[Source] = &self.sources;
        let paths: &[u32] = &self.paths;
        let blockers: &[Blocker] = &self.blockers.items;
        let blocker_tiles: &[u32] = &self.blockers.tiles;
        let heights: &Image = &self.probe_heights.1;
        let materials: &Image = self.materials.as_ref().unwrap_or(heights);
        let lighting = LightingInputs {
            map,
            probe_blockers: &self.probe_blockers,
            blocker_tiles,
            paths,
            sources,
            floors: &self.floors,
            tiles,
            heights,
            visibility: &self.probe_visibility.1,
        };
        let geometry_targets = (self.probe_heights.0, self.probe_visibility.0);
        let trace_targets = (self.transport.0, &self.transport.1, self.indirect.0);
        let architecture: UVec2 = self.architecture;
        let result = gpu.render(|render| {
            let fade = &self.fade;
            if save_plan {
                let prior: &Image = if old_mix < 1.0 { &plan.scratch.1 } else { interior };
                render.surface("Save lit plan", plan.previous.0, plan_size, globals, |mut frame: Frame<'_>| {
                    copy_mix(&mut frame, prior, interior, old_mix, plan_size, 1.0);
                });
            }
            if blend_started {
                let previous_target = old_field.as_ref().unwrap_or(&self.indirect.1);
                let previous = if was_blending { &fade.mixed.1 } else { previous_target };
                render.surface("Save current lighting", fade.previous.0, map.size, globals, |mut frame: Frame<'_>| {
                    copy_mix(&mut frame, previous, previous_target, fade.mix, map.size, illumination::TEXEL);
                });
            }
            if self.rendered.is_none() && !prepared {
                probe_geometry(render, globals, lighting, geometry_targets);
            }
            if let FieldUpdate::Compose(composition) = &update {
                let reference: &Image = &composition.reference;
                render.surface("Compose light groups", self.indirect.0, map.size, globals, |mut frame: Frame<'_>| {
                    let domain = Rect::new(Vec2::ZERO, map.size);
                    copy_mix(&mut frame, reference, reference, 0.0, map.size, illumination::TEXEL);
                    for (unit, output) in &composition.terms {
                        let unit: &Image = unit;
                        let output: Vec3 = *output;
                        frame
                            .shader("plan add light group")
                            .format(TextureFormat::Rgba16Float)
                            .blend(Blend::Accumulate)
                            .with((unit, output))
                            .bounds(domain)
                            .paint(|_, surface| {
                                let cell = (surface.pixel / illumination::TEXEL).as_ivec2();
                                (unit.texel(cell).truncate() * output).extend(0.0)
                            });
                    }
                });
            }
            if transport_changed {
                trace_probes(render, globals, lighting, trace_targets, Rect::new(Vec2::ZERO, map.size), true);
            }
            if let FieldUpdate::Trace(Some(learning)) = &update {
                let before: &Image = &learning.before;
                let after: &Image = &self.indirect.1;
                let inverse_delta: Vec3 = learning.inverse_delta;
                render.surface(
                    "Cache unit light group",
                    learning.surface,
                    map.size,
                    globals,
                    |mut frame: Frame<'_>| {
                        frame
                            .shader("plan cache light group")
                            .format(TextureFormat::Rgba16Float)
                            .blend(Blend::Raw)
                            .with((before, after, inverse_delta))
                            .bounds(Rect::new(Vec2::ZERO, map.size))
                            .paint(|_, surface| {
                                let cell = (surface.pixel / illumination::TEXEL).as_ivec2();
                                ((after.texel(cell) - before.texel(cell)).truncate() * inverse_delta).extend(0.0)
                            });
                    },
                );
            }
            let light: &Image = if let Some(amount) = blend.filter(|_| blending && !blend_plan) {
                render.surface("Blend lighting", fade.mixed.0, map.size, globals, |mut frame: Frame<'_>| {
                    copy_mix(&mut frame, &fade.previous.1, &self.indirect.1, amount, map.size, illumination::TEXEL);
                });
                &fade.mixed.1
            } else {
                &self.indirect.1
            };
            if resized || self.rendered.is_none() {
                let floor_count: u32 = architecture.x;
                render.surface("Cache floor materials", plan.flooring.0, plan_size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan floor materials")
                        .format(TextureFormat::Rgba32Float)
                        .blend(Blend::Raw)
                        .with((map, marks, tiles, plan_region, plan_scale, floor_count))
                        .bounds(Rect::new(Vec2::ZERO, plan_size))
                        .paint(|frame, surface| {
                            let (point, lean, pixel) =
                                frame.globals.camera.sightline(surface.pixel * plan_scale + plan_region.min);
                            floor_cache(
                                map,
                                Grid::new(marks, tiles),
                                (point, lean, pixel * plan_scale.max_element()),
                                floor_count,
                            )
                        });
                });
            }
            if redraw_plan && update_damage {
                render.surface("Find plan damage", plan.damage.0, damage_size, globals, |mut frame: Frame<'_>| {
                    frame
                        .shader("plan damage")
                        .format(TextureFormat::Rgba16Float)
                        .blend(Blend::Raw)
                        .with((
                            map,
                            plan_region,
                            plan_scale,
                            damage_heights,
                            damage_movers,
                            dependencies,
                            before_light,
                            target_light,
                        ))
                        .bounds(Rect::new(Vec2::ZERO, damage_size))
                        .paint(|frame, surface| {
                            let block = damage::BLOCK as f32;
                            let first = surface.pixel.floor() * block;
                            let screen = Rect::new(
                                first * plan_scale + plan_region.min,
                                (first + block) * plan_scale + plan_region.min,
                            );
                            let changed = damage::changed(
                                map,
                                frame.globals.camera,
                                screen,
                                plan_scale.max_element(),
                                damage_heights,
                                damage_movers,
                                dependencies,
                                before_light,
                                target_light,
                            );
                            if changed { Vec4::ONE } else { Vec4::ZERO }
                        });
                });
            }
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
                            materials,
                            flooring,
                            damage_field,
                            partial,
                            plan_region,
                            plan_scale,
                            architecture,
                            target_lighting,
                        ))
                        .bounds(Rect::new(Vec2::ZERO, plan_size))
                        .paint(|frame, surface| {
                            if partial && damage_field.texel((surface.pixel / damage::BLOCK as f32).as_ivec2()).x == 0.0
                            {
                                #[cfg(target_arch = "spirv")]
                                isthmus::spirv_std::arch::kill();
                                #[cfg(not(target_arch = "spirv"))]
                                return Vec4::ZERO;
                            }
                            let geometry = Grid::new(blockers, blocker_tiles);
                            let lights = Lights { map, geometry, paths, sources, sun: frame.globals.sun };
                            let (point, lean, pixel) =
                                frame.globals.camera.sightline(surface.pixel * plan_scale + plan_region.min);
                            shade(
                                lights,
                                Grid::new(marks, tiles),
                                light,
                                heights,
                                materials,
                                flooring,
                                surface.pixel.as_ivec2(),
                                (point, lean, pixel * plan_scale.max_element()),
                                architecture,
                                target_lighting,
                            )
                        });
                });
            }
            if redraw_sky {
                render.surface(
                    "Sky field",
                    plan.sky.0,
                    sky_size,
                    Globals { weather_time: sky_time, ..globals },
                    |mut frame: Frame<'_>| {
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
                    },
                );
            }
            render.surface("2D plan", output, size, globals, |mut frame: Frame<'_>| {
                frame
                    .shader("plan composite")
                    .blend(Blend::Replace)
                    .with((map, house_bounds, interior, before_plan, plan_mix, plan_region, sky))
                    .bounds(camera.screen())
                    .paint(|frame, surface| {
                        let plan = if plan_region.contains(surface.pixel) {
                            #[cfg(feature = "android")]
                            let sample = |image: &Image| image.sample_raw(plan_region.uv(surface.pixel));
                            #[cfg(not(feature = "android"))]
                            let sample = |image: &Image| image.texel((surface.pixel - plan_region.min).as_ivec2());
                            let target = sample(interior);
                            if plan_mix < 1.0 { sample(before_plan).lerp(target, plan_mix) } else { target }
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
                presence::people(&mut frame, scene, camera, people, map, marks, tiles);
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
        plan.fading = result.is_ok() && blend_plan && blending;
        if redraw_plan {
            plan.damage_movers = (result.is_ok() && partial).then_some(damage_movers);
            plan.target_lighting = target_lighting;
        }
        plan.mix = if result.is_ok() { plan_mix } else { 1.0 };
        self.rendered = result.is_ok().then_some(revisions);
        self.rendered_sun = result.is_ok().then_some(globals.sun);
        self.rendered_blockers = result.is_ok().then_some(blockers_key);
        if result.is_ok()
            && let FieldUpdate::Trace(Some(learning)) = update
        {
            self.groups.remember(learning.group, learning.slot, blockers_key);
        }
        self.fade.since = since.filter(|_| result.is_ok() && blending);
        self.fade.mix = if self.fade.since.is_some() { blend.unwrap_or(1.0) } else { 1.0 };
        self.fade.target_queued = result.is_ok() && blend_started && transport_changed;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        client::presence::{Ghost, Presence},
        floor_plan::model::rooms,
        protocol::{Door, Light, LightGroup, Snapshot},
        render::weather::WeatherCondition,
    };

    #[test]
    #[ignore = "requires a Vulkan GPU"]
    fn door_tiles_match_a_full_redraw() {
        let mut gpu = Renderer::headless(TextureFormat::Rgba8Unorm).unwrap();
        let mut scene = Scene::new(&rooms(), 1_781_524_800.0);
        let mut home = Snapshot::default();
        let presence = Presence::default();
        for group in [LightGroup::Hall, LightGroup::Kitchen, LightGroup::Bedroom] {
            home.lights[group as usize] = Some(Light {
                level: Some(0.4),
                awaiting_brightness: false,
                kelvin: Some(2700),
                rgb: None,
                dimmable: true,
            });
        }
        scene.sync_home(&home);
        scene.advance_lights(1.0);
        let mut view = View::new(&mut gpu, &scene);
        let mut reference = View::new(&mut gpu, &scene);
        let mut tested_reuse = false;
        for size in [uvec2(800, 500), uvec2(430, 800)] {
            let (output, _) = gpu.add_image(size.to_array());
            let globals = Globals {
                camera: Perspective::fit(scene.bounds, size.as_vec2()),
                sun: scene.sun,
                weather: WeatherCondition::default(),
                weather_time: 0.0,
            };
            let record = |gpu: &mut Renderer, view: &mut View, scene: &Scene| {
                view.record(gpu, globals, scene, &Overlays::default(), &[], output, &Calibration::default()).unwrap();
            };
            if view.rendered.is_none() {
                while !view.prepare_lighting(&mut gpu, globals).unwrap() {}
            }
            record(&mut gpu, &mut view, &scene);
            record(&mut gpu, &mut reference, &scene);
            let initial = gpu.read_image(&view.plan.as_ref().unwrap().image).unwrap();
            let full = gpu.read_image(&reference.plan.as_ref().unwrap().image).unwrap();
            assert!(initial == full, "startup lighting differs at {size:?}");
            let initial_probes = gpu.read_image(&view.indirect.1).unwrap();
            for door in [Door::Bedroom, Door::Bathroom, Door::Ensuite, Door::Entrance] {
                for open in [true, false] {
                    home.doors_open[door as usize] = Some(open);
                    scene.sync_home(&home);
                    for dt in [0.04, 0.12, 0.2] {
                        scene.advance_movers(None, &presence, dt);
                        record(&mut gpu, &mut view, &scene);
                        let plan = view.plan.as_ref().unwrap();
                        let partial = gpu.read_image(&plan.image).unwrap();
                        let probes = gpu.read_image(&view.indirect.1).unwrap();
                        assert!(
                            probes
                                .as_chunks::<8>()
                                .0
                                .iter()
                                .zip(initial_probes.as_chunks::<8>().0)
                                .all(|(current, initial)| current[6..] == initial[6..]),
                            "a moving door changed the static probe occlusion"
                        );
                        if plan.damage_movers.is_some() {
                            let mask = gpu.read_image(&plan.damage.1).unwrap();
                            tested_reuse |= mask.as_chunks::<8>().0.contains(&[0; 8]);
                        }
                        // Force the reference to perform a complete redraw at the same pose.
                        reference.plan.as_mut().unwrap().target_lighting = true;
                        record(&mut gpu, &mut reference, &scene);
                        let full = gpu.read_image(&reference.plan.as_ref().unwrap().image).unwrap();
                        let mismatches = partial
                            .as_chunks::<8>()
                            .0
                            .iter()
                            .zip(full.as_chunks::<8>().0)
                            .filter(|(a, b)| a != b)
                            .count();
                        assert_eq!(mismatches, 0, "{door:?}, open={open}, {size:?}, dt={dt}");
                    }
                }
            }
            gpu.remove_surface(output);
        }
        assert!(tested_reuse);
    }

    #[test]
    #[ignore = "requires a Vulkan GPU"]
    fn desk_hides_feet_and_keeps_the_head_visible() {
        let mut gpu = Renderer::headless(TextureFormat::Rgba8Unorm).unwrap();
        let scene = Scene::new(&rooms(), 1_781_524_800.0);
        let chair = scene.objects.iter().find(|item| item.kind == Kind::Chair).unwrap();
        let at = chair.pos.truncate();
        let forward = chair.axis.perp();
        let pose = Ghost { position: at, pose: Vec2::X, facing: Some(forward), opacity: 1.0, height_bounds: None };
        let mut view = View::new(&mut gpu, &scene);
        for (w, h) in [(1440, 900), (430, 844)] {
            let (output, image) = gpu.add_image([w, h]);
            let globals = Globals {
                camera: Perspective::fit(scene.bounds, vec2(w as f32, h as f32)),
                sun: scene.sun,
                weather: WeatherCondition::default(),
                weather_time: 0.0,
            };
            while !view.prepare_lighting(&mut gpu, globals).unwrap() {}
            view.record(&mut gpu, globals, &scene, &Overlays::default(), &[], output, &Calibration::default()).unwrap();
            let before = gpu.read_image(&image).unwrap();
            view.record(&mut gpu, globals, &scene, &Overlays::default(), &[pose], output, &Calibration::default())
                .unwrap();
            let after = gpu.read_image(&image).unwrap();
            let index = |point, height| {
                let pixel = globals.camera.project(point, height * HEIGHT_SCALE).0.as_uvec2();
                ((pixel.y * w + pixel.x) * 4) as usize
            };
            let feet = index(at + forward * 0.44 + chair.axis * 0.12, 0.13);
            let head = index(at - forward * 0.10, 1.23);
            assert_eq!(&before[feet..feet + 3], &after[feet..feet + 3], "foot shows through desktop at {w}x{h}");
            assert_ne!(&before[head..head + 3], &after[head..head + 3], "head missing at {w}x{h}");
        }
    }
}
