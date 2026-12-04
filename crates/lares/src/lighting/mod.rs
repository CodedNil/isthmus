//! Unified lighting: one surface radiance cache that every source feeds, read once per pixel.
//!
//! Each object's surface is parameterized without meshes or UVs. Its local box is projected along each of the six
//! axis directions, and every surface facing that direction is peeled into a layer at its depth along the axis, so
//! the projection is a layered depth image. A surface point finds its lighting by projecting onto the face its
//! normal points along and matching its depth against the layers of the four nearest texels.
//!
//! The cache holds direct light with soft shadows and multi-bounce indirect light. Fixtures and the sky are baked
//! as separate linear responses that are summed for the current brightness and colour of each, and the sun is
//! traced on the CPU as it moves, so turning a light on or the sun moving changes only the cached values.
use crate::{home::Object, scene};
use isthmus::prelude::*;

pub mod atlas;
pub mod bake;
pub mod path;
pub mod solver;
pub mod volume;

/// One object's six projected faces.
#[derive(Clone, Copy, Default, ShaderData)]
pub struct Chart {
    /// Local position of texel (0, 0, 0)'s centre.
    pub origin: Vec3,
    /// Texel spacing in metres.
    pub spacing: f32,
    /// Texel counts along local x, y and z.
    pub size: UVec3,
    /// First header slot of the object's faces, or `u32::MAX` when it has no chart.
    pub base: u32,
}

/// Header slots hold the first layer entry above this many bits, and the layer count below them.
pub const COUNT_BITS: u32 = 3;
pub const MAX_LAYERS: u32 = (1 << COUNT_BITS) - 1;

impl Chart {
    /// The face of `axis` (0..3) pointing along `negative`: its first slot, and its width and height in texels.
    pub fn face(self, axis: u32, negative: bool) -> (u32, UVec2) {
        let size = self.size;
        let (offset, shape) = if axis == 0 {
            (0, uvec2(size.y, size.z))
        } else if axis == 1 {
            (2 * size.y * size.z, uvec2(size.x, size.z))
        } else {
            (2 * (size.y * size.z + size.x * size.z), uvec2(size.x, size.y))
        };
        (self.base + offset + u32::from(negative) * shape.x * shape.y, shape)
    }

    /// The number of header slots the chart uses.
    pub const fn slots(self) -> u32 {
        2 * (self.size.x * self.size.y + self.size.y * self.size.z + self.size.x * self.size.z)
    }
}

/// The coordinates of `v` across the face of `axis`, and along it.
pub fn plane(v: Vec3, axis: u32) -> (Vec2, f32) {
    if axis == 0 {
        (v.yz(), v.x)
    } else if axis == 1 {
        (v.xz(), v.y)
    } else {
        (v.xy(), v.z)
    }
}

/// Shared-exponent RGB, nine bits of mantissa each.
pub fn encode_rgb(color: Vec3) -> u32 {
    let color = color.max_num(Vec3::ZERO).min_num(Vec3::splat(65_000.0));
    let largest = color.max_element();
    if largest < 1.0e-9 {
        return 0;
    }
    let exponent = (largest.log2().floor() as i32 + 1).clamp(-15, 16);
    let scale = (9 - exponent) as f32;
    let scale = scale.exp2();
    let mantissa = (color * scale).round().min_num(Vec3::splat(511.0)).as_uvec3();
    mantissa.x | (mantissa.y << 9) | (mantissa.z << 18) | (((exponent + 15) as u32) << 27)
}

pub fn decode_rgb(word: u32) -> Vec3 {
    let exponent = (word >> 27) as i32 - 15;
    let scale = ((exponent - 9) as f32).exp2();
    uvec3(word & 511, (word >> 9) & 511, (word >> 18) & 511).as_vec3() * scale
}

