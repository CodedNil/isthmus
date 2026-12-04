//! The baked lighting asset, and the runtime solver that turns source settings into cached irradiance.
use crate::{
    home::{Kind, Object},
    lighting::{
        Chart,
        atlas::{self, Atlas},
        bake::{self, GROUND, GROUND_ALBEDO, PATHS, Patches, Random, SKY, SKY_RADIANCE, Space},
        decode_direction, encode_direction, encode_rgb, plane,
    },
    parallel,
    render::{
        Scene,
        geometry::grid::{self, Grid, Query, Shape},
        light::{photometry, sun::Sun},
    },
    scene,
};
use core::f32::consts::{PI, TAU};
use half::f16;
use isthmus::glam::{Vec3, uvec3, vec3};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};
use tracing::info;

const MAGIC: &[u8; 8] = b"LARESC03";
const ROUNDS: usize = 24;

/// One fixture group's precomputed light.
pub struct Group {
    pub entity: String,
    pub fixtures: Vec<u32>,
    /// (entry, irradiance per unit brightness, direction) for every entry its fixtures reach directly.
    pub direct: Vec<(u32, f32, u32)>,
    /// Bounced irradiance per patch.
    pub indirect: Vec<Vec3>,
}

/// Everything the bake produces. Startup only reads it, and derives the rest.
pub struct Baked {
    pub signature: u64,
    pub view: (Grid, Vec<u32>, Vec<u32>),
    pub light: (Grid, Vec<u32>, Vec<u32>),
    pub charts: Vec<Chart>,
    pub headers: Vec<u32>,
    /// Each entry's depth along its face's axis, as the GPU reads it.
    pub layers: Vec<u32>,
    /// Each entry's normal, octahedral.
    pub normals: Vec<u32>,
    pub patch_of: Vec<u32>,
    /// Each entry's short-range visibility relative to its patch's mean, in 1/128ths.
    pub contact: Vec<u8>,
    pub albedo: Vec<Vec3>,
    pub counts: Vec<u32>,
    pub patch_depth: Vec<f32>,
    pub neighbours: Vec<[u32; 8]>,
    pub links: Vec<u32>,
    /// Entries that can see the sky through some window, so the sun may reach them.
    pub skylit: Vec<u32>,
    pub groups: Vec<Group>,
    pub sky: Vec<Vec3>,
    pub ground: Vec<Vec3>,
}

