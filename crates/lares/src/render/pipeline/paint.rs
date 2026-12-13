//! Draw the lit floor plan on the GPU and composite it over the sky.
use crate::{
    floor_plan::model::Kind,
    render::{
        Globals,
        light::{
            illumination::{self, Grid, Map},
            shadows::Lights,
        },
        surface::{
            self, HEIGHT_SCALE, Mark, WALL_TOP,
            projection::{self, Surface},
        },
        weather,
    },
};
use isthmus_2d::prelude::*;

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

/// Static floor coverage, albedo and satin sheen at the plan's pixel centres.
pub(super) fn floor_cache(map: Map, marks: Grid<'_, Mark>, sightline: (Vec2, Vec2, f32), floor_count: u32) -> Vec4 {
    let point = sightline.0;
    let mut range = marks.range(map.tile(point));
    let mut end = range.x;
    while end < range.y {
        let index = marks.index(end);
        if index >= floor_count {
            break;
        }
        // Glossy tiles on desktop preserve their full normal and roughness during lighting.
        #[cfg(not(feature = "android"))]
        {
            let mark = marks.get(index);
            if mark.kind == Kind::Tile && surface::coverage(mark.distance(point), sightline.2) > 0.0 {
                return -Vec4::W;
            }
        }
        end += 1;
    }
    range.y = end;
    let (response, _, alpha) = floor_material(marks, range, sightline);
    response.extend(alpha)
}

fn floor_material(marks: Grid<'_, Mark>, range: UVec2, sightline: (Vec2, Vec2, f32)) -> (Vec3, Vec4, f32) {
    let (point, lean, pixel) = sightline;
    let mut floor = Vec3::ZERO;
    let mut floor_finish = Vec4::ZERO;
    let mut floor_sheen = 0.0;
    let mut floor_alpha = 0.0;
    for offset in range.x..range.y {
        let mark = marks.item(offset);
        let fill = surface::coverage(mark.distance(point), pixel);
        if fill > 0.0 {
            let (albedo, finish, sheen) = surface::floor_sample(mark, point, lean, pixel);
            floor += albedo * fill;
            floor_finish += finish * fill;
            floor_sheen += sheen * fill;
            floor_alpha += fill;
        }
    }
    if floor_alpha > 0.0 {
        let response = (floor + vec3(0.80, 0.76, 0.68) * floor_sheen) / floor_alpha;
        (
            response,
            floor_finish.truncate().normalize_or_zero().extend(floor_finish.w / floor_alpha),
            floor_alpha.min(1.0),
        )
    } else {
        (Vec3::ZERO, Vec4::ZERO, 0.0)
    }
}