/// Octahedral unit vector in 16 bits.
pub fn encode_direction(direction: Vec3) -> u32 {
    let n = direction / direction.abs().element_sum().max_num(1.0e-6);
    let signs = vec2(if n.x >= 0.0 { 1.0 } else { -1.0 }, if n.y >= 0.0 { 1.0 } else { -1.0 });
    let p = if n.z < 0.0 { (Vec2::ONE - n.yx().abs()) * signs } else { n.xy() };
    let q = ((p * 0.5 + 0.5) * 255.0).round().clamp_num(Vec2::ZERO, Vec2::splat(255.0)).as_uvec2();
    q.x | (q.y << 8)
}

pub fn decode_direction(word: u32) -> Vec3 {
    let p = uvec2(word & 255, (word >> 8) & 255).as_vec2() / 255.0 * 2.0 - 1.0;
    let n = p.extend(1.0 - p.abs().element_sum());
    let t = (-n.z).clamp_num(0.0, 1.0);
    vec3(n.x + if n.x >= 0.0 { -t } else { t }, n.y + if n.y >= 0.0 { -t } else { t }, n.z).normalize()
}

/// Light arriving at a surface point: indirect and direct irradiance, and the direction most direct light comes from.
#[derive(Clone, Copy, Default)]
pub struct Incident {
    pub indirect: Vec3,
    pub direct: Vec3,
    pub direction: Vec3,
    /// Whether any cached texel covered the point.
    pub coverage: f32,
}

/// Weighted sums of the cached light on one face near a point: indirect, direct, direction and total weight.
#[derive(Clone, Copy, Default)]
struct Gathered {
    indirect: Vec3,
    direct: Vec3,
    direction: Vec3,
    total: f32,
}

/// Bilinear gather from the four texels of one face around `local`, using each texel's layer at `local`'s depth.
#[inline(never)]
fn gather(
    chart: Chart,
    headers: &[u32],
    layers: &[u32],
    light: &[u32],
    local: Vec3,
    face: u32,
    reach: f32,
) -> Gathered {
    let mut result = Gathered::default();
    let axis = face >> 1;
    let (offset, shape) = chart.face(axis, face & 1 == 1);
    let (uv, depth) = plane(local, axis);
    let (origin, _) = plane(chart.origin, axis);
    let cell = ((uv - origin) / chart.spacing).max_num(Vec2::ZERO).min_num((shape - UVec2::ONE).as_vec2());
    let base = cell.floor().as_uvec2().min(shape - UVec2::ONE);
    let fraction = cell - base.as_vec2();
    let tolerance = (chart.spacing * 1.5 + 0.004) * reach;
    let mut corner = 0;
    while corner < 4 {
        let step = uvec2(corner & 1, corner >> 1);
        let texel = (base + step).min(shape - UVec2::ONE);
        let header = headers[(offset + texel.x + shape.x * texel.y) as usize];
        let w = Vec2::ONE - (step.as_vec2() - fraction).abs();
        let bilinear = w.x * w.y;
        let start = header >> COUNT_BITS;
        let count = header & MAX_LAYERS;
        let mut layer = 0;
        while layer < count {
            let entry = start + layer;
            let separation = (f32::from_bits(layers[entry as usize]) - depth).abs();
            if separation < tolerance {
                let w = bilinear * (1.0 - separation / tolerance).max_num(0.0);
                let words = entry as usize * 3;
                let direct = decode_rgb(light[words + 1]);
                result.indirect += decode_rgb(light[words]) * w;
                result.direct += direct * w;
                result.direction += decode_direction(light[words + 2]) * (direct.max_element() * w);
                result.total += w;
                layer = count;
            }
            layer += 1;
        }
        corner += 1;
    }
    result
}

