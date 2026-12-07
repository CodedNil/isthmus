//! Draw the lit floor plan on the GPU and composite it over the sky.
use crate::{
    home::Kind,
    render::{
        Globals, Sun,
        light::{
            illumination::{self, Blocker, Map, Source},
            shadows,
        },
        surface::{
            self, HEIGHT_SCALE, Mark, WALL_TOP,
            projection::{self, Surface},
        },
        weather,
    },
};
use isthmus::prelude::*;
use isthmus_2d::Rect;

/// Keep the nearest two visible layers; the partitioned wall cap wins height ties.
fn insert_layer(layers: &mut [Surface; 2], surface: Surface, wall_cap: bool) {
    let covers = |height: f32| if wall_cap { surface.height >= height } else { surface.height > height };
    if covers(layers[0].height) {
        layers[1] = layers[0];
        layers[0] = surface;
    } else if covers(layers[1].height) {
        layers[1] = surface;
    }
}

pub(super) fn shade(
    map: Map,
    blockers: &[Blocker],
    blocker_bins: &[UVec2],
    blocker_indices: &[u32],
    marks: &[Mark],
    bins: &[UVec2],
    indices: &[u32],
    paths: &[u32],
    sources: &[Source],
    light: &Image,
    heights: &Image,
    point: Vec2,
    lean: Vec2,
    pixel: f32,
    sun: Sun,
    architecture: UVec2,
) -> Vec4 {
    let range = map.indices(bins, point);
    if range.x == range.y {
        return Vec4::W;
    }
    let (mut floor_end, mut wall_end) = (range.x, range.x);
    let mut wall_cap = 0.0;
    let mut exterior_cap = 0.0;
    let mut bevel = Vec2::ZERO;
    let cap_point = point - lean * WALL_TOP;
    let edge_samples = vec2(0.006, 0.008);
    for offset in range.x..range.y {
        let index = indices[offset as usize];
        if index >= architecture.y {
            break;
        }
        wall_end = offset + 1;
        if index < architecture.x {
            floor_end = wall_end;
            continue;
        }
        let mark = marks[index as usize];
        let sample = surface::coverage(mark.distance(cap_point), pixel);
        wall_cap += sample;
        if mark.kind == Kind::ExteriorWall {
            exterior_cap += sample;
        }
        bevel += vec2(
            surface::coverage(mark.distance(cap_point - edge_samples), pixel),
            surface::coverage(mark.distance(cap_point + edge_samples), pixel),
        );
    }

    // Visit near surfaces first so opaque furniture hides expensive materials behind it.
    let mut layers = [Surface::EMPTY; 2];
    let mut glass = Surface::EMPTY;
    let mut offset = range.y;
    while offset > wall_end {
        offset -= 1;
        let mark = marks[indices[offset as usize] as usize];
        let glass_mark = mark.kind == Kind::GlassPane;
        let lowest = if glass_mark { glass.height } else { layers[if layers[0].alpha >= 1.0 { 0 } else { 1 }].height };
        if mark.top <= lowest {
            continue;
        }
        let surface = projection::paint(mark, point, lean, pixel);
        if surface.alpha > 0.0 {
            if glass_mark {
                if surface.height > glass.height {
                    glass = surface;
                }
            } else {
                insert_layer(&mut layers, surface, false);
            }
        }
    }

    // The wall runs partition one cap. Add their antialias coverage at shared edges.
    if wall_cap > 0.0 {
        let shade = 1.0 + 0.15 * (bevel.y.min(1.0) - bevel.x.min(1.0));
        let cap = Surface {
            color: surface::wall_top(cap_point, pixel, exterior_cap / wall_cap) * shade,
            alpha: wall_cap.min(1.0),
            height: WALL_TOP,
            ..Surface::EMPTY
        };
        insert_layer(&mut layers, cap, true);
    }
    let [foreground, behind] = layers;

    let mut floor = Vec3::ZERO;
    let mut floor_finish = Vec4::ZERO;
    let mut floor_sheen = 0.0;
    let mut floor_alpha = 0.0;
    if foreground.alpha < 1.0 && behind.alpha < 1.0 {
        for offset in range.x..floor_end {
            let mark = marks[indices[offset as usize] as usize];
            let fill = surface::coverage(mark.distance(point), pixel);
            if fill > 0.0 {
                let (albedo, finish, sheen) = surface::floor_sample(mark, point, lean, pixel);
                floor += albedo * fill;
                floor_finish += finish * fill;
                floor_sheen += sheen * fill;
                floor_alpha += fill;
            }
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

    let mut color = Vec3::ZERO;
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
    let view = (-lean).extend(1.0).normalize();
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
            let (direct, specular) = shadows::evaluate(map, paths, blockers, sources, surface, view, sun);
            let height = surface.height / HEIGHT_SCALE + surface.normal.z * 0.004;
            let bounce = if surface.thin_cap || surface.normal.z == 0.0 {
                // Offset vertical faces into free space before sampling the probe cache.
                let receiver = surface.receiver + surface.normal.truncate() * (illumination::TEXEL * 0.5);
                light.sample_raw(map.uv(receiver))
            } else {
                illumination::sample(
                    map,
                    blockers,
                    blocker_bins,
                    blocker_indices,
                    heights,
                    light,
                    surface.receiver.extend(height),
                )
            };
            let indirect = bounce.truncate();
            // Lift dim bounce light with less gain in bright areas.
            let fill = 1.0 + 3.8 / (1.0 + indirect.max_element() * 22.0);
            irradiance = direct + indirect * fill;
            surface.color *= 0.48 + 0.52 * bounce.w;
            if glossy {
                highlight = specular * reflect_weight;
            }
        }
        color = color.lerp(surface.color + surface.response * irradiance, surface.alpha);
    }
    color += highlight * (1.0 - glass.alpha);

    // Store the surviving background weight alongside the linear, premultiplied plan.
    let background = (1.0 - floor.alpha) * (1.0 - behind.alpha) * (1.0 - foreground.alpha) * (1.0 - glass.alpha);
    color.extend(background)
}

pub(super) fn background(map: Map, house_bounds: Rect, point: Vec2, pixel: f32, globals: Globals) -> Vec3 {
    let falloff = ((map.uv(point) - 0.5) * vec2(1.3, 0.9)).length_squared();
    let shade = 0.55 + 0.45 / (1.0 + falloff);
    let grid = ((point + 0.5).fract_gl() - 0.5).abs().min_element();
    let grid = surface::coverage(grid - 0.0028, pixel) * (1.0 - pixel * 32.0).clamp(0.0, 1.0);
    let distance = (house_bounds.min - point).max(point - house_bounds.max).max(Vec2::ZERO).length();
    let fade = distance.smoothstep(0.0, 2.0);
    let sky = weather::scene(
        globals.weather_time,
        point - house_bounds.center(),
        pixel,
        weather::sky_phase(globals.sun.direction.z),
        globals.weather,
        fade,
    );
    (vec3(0.012, 0.018, 0.026) + sky * 0.48) * shade + vec3(0.016, 0.021, 0.022) * grid * (1.0 - 0.55 * fade)
}