impl Baked {
    /// Bakes the lighting of `objects`, whose fixtures belong to the named groups.
    pub fn bake(signature: u64, objects: &[Object], min: Vec3, max: Vec3, entities: &[(&str, u32)]) -> Self {
        let started = Instant::now();
        let view = grid::build_with(objects, min, max, Query::View, false);
        let light = grid::build(objects, min, max, Query::Shadow);
        info!("grids in {:?}", started.elapsed());
        let shapes: Vec<Shape> = objects.iter().map(|&item| Shape::of(item)).collect();
        let space = Space { objects, shapes: &shapes, grid: light.0, cells: &light.1, candidates: &light.2 };
        let stage = Instant::now();
        let atlas = atlas::build(objects, (light.0, &light.1, &light.2));
        info!("{} cached surface samples in {:?}", atlas.entries.len(), stage.elapsed());
        let stage = Instant::now();
        let patches = bake::patches(&atlas, objects);
        let links = bake::paths(&atlas, &patches, space);
        info!("{} patches and their paths in {:?}", patches.counts.len(), stage.elapsed());
        let stage = Instant::now();
        let placed = bake::placements(&atlas.charts, &atlas.headers);
        let depths: Vec<f32> = atlas.entries.iter().map(|entry| entry.depth).collect();
        let open =
            bake::smooth_entries(&bake::occlusion(&atlas, space), &atlas.charts, &atlas.headers, &placed, &depths);
        let mut mean = vec![0.0f32; patches.counts.len()];
        for (entry, &patch) in patches.of_entry.iter().enumerate() {
            mean[patch as usize] += open[entry] / patches.counts[patch as usize] as f32;
        }
        let contact = (0..atlas.entries.len())
            .map(|entry| {
                let patch_mean = mean[patches.of_entry[entry] as usize];
                let ratio = if patch_mean > 0.01 { (open[entry] / patch_mean).min(1.99) } else { 1.0 };
                (ratio * 128.0).round() as u8
            })
            .collect();
        info!("contact occlusion in {:?}", stage.elapsed());
        let stage = Instant::now();
        let mut names: Vec<&str> = entities.iter().map(|&(name, _)| name).collect();
        names.sort_unstable();
        names.dedup();
        let groups = names
            .into_iter()
            .map(|name| {
                let fixtures: Vec<u32> =
                    entities.iter().filter(|&&(entity, _)| entity == name).map(|&(_, index)| index).collect();
                let direct = bake::group_light(&atlas, space, &fixtures);
                let pairs: Vec<(u32, f32)> = direct.iter().map(|&(entry, value, _)| (entry, value)).collect();
                let source = bake::patch_average(&patches, &pairs);
                let indirect = bake::bounce(&patches, &links, &source, Vec3::ZERO, Vec3::ZERO, ROUNDS);
                Group { entity: name.to_owned(), fixtures, direct, indirect }
            })
            .collect();
        info!("fixture light in {:?}", stage.elapsed());
        let stage = Instant::now();
        // Daylight arrives through the windows, sampled directly; paths carry only its later bounces.
        let (up, down) = bake::portals(&atlas, &patches, space);
        let sky_ground = SKY_RADIANCE * GROUND_ALBEDO;
        let sky_direct: Vec<Vec3> =
            up.iter().zip(&down).map(|(&up, &down)| Vec3::splat(up * SKY_RADIANCE + down * sky_ground)).collect();
        let ground_direct: Vec<Vec3> = down.iter().map(|&down| Vec3::splat(down)).collect();
        let total = |direct: &[Vec3]| -> Vec<Vec3> {
            let bounced = bake::bounce(&patches, &links, direct, Vec3::ZERO, Vec3::ZERO, ROUNDS);
            direct.iter().zip(bounced).map(|(&a, b)| a + b).collect()
        };
        let sky = total(&sky_direct);
        let ground = total(&ground_direct);
        info!("daylight through windows in {:?}", stage.elapsed());
        let skylit = (0..atlas.entries.len() as u32)
            .filter(|&entry| {
                let patch = patches.of_entry[entry as usize] as usize;
                up[patch] + down[patch] > 0.0
                    || links[patch * PATHS..(patch + 1) * PATHS].iter().any(|&link| link == SKY || link == GROUND)
            })
            .collect();
        info!("lighting baked in {:?}", started.elapsed());
        let layers = atlas.layers();
        let Patches { of_entry, albedo, counts, depth, neighbours } = patches;
        let Atlas { charts, headers, entries } = atlas;
        Self {
            signature,
            view,
            light,
            charts,
            headers,
            layers,
            normals: entries.iter().map(|e| encode_direction(e.normal)).collect(),
            patch_of: of_entry,
            contact,
            albedo,
            counts,
            patch_depth: depth,
            neighbours,
            links,
            skylit,
            groups,
            sky,
            ground,
        }
    }

    pub const fn entries(&self) -> usize {
        self.layers.len()
    }

    /// The entry nearest a surface point on `object`, if its chart covers it.
    pub fn find(&self, objects: &[Object], object: u32, point: Vec3) -> Option<u32> {
        super::find(&self.charts, &self.headers, |entry| f32::from_bits(self.layers[entry]), objects, object, point)
    }