/// Reads the cache for a point on an object; `local` and `normal` are in the object's frame.
///
/// `layers` holds each entry's depth, `light` three words per entry: indirect, direct, and the direct light's
/// direction in the low 16 bits.
#[inline(never)]
pub fn incident(chart: Chart, headers: &[u32], layers: &[u32], light: &[u32], local: Vec3, normal: Vec3) -> Incident {
    let mut result = Incident::default();
    if chart.base == u32::MAX {
        return result;
    }
    // Projections blend across rounded edges, so a smooth surface is not faceted.
    let square = normal * normal;
    let weights = square * square;
    let mut sum = Gathered::default();
    let mut axis = 0;
    while axis < 3 {
        let (weight, facing) = if axis == 0 {
            (weights.x, normal.x)
        } else if axis == 1 {
            (weights.y, normal.y)
        } else {
            (weights.z, normal.z)
        };
        if weight > 0.01 {
            let face = gather(chart, headers, layers, light, local, axis * 2 + u32::from(facing < 0.0), 1.0);
            sum.indirect += face.indirect * weight;
            sum.direct += face.direct * weight;
            sum.direction += face.direction * weight;
            sum.total += face.total * weight;
        }
        axis += 1;
    }
    // Rough surfaces such as shag pile can face away from every projection that holds them, so any face with a
    // sample nearby stands in.
    let coverage = if sum.total < 1.0e-4 {
        let mut face = 0;
        while face < 6 {
            let other = gather(chart, headers, layers, light, local, face, 3.0);
            sum.indirect += other.indirect;
            sum.direct += other.direct;
            sum.direction += other.direction;
            sum.total += other.total;
            face += 1;
        }
        sum.total
    } else {
        sum.total / weights.element_sum().max_num(1.0e-6)
    };
    if sum.total > 1.0e-6 {
        result.indirect = sum.indirect / sum.total;
        result.direct = sum.direct / sum.total;
        result.coverage = coverage.min_num(1.0);
    }
    // The direction is in world space; callers fall back to their world normal where there is none.
    result.direction = if sum.direction.length_squared() > 1.0e-12 { sum.direction.normalize() } else { Vec3::ZERO };
    result
}

/// Rotates a world-space normal into the object's frame.
pub fn local_normal(item: Object, normal: Vec3) -> Vec3 {
    scene::unrotate_z(normal, item.rotation)
}

/// The cached entry nearest a surface point on `object`, if its chart covers it. `depth` reads an entry's depth.
pub fn find(
    charts: &[Chart],
    headers: &[u32],
    depth: impl Fn(usize) -> f32,
    objects: &[Object],
    object: u32,
    point: Vec3,
) -> Option<u32> {
    let item = objects[object as usize];
    let chart = charts[object as usize];
    if chart.base == u32::MAX {
        return None;
    }
    let local = scene::unrotate_z(point - item.pos, item.rotation);
    let normal = scene::object_normal(item, local);
    let magnitude = normal.abs();
    let axis =
        if magnitude.z >= magnitude.x && magnitude.z >= magnitude.y { 2 } else { u32::from(magnitude.x < magnitude.y) };
    let (_, facing) = plane(normal, axis);
    let (offset, shape) = chart.face(axis, facing < 0.0);
    let (uv, along) = plane(local, axis);
    let (origin, _) = plane(chart.origin, axis);
    let cell = ((uv - origin) / chart.spacing).round();
    let mut best = None;
    let mut nearest = chart.spacing * 2.0 + 0.01;
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            let texel = cell + vec2(dx as f32, dy as f32);
            if texel.x < 0.0 || texel.y < 0.0 || texel.x >= shape.x as f32 || texel.y >= shape.y as f32 {
                continue;
            }
            let texel = texel.as_uvec2();
            let header = headers[(offset + texel.x + shape.x * texel.y) as usize];
            let start = header >> COUNT_BITS;
            for layer in 0..header & MAX_LAYERS {
                let entry = start + layer;
                let separation =
                    (depth(entry as usize) - along).abs() + (dx.abs() + dy.abs()) as f32 * chart.spacing * 0.25;
                if separation < nearest {
                    nearest = separation;
                    best = Some(entry);
                }
            }
        }
    }
    best
}