pub(super) fn shade(
    lights: Lights<'_>,
    marks: Grid<'_, Mark>,
    light: &Image,
    heights: &Image,
    materials: &Image,
    flooring: &Image,
    cell: IVec2,
    sightline: (Vec2, Vec2, f32),
    architecture: UVec2,
    target_lighting: bool,
) -> Vec4 {
    #[cfg(feature = "android")]
    let _ = target_lighting;
    let (point, lean, pixel) = sightline;
    let Lights { map, geometry, .. } = lights;
    let range = marks.range(map.tile(point));
    if range.x == range.y {
        return Vec4::W;
    }
    let mut wall_end = range.x;
    #[cfg(not(feature = "android"))]
    let mut floor_end = range.x;
    let mut wall_cap = 0.0;
    let mut exterior_cap = 0.0;
    let mut bevel = Vec2::ZERO;
    let cap_point = point - lean * WALL_TOP;
    let edge_samples = vec2(0.006, 0.008);
    for offset in range.x..range.y {
        let index = marks.index(offset);
        if index >= architecture.y {
            break;
        }
        wall_end = offset + 1;
        if index < architecture.x {
            #[cfg(not(feature = "android"))]
            {
                floor_end = wall_end;
            }
            continue;
        }
        let mark = marks.get(index);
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

    let mut layers = [Surface::EMPTY; 2];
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

    // Visit near surfaces first so opaque furniture hides expensive materials behind it.
    let mut glass = Surface::EMPTY;
    let mut offset = range.y;
    while offset > wall_end {
        offset -= 1;
        let mark = marks.item(offset);
        let glass_mark = mark.kind == Kind::GlassPane;
        let lowest = if glass_mark { glass.height } else { layers[usize::from(layers[0].alpha < 1.0)].height };
        if mark.top <= lowest {
            continue;
        }
        let surface = if cfg!(feature = "android") {
            projection::paint_cached(mark, point, lean, pixel, materials)
        } else {
            projection::paint(mark, point, lean, pixel)
        };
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

    let [foreground, behind] = layers;

    let floor = if foreground.alpha < 1.0 && behind.alpha < 1.0 {
        let cached = flooring.texel(cell);
        #[cfg(not(feature = "android"))]
        let (response, finish, alpha) = if cached.w < 0.0 {
            floor_material(marks, UVec2::new(range.x, floor_end), sightline)
        } else {
            (cached.truncate(), Vec4::ZERO, cached.w)
        };
        #[cfg(feature = "android")]
        let (response, finish, alpha) = (cached.truncate(), Vec4::ZERO, cached.w);
        Surface {
            alpha,
            color: response * vec3(0.18, 0.22, 0.25),
            response,
            receiver: point,
            finish,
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
    #[cfg(not(feature = "android"))]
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
            #[cfg(feature = "android")]
            let (direct, specular) = (Vec3::ZERO, Vec3::ZERO);
            #[cfg(not(feature = "android"))]
            let (direct, specular) = lights.illuminate::<true>(surface, view, target_lighting);
            let height = surface.height / HEIGHT_SCALE + surface.normal.z * 0.004;
            let bounce = if surface.door_axis != Vec2::ZERO {
                // Sample room fill beside the leaf, rather than applying floor-contact
                // shading to the full height of the wood.
                let axis = surface.door_axis;
                let side = axis.perp() * (illumination::TEXEL * 1.55);
                let normal = surface.normal.truncate();
                let receiver = surface.receiver + side * normal.dot(axis.perp());
                let across = side * (1.0 - normal.length());
                let along = axis * (illumination::TEXEL * 0.55);
                let a = light.sample_raw(map.uv(receiver - across - along));
                let b = light.sample_raw(map.uv(receiver + across + along));
                ((a.truncate() + b.truncate()) * 0.5).extend(1.0)
            } else if surface.thin_cap || surface.normal.z == 0.0 {
                // Offset vertical faces into free space before sampling the probe cache.
                let receiver = surface.receiver + surface.normal.truncate() * (illumination::TEXEL * 0.5);
                light.sample_raw(map.uv(receiver))
            } else {
                illumination::sample(map, geometry, heights, light, surface.receiver.extend(height))
            };
            let indirect = bounce.truncate().max(Vec3::ZERO);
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

fn weather_fade(house_bounds: Rect, point: Vec2) -> f32 {
    let distance = (house_bounds.min - point).max(point - house_bounds.max).max(Vec2::ZERO).length();
    distance.smoothstep(0.0, 2.0)
}

pub(super) fn sky_field(house_bounds: Rect, point: Vec2, globals: Globals) -> Vec3 {
    weather::sky_field(
        globals.weather_time,
        point - house_bounds.center(),
        weather::sky_phase(globals.sun.direction.z),
        globals.weather,
        weather_fade(house_bounds, point),
    )
}

pub(super) fn background(map: Map, house_bounds: Rect, point: Vec2, pixel: f32, globals: Globals, sky: Vec3) -> Vec3 {
    let falloff = ((map.uv(point) - 0.5) * vec2(1.3, 0.9)).length_squared();
    let shade = 0.55 + 0.45 / (1.0 + falloff);
    let grid = ((point + 0.5).fract_gl() - 0.5).abs().min_element();
    let grid = surface::coverage(grid - 0.0028, pixel) * (1.0 - pixel * 32.0).clamp(0.0, 1.0);
    let fade = weather_fade(house_bounds, point);
    let sky =
        weather::precipitation(sky, globals.weather_time, point - house_bounds.center(), pixel, globals.weather, fade);
    (vec3(0.012, 0.018, 0.026) + sky * 0.48) * shade + vec3(0.016, 0.021, 0.022) * grid * (1.0 - 0.55 * fade)
}