    pub fn write(&self, output: &mut impl Write) -> io::Result<()> {
        let mut out = Writer(output);
        out.0.write_all(MAGIC)?;
        out.0.write_all(&self.signature.to_le_bytes())?;
        for (grid, cells, candidates) in [&self.view, &self.light] {
            out.vec3(grid.origin)?;
            out.words(&grid.size.to_array())?;
            out.list(cells)?;
            out.list(candidates)?;
        }
        out.count(self.charts.len())?;
        for chart in &self.charts {
            out.vec3(chart.origin)?;
            out.words(&[chart.spacing.to_bits(), chart.size.x, chart.size.y, chart.size.z, chart.base])?;
        }
        out.list(&self.headers)?;
        out.list(&self.layers)?;
        out.list(&self.normals)?;
        out.list(&self.patch_of)?;
        out.bytes(&self.contact)?;
        out.halves(&self.albedo)?;
        out.list(&self.counts)?;
        out.floats(&self.patch_depth)?;
        out.list(&self.neighbours.iter().flatten().copied().collect::<Vec<_>>())?;
        out.list(&self.links)?;
        out.list(&self.skylit)?;
        out.count(self.groups.len())?;
        for group in &self.groups {
            out.bytes(group.entity.as_bytes())?;
            out.list(&group.fixtures)?;
            out.list(
                &group
                    .direct
                    .iter()
                    .flat_map(|&(entry, value, direction)| [entry, value.to_bits(), direction])
                    .collect::<Vec<_>>(),
            )?;
            out.halves(&group.indirect)?;
        }
        out.halves(&self.sky)?;
        out.halves(&self.ground)
    }

    pub fn read(bytes: &[u8], signature: u64) -> Result<Self, &'static str> {
        let mut input = Reader(bytes);
        let mut magic = [0; 8];
        input.0.read_exact(&mut magic).map_err(|_e| "truncated lighting asset")?;
        if &magic != MAGIC {
            return Err("unknown lighting asset");
        }
        let stored = input.u64().ok_or("truncated lighting asset")?;
        if stored != signature {
            return Err("lighting asset is stale; rebake with `just bake`");
        }
        Self::parse(&mut input, signature).ok_or("corrupt lighting asset")
    }

    fn parse(input: &mut Reader<'_>, signature: u64) -> Option<Self> {
        let grid = |input: &mut Reader<'_>| -> Option<(Grid, Vec<u32>, Vec<u32>)> {
            let origin = input.vec3()?;
            let size = uvec3(input.word()?, input.word()?, input.word()?);
            Some((Grid { origin, size }, input.list()?, input.list()?))
        };
        let view = grid(input)?;
        let light = grid(input)?;
        let charts = (0..input.count()?)
            .map(|_| {
                let origin = input.vec3()?;
                let spacing = f32::from_bits(input.word()?);
                let size = uvec3(input.word()?, input.word()?, input.word()?);
                Some(Chart { origin, spacing, size, base: input.word()? })
            })
            .collect::<Option<Vec<_>>>()?;
        let headers = input.list()?;
        let layers = input.list()?;
        let normals = input.list()?;
        let patch_of = input.list()?;
        let contact = input.bytes()?;
        let albedo = input.halves()?;
        let counts = input.list()?;
        let patch_depth = input.floats()?;
        let neighbours: Vec<[u32; 8]> = input.list()?.as_chunks::<8>().0.to_vec();
        let links = input.list()?;
        let skylit = input.list()?;
        let groups = (0..input.count()?)
            .map(|_| {
                let entity = String::from_utf8(input.bytes()?).ok()?;
                let fixtures = input.list()?;
                let direct = input
                    .list()?
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[entry, value, direction]| (entry, f32::from_bits(value), direction))
                    .collect();
                Some(Group { entity, fixtures, direct, indirect: input.halves()? })
            })
            .collect::<Option<Vec<_>>>()?;
        let sky = input.halves()?;
        let ground = input.halves()?;
        let entries = layers.len();
        let patches = counts.len();
        let consistent = normals.len() == entries
            && patch_of.len() == entries
            && contact.len() == entries
            && albedo.len() == patches
            && patch_depth.len() == patches
            && neighbours.len() == patches
            && links.len() == patches * PATHS
            && sky.len() == patches
            && ground.len() == patches
            && groups.iter().all(|g| g.indirect.len() == patches && g.direct.iter().all(|d| (d.0 as usize) < entries))
            && patch_of.iter().all(|&p| (p as usize) < patches)
            && neighbours.iter().flatten().all(|&p| p == u32::MAX || (p as usize) < patches)
            && links.iter().all(|&l| l >= GROUND || (l as usize) < patches)
            && skylit.iter().all(|&e| (e as usize) < entries)
            && input.0.is_empty();
        consistent.then_some(Self {
            signature,
            view,
            light,
            charts,
            headers,
            layers,
            normals,
            patch_of,
            contact,
            albedo,
            counts,
            patch_depth,
            neighbours,
            links,
            skylit,
            groups,
            sky,
            ground,
        })
    }
}

struct Writer<'output, W: Write>(&'output mut W);

impl<W: Write> Writer<'_, W> {
    fn words(&mut self, words: &[u32]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        self.0.write_all(&bytes)
    }

    fn count(&mut self, count: usize) -> io::Result<()> {
        self.words(&[count as u32])
    }

    fn list(&mut self, words: &[u32]) -> io::Result<()> {
        self.count(words.len())?;
        self.words(words)
    }

    fn bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.count(bytes.len())?;
        self.0.write_all(bytes)?;
        // Keeps later words aligned for readers that view the file in place.
        self.0.write_all(&[0; 3][..(4 - bytes.len() % 4) % 4])
    }

    fn halves(&mut self, values: &[Vec3]) -> io::Result<()> {
        let halves: Vec<u16> = values.iter().flat_map(Vec3::to_array).map(|x| f16::from_f32(x).to_bits()).collect();
        let words: Vec<u32> =
            halves.chunks(2).map(|pair| u32::from(pair[0]) | (u32::from(*pair.get(1).unwrap_or(&0)) << 16)).collect();
        self.count(values.len())?;
        self.words(&words)
    }

    fn floats(&mut self, values: &[f32]) -> io::Result<()> {
        self.list(&values.iter().map(|v| v.to_bits()).collect::<Vec<_>>())
    }

    fn vec3(&mut self, v: Vec3) -> io::Result<()> {
        self.words(&v.to_array().map(f32::to_bits))
    }
}

struct Reader<'bytes>(&'bytes [u8]);

impl Reader<'_> {
    fn word(&mut self) -> Option<u32> {
        let (head, tail) = self.0.split_first_chunk::<4>()?;
        self.0 = tail;
        Some(u32::from_le_bytes(*head))
    }

    fn u64(&mut self) -> Option<u64> {
        let (head, tail) = self.0.split_first_chunk::<8>()?;
        self.0 = tail;
        Some(u64::from_le_bytes(*head))
    }

    fn count(&mut self) -> Option<usize> {
        let count = self.word()? as usize;
        (count * 4 <= self.0.len()).then_some(count)
    }

    fn list(&mut self) -> Option<Vec<u32>> {
        let count = self.count()?;
        let (head, tail) = self.0.split_at(count * 4);
        self.0 = tail;
        // The file is little-endian, as every target Lares runs on is, so words copy straight across.
        Some(bytemuck::pod_collect_to_vec::<u8, u32>(head))
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let count = self.word()? as usize;
        let padded = count.div_ceil(4) * 4;
        if padded > self.0.len() {
            return None;
        }
        let (head, tail) = self.0.split_at(padded);
        self.0 = tail;
        Some(head[..count].to_vec())
    }

    fn halves(&mut self) -> Option<Vec<Vec3>> {
        let count = self.word()? as usize;
        let words = (count * 3).div_ceil(2);
        if words * 4 > self.0.len() {
            return None;
        }
        let (head, tail) = self.0.split_at(words * 4);
        self.0 = tail;
        let halves: Vec<f32> = head
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|c| [u16::from_le_bytes([c[0], c[1]]), u16::from_le_bytes([c[2], c[3]])])
            .map(|bits| f16::from_bits(bits).to_f32())
            .collect();
        Some((0..count).map(|i| vec3(halves[i * 3], halves[i * 3 + 1], halves[i * 3 + 2])).collect())
    }

    fn floats(&mut self) -> Option<Vec<f32>> {
        Some(self.list()?.into_iter().map(f32::from_bits).collect())
    }

    fn vec3(&mut self) -> Option<Vec3> {
        Some(vec3(f32::from_bits(self.word()?), f32::from_bits(self.word()?), f32::from_bits(self.word()?)))
    }
}

/// What the sun lit, per unit of its radiance.
pub struct Sunlight {
    direction: Vec3,
    /// (entry, irradiance per unit radiance) for every entry the sun reaches.
    direct: Vec<(u32, f32)>,
    /// Bounced irradiance per patch, per unit radiance.
    indirect: Vec<Vec3>,
}

/// Per-entry data derived from the asset at startup.
struct Derived {
    position: Vec<Vec3>,
    normal: Vec<Vec3>,
    taps: Vec<[(u32, f32); 4]>,
}

/// The runtime lighting: baked responses, the sun's current contribution and the cache words the GPU reads.
pub struct Lighting {
    pub baked: Arc<Baked>,
    derived: Arc<Derived>,
    sun: Sunlight,
    /// Three words per entry: indirect irradiance, direct irradiance and the direct light's direction.
    pub words: Vec<u32>,
}

impl Lighting {
    /// Derives what the asset leaves out. The sun is traced separately, with [`Self::trace_sun`] or a tracer.
    pub fn new(baked: Baked, objects: &[Object]) -> Self {
        let started = Instant::now();
        let placed = bake::placements(&baked.charts, &baked.headers);
        let depths: Vec<f32> = baked.layers.iter().map(|&bits| f32::from_bits(bits)).collect();
        let taps = bake::taps(
            objects,
            &baked.charts,
            &placed,
            &depths,
            &baked.patch_of,
            &baked.patch_depth,
            &baked.neighbours,
        );
        let position = parallel::map(placed.len(), |entry| {
            let (object, face, texel, _) = placed[entry];
            let item = objects[object as usize];
            let chart = baked.charts[object as usize];
            let axis = face / 2;
            let (origin, _) = plane(chart.origin, axis);
            let local = atlas::from_plane(origin + texel.as_vec2() * chart.spacing, depths[entry], axis);
            let position = item.pos + scene::rotate_z(local, item.rotation);
            // Pile is lit from the top of the pile, as the bake lights it.
            if matches!(item.kind, Kind::Rug | Kind::BathMat) {
                position.with_z(position.z.max(item.pos.z + item.local_extent().z))
            } else {
                position
            }
        });
        let normal = baked.normals.iter().map(|&word| decode_direction(word)).collect();
        info!("lighting derived in {:?}", started.elapsed());
        let patches = baked.counts.len();
        let entries = baked.entries();
        Self {
            baked: Arc::new(baked),
            derived: Arc::new(Derived { position, normal, taps }),
            sun: Sunlight { direction: Vec3::ZERO, direct: Vec::new(), indirect: vec![Vec3::ZERO; patches] },
            words: vec![0; entries * 3],
        }
    }

    /// Whether the sun has moved far enough since it was last traced to trace it again: about a minute of travel.
    /// Where each cache entry lies, and which way it faces, in world space.
    pub fn entries(&self) -> (&[Vec3], &[Vec3]) {
        (&self.derived.position, &self.derived.normal)
    }

    pub fn sun_moved(&self, sun: Sun) -> bool {
        sun.direction.dot(self.sun.direction) < 0.999_99
    }

    /// Traces the sun now.
    pub fn trace_sun(&mut self, objects: &[Object], direction: Vec3) {
        self.sun = trace(&self.baked, &self.derived, objects, direction);
    }

    /// A job that traces the sun on another thread; pass its result to [`Self::set_sun`].
    pub fn sun_tracer(&self, objects: &[Object], direction: Vec3) -> impl FnOnce() -> Sunlight + Send + 'static {
        let baked = Arc::clone(&self.baked);
        let derived = Arc::clone(&self.derived);
        let objects = objects.to_vec();
        move || trace(&baked, &derived, &objects, direction)
    }

    pub fn set_sun(&mut self, sunlight: Sunlight) {
        self.sun = sunlight;
    }
}

/// Traces which cached surfaces the sun's disc reaches, then bounces that light.
fn trace(baked: &Baked, derived: &Derived, objects: &[Object], direction: Vec3) -> Sunlight {
    let started = Instant::now();
    let shapes: Vec<Shape> = objects.iter().map(|&item| Shape::of(item)).collect();
    let space =
        Space { objects, shapes: &shapes, grid: baked.light.0, cells: &baked.light.1, candidates: &baked.light.2 };
    let direct: Vec<(u32, f32)> = if direction.z <= 0.0 {
        Vec::new()
    } else {
        let tangent =
            if direction.z.abs() < 0.9 { direction.cross(Vec3::Z) } else { direction.cross(Vec3::X) }.normalize();
        let bitangent = direction.cross(tangent);
        let lit = parallel::map(baked.skylit.len(), |slot| {
            let entry = baked.skylit[slot];
            let normal = derived.normal[entry as usize];
            let cosine = normal.dot(direction);
            if cosine <= 0.0 {
                return None;
            }
            let origin = derived.position[entry as usize] + normal * 0.003;
            // The sun's disc is 0.53° across; rays spread over it give the penumbra.
            let mut random = Random::new(entry);
            let mut open = 0;
            for ray in 0..4 {
                let s = bake::stratum(ray, 4, &mut random);
                let radius = s.x.sqrt() * 0.004_65;
                let toward =
                    (direction + (tangent * (s.y * TAU).cos() + bitangent * (s.y * TAU).sin()) * radius).normalize();
                open += u32::from(!space.blocked(origin, toward, 1000.0));
            }
            (open > 0).then_some((entry, cosine * open as f32 / 4.0))
        });
        lit.into_iter().flatten().collect()
    };
    let mut sums = vec![0.0f32; baked.counts.len()];
    for &(entry, value) in &direct {
        sums[baked.patch_of[entry as usize] as usize] += value;
    }
    let source: Vec<Vec3> =
        sums.iter().zip(&baked.counts).map(|(&sum, &count)| Vec3::splat(sum / count as f32)).collect();
    let indirect = bake::bounce_with(&baked.albedo, &baked.links, &source, Vec3::ZERO, Vec3::ZERO, ROUNDS);
    info!("sun traced in {:?}", started.elapsed());
    Sunlight { direction, direct, indirect }
}

impl Lighting {
    /// Recomputes every cache word for the current fixture settings, sky and sun.
    pub fn compose(&mut self, objects: &[Object], sun: Sun) {
        let baked = &self.baked;
        let derived = &self.derived;
        let colours: Vec<Vec3> = baked
            .groups
            .iter()
            .map(|group| {
                let light = objects[group.fixtures[0] as usize];
                light.emission_color * light.emission
            })
            .collect();
        let ground = sun.radiance * (sun.direction.z.max(0.0) * GROUND_ALBEDO / PI);
        let patches = parallel::map(baked.counts.len(), |patch| {
            let mut total =
                baked.sky[patch] * sun.sky + baked.ground[patch] * ground + self.sun.indirect[patch] * sun.radiance;
            for (group, colour) in baked.groups.iter().zip(&colours) {
                if colour.max_element() > 0.0 {
                    total += group.indirect[patch] * *colour;
                }
            }
            total
        });
        // Bounced light is smooth, so the paths' noise is filtered out over the patch grid.
        let patches = bake::smooth_patches(&patches, &baked.neighbours, &baked.patch_depth);
        let patches = bake::smooth_patches(&patches, &baked.neighbours, &baked.patch_depth);
        let entries = baked.entries();
        let mut direct = vec![Vec3::ZERO; entries];
        let mut toward = vec![Vec3::ZERO; entries];
        let luminance = vec3(0.2126, 0.7152, 0.0722);
        for (group, colour) in baked.groups.iter().zip(&colours) {
            if colour.max_element() <= 0.0 {
                continue;
            }
            let weight = colour.dot(luminance);
            for &(entry, value, direction) in &group.direct {
                direct[entry as usize] += *colour * value;
                toward[entry as usize] += decode_direction(direction) * (value * weight);
            }
        }
        let sun_weight = sun.radiance.dot(luminance);
        if sun_weight > 0.0 {
            for &(entry, value) in &self.sun.direct {
                direct[entry as usize] += sun.radiance * value;
                toward[entry as usize] += self.sun.direction * (value * sun_weight);
            }
        }
        let words = parallel::map(entries, |entry| {
            let mut indirect = Vec3::ZERO;
            for &(patch, weight) in &derived.taps[entry] {
                if patch != u32::MAX {
                    indirect += patches[patch as usize] * weight;
                }
            }
            let indirect = indirect * (f32::from(baked.contact[entry]) / 128.0);
            let direction = toward[entry].normalize_or(derived.normal[entry]);
            [encode_rgb(indirect), encode_rgb(direct[entry]), encode_direction(direction)]
        });
        self.words = words.into_iter().flatten().collect();
    }

    /// Irradiance at a surface point, for metering: the sum of direct and indirect light.
    pub fn irradiance(&self, objects: &[Object], object: u32, point: Vec3) -> Option<Vec3> {
        let entry = self.baked.find(objects, object, point)? as usize;
        Some(super::decode_rgb(self.words[entry * 3]) + super::decode_rgb(self.words[entry * 3 + 1]))
    }
}

/// Reads the baked lighting for `scene`, baking and saving it first if it is missing or stale.
pub fn load_or_bake(scene: &Scene) -> io::Result<Baked> {
    let path = baked_dir().join("lighting.bin");
    tracing::debug!(signature = scene.signature(), "lighting asset");
    let started = Instant::now();
    if let Ok(bytes) = fs::read(&path) {
        tracing::debug!(read = ?started.elapsed(), "lighting asset");
        match Baked::read(&bytes, scene.signature()) {
            Ok(baked) => {
                info!("lighting loaded in {:?}", started.elapsed());
                return Ok(baked);
            }
            Err(reason) => info!(reason, "rebaking lighting"),
        }
    }
    let (min, max) = scene.bounds();
    let baked = Baked::bake(scene.signature(), &scene.objects, min, max, &scene.light_entity_list());
    let mut bytes = Vec::new();
    baked.write(&mut bytes)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = path.with_extension("partial");
    fs::write(&partial, &bytes)?;
    fs::rename(&partial, &path)?;
    info!("{}: {} MB", path.display(), bytes.len() / 1_000_000);
    Ok(baked)
}

/// Where the baked lighting lives: `LARES_BAKED` if set, such as a service's state directory, else the source tree.
pub fn baked_dir() -> PathBuf {
    env::var_os("LARES_BAKED")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/baked"), PathBuf::from)
}

impl Lighting {
    /// Exposure and white balance for a view, from the cached light on a small grid of the surfaces it sees.
    pub fn meter(&self, objects: &[Object], eye: Vec3, forward: Vec3, right: Vec3, up: Vec3) -> (f32, Vec3) {
        let shapes: Vec<Shape> = objects.iter().map(|&item| Shape::of(item)).collect();
        let (grid, cells, candidates) = &self.baked.light;
        let luminance = vec3(0.2126, 0.7152, 0.0722);
        let mut illuminant = Vec3::ZERO;
        let mut log_sum = 0.0f32;
        let mut log_peak = -20.0f32;
        let mut samples = 0;
        for row in -1..=1 {
            for column in -1..=1 {
                let direction = (forward + right * (column as f32 * 0.65) + up * (row as f32 * 0.65)).normalize();
                let (distance, object) = grid::cast::<false, true>(
                    *grid,
                    cells,
                    candidates,
                    &shapes,
                    Query::View,
                    eye,
                    direction,
                    0.001,
                    scene::FAR,
                );
                if distance >= scene::FAR {
                    continue;
                }
                let Some(irradiance) = self.irradiance(objects, object, eye + direction * distance) else { continue };
                // Exposed for an 18% grey receiver, without compensating for albedo.
                let incident = irradiance / PI;
                let level = (incident.dot(luminance) * photometry::UNITS * 0.18).max(0.05).log2();
                illuminant += incident / incident.dot(luminance).max(0.0001);
                log_sum += level;
                log_peak = log_peak.max(level);
                samples += 1;
            }
        }
        if samples == 0 {
            return (photometry::EXPOSURE, Vec3::ONE);
        }
        let average = log_sum / samples as f32;
        let ev = (3.0 + average + ((log_peak - average) * 0.25).min(1.5)).clamp(3.0, 11.0);
        let white_balance = (Vec3::splat(samples as f32) / illuminant.max(Vec3::splat(0.001)))
            .clamp(Vec3::splat(0.65), Vec3::splat(2.2));
        (photometry::UNITS / (1.2 * ev.exp2()), Vec3::ONE.lerp(white_balance, 0.85))
    }
}
