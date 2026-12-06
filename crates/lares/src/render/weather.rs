//! Weather over the floor plan and sky previews for the forecast.
use core::f32::consts::TAU;
use isthmus::prelude::*;

const VISIBLE_ALPHA: f32 = 1.0 / 1024.0;

#[derive(Clone, Copy, Default, PartialEq, ShaderData)]
#[shader_data(unorm16)]
pub struct WeatherCondition {
    pub fog: f32,
    pub cloud: f32,
    pub rain: f32,
    pub snow: f32,
    pub lightning: f32,
    pub hail: f32,
}

/// Core 2-lane avalanche mixer for hash functions
fn avalanche(mut value: UVec2) -> UVec2 {
    value = value.wrapping_mul(UVec2::splat(1_664_525)).wrapping_add(UVec2::splat(1_013_904_223));
    value.x = value.x.wrapping_add(value.y.wrapping_mul(1_664_525));
    value.y = value.y.wrapping_add(value.x.wrapping_mul(1_664_525));
    value ^= value >> 16;
    value.x = value.x.wrapping_add(value.y.wrapping_mul(1_664_525));
    value.y = value.y.wrapping_add(value.x.wrapping_mul(1_664_525));
    value ^= value >> 16;
    value
}

fn hash(p: Vec2) -> Vec2 {
    let value = avalanche(uvec2(p.x as i32 as u32, p.y as i32 as u32));
    vec2(value.x as f32, value.y as f32) * 2.328_306_4e-10
}

#[inline(never)]
fn simplex_noise(p: Vec2) -> f32 {
    const K1: f32 = 0.366_025_42;
    const K2: f32 = 0.211_324_87;
    let cell = (p + (p.x + p.y) * K1).floor();
    let a = p - cell + (cell.x + cell.y) * K2;
    let corner = if a.x > a.y { vec2(1.0, 0.0) } else { vec2(0.0, 1.0) };
    let b = a - corner + K2;
    let c = a - 1.0 + 2.0 * K2;
    let contribution = |offset: Vec2, point: Vec2| {
        let falloff = (0.5 - point.length_squared()).max(0.0);
        falloff * falloff * falloff * falloff * point.dot(hash(cell + offset) * 2.0 - 1.0)
    };
    70.0 * (contribution(Vec2::ZERO, a) + contribution(corner, b) + contribution(Vec2::ONE, c))
}

/// A scattered field of brief, expanding impacts seen from above.
fn rain_impacts(point: Vec2, time: f32, pixel: f32, strength: f32) -> f32 {
    if strength <= VISIBLE_ALPHA {
        return 0.0;
    }
    let cell_size = 18.0;
    let cell = (point / cell_size).floor();
    let random = hash(cell);
    let cycle = time * (0.8 + random.y * 0.8) + random.x;
    let age = cycle.fract();
    let impact = hash(cell + cycle.floor() * vec2(41.3, 19.7));
    let center = (cell + 0.34 + impact * 0.32) * cell_size;
    let distance = point.distance(center);
    let radius = 0.7 + age * (3.3 + impact.y * 1.1);
    let blur = pixel.max(0.5);
    let ring = (distance - radius).abs().smoothstep(0.55 + blur * 0.5, 0.0) / blur.max(1.0);
    let splash = distance.smoothstep(2.0 + blur * 0.4, 0.0) * age.smoothstep(0.20, 0.0);
    let alive = age.smoothstep(0.0, 0.08) * age.smoothstep(0.75, 0.22);
    let active = hash(cell + cycle.floor() * 17.1).x.smoothstep(1.0 - strength, 1.15 - strength);
    (ring * 0.52 + splash * 0.58) * alive * active
}

/// Two depths of soft flakes and small tumbling hailstones.
fn flakes(point: Vec2, time: f32, pixel: f32, strength: f32, hail: bool) -> f32 {
    if strength <= VISIBLE_ALPHA {
        return 0.0;
    }
    let mut coverage = 0.0;
    for layer in 0..2 {
        let depth = layer as f32;
        let velocity = if hail { vec2(17.0, -8.0) } else { vec2(6.0, -2.2) } * (1.0 + depth * 0.6);
        let cell_size = if hail { 19.0 } else { 24.0 };
        let local = point - velocity * time + depth * vec2(14.3, 8.9);
        let cell = (local / cell_size).floor();
        let random = hash(cell + depth * 71.3);
        let wobble = (time * (1.0 + random.y) + random.x * TAU).sin();
        let center = (cell + 0.30 + random * 0.40) * cell_size + vec2(wobble * 1.9, wobble * 0.8);
        let radius = if hail { 0.85 } else { 1.25 + depth * 0.62 };
        let blur = pixel.max(0.75);
        let flake = local.distance(center).smoothstep(radius + blur * 0.45, radius * 0.35);
        let density = hash(cell + depth * 7.6 + 12.0).x.smoothstep(1.0 - strength * 0.84, 1.13 - strength * 0.84);
        coverage += flake * density * (0.48 + depth * 0.28) / blur.max(1.0);
    }
    coverage.saturate()
}

/// Three cloud octaves.
fn cloud_noise(mut p: Vec2) -> f32 {
    let mut density = simplex_noise(p) * 0.5;
    for octave in 0..2 {
        p = vec2(p.x * 1.6 + p.y * 1.2, p.y * 1.6 - p.x * 1.2);
        density += simplex_noise(p) * if octave == 0 { 0.25 } else { 0.125 };
    }
    0.5 + density * 0.5
}

/// Daylight, blue-hour and twilight palette weights for a sun height.
pub fn sky_phase(sun_y: f32) -> Vec3 {
    let daylight = sun_y.smoothstep(-0.04, 0.2);
    vec3(
        daylight,
        sun_y.smoothstep(-0.32, -0.08) * (1.0 - daylight),
        sun_y.smoothstep(-0.18, 0.0) * sun_y.smoothstep(0.2, 0.02),
    )
}

fn sky(vertical: f32, phase: Vec3) -> Vec3 {
    vec3(0.006, 0.012, 0.035)
        .lerp(vec3(0.025, 0.04, 0.095), vertical)
        .lerp(vec3(0.08, 0.34, 0.62).lerp(vec3(0.32, 0.67, 0.87), vertical), phase.x)
        .lerp(vec3(0.10, 0.16, 0.30).lerp(vec3(0.22, 0.25, 0.45), vertical), phase.y * 0.8)
        .lerp(vec3(0.78, 0.30, 0.20).lerp(vec3(0.38, 0.22, 0.42), vertical), phase.z * 0.9)
}

fn clouds(point: Vec2, phase: Vec3, weather: WeatherCondition) -> (Vec3, f32, f32) {
    let mass = cloud_noise(point * 0.14 + vec2(0.0, 6.1));
    let billows = cloud_noise(point * 0.8 - vec2(0.0, 3.7));
    let threshold = 0.68 - weather.cloud * 0.4;
    let density = (mass + (billows - 0.5) * 0.18).smoothstep(threshold - 0.04, threshold + 0.2);
    let lit = (billows * 0.35 + mass * 0.65).smoothstep(0.28, 0.82);
    let tint = vec3(0.20, 0.24, 0.31)
        .lerp(vec3(0.30, 0.34, 0.41), lit)
        .lerp(vec3(0.74, 0.79, 0.84).lerp(vec3(0.88, 0.91, 0.94), lit), phase.x)
        .lerp(vec3(0.58, 0.43, 0.46).lerp(vec3(0.73, 0.58, 0.57), lit), phase.z * 0.45);
    let cover = density.lerp(0.92, weather.rain * 0.52);
    (tint, cover * weather.cloud.smoothstep(0.0, 0.4), billows)
}

pub fn scene(time: f32, point: Vec2, pixel: f32, phase: Vec3, weather: WeatherCondition, fade: f32) -> Vec3 {
    let haze = fade * (2.0 - fade);
    let particles = fade * fade;
    // Broad sky colour under the grid, with the static tint of overcast conditions.
    let mut color = sky(0.36 + 0.22 * (1.0 - point.length() * 0.10).saturate(), phase);
    let overcast = vec3(0.13, 0.17, 0.23).lerp(vec3(0.37, 0.48, 0.56), phase.x);
    color = color.lerp(overcast, weather.cloud * 0.64 + weather.fog * 0.18);
    if weather.cloud * fade > VISIBLE_ALPHA {
        let (tint, cover, billows) = clouds(point * 0.58 + vec2(time * 0.018, -time * 0.008), phase, weather);
        let cloud_fade = fade + fade * (1.0 - fade) * (billows - 0.5) * 1.8;
        color = color.lerp(tint, cover * cloud_fade * 0.68);
    }
    color = color.lerp(overcast * 0.76, weather.rain * haze * 0.22);
    if weather.fog * haze > VISIBLE_ALPHA {
        let banks = 0.5 + simplex_noise(point * 0.18 + vec2(time * 0.015, 12.0)) * 0.5;
        color = color.lerp(vec3(0.52, 0.60, 0.64), weather.fog * haze * (0.34 + banks * 0.30));
    }
    if particles > VISIBLE_ALPHA {
        let rain = rain_impacts(point * 76.0, time, pixel * 76.0, weather.rain);
        let snow = flakes(point * 76.0, time, pixel * 76.0, weather.snow, false);
        let hail = flakes(point * 76.0, time, pixel * 76.0, weather.hail, true);
        color = color.lerp(vec3(0.73, 0.84, 0.91), rain * particles * 0.72);
        color = color.lerp(vec3(0.94, 0.97, 1.0), (snow + hail * 0.72).saturate() * particles);
    }
    let flash = (time * 2.7).sin().smoothstep(0.96, 1.0) * weather.lightning;
    color.lerp(vec3(0.62, 0.73, 0.94), flash * fade * 0.41)
}

pub fn forecast_sky(point: Vec2, daylight: f32, weather: WeatherCondition) -> Vec3 {
    let phase = vec3(daylight, 0.0, 0.0);
    let clear = sky(point.y.smoothstep(1.0, 0.0), phase);
    let (tint, cover, _) = clouds(point * 3.0, phase, weather);
    clear.lerp(tint, cover).lerp(vec3(0.63, 0.69, 0.73), weather.fog * 0.58)
}

pub fn mix(a: WeatherCondition, b: WeatherCondition, t: f32) -> WeatherCondition {
    WeatherCondition {
        fog: a.fog.lerp(b.fog, t),
        cloud: a.cloud.lerp(b.cloud, t),
        rain: a.rain.lerp(b.rain, t),
        snow: a.snow.lerp(b.snow, t),
        lightning: a.lightning.lerp(b.lightning, t),
        hail: a.hail.lerp(b.hail, t),
    }
}

pub fn condition(code: u8) -> WeatherCondition {
    match code {
        1 => WeatherCondition { cloud: 0.25, ..WeatherCondition::default() },
        2 => WeatherCondition { cloud: 0.55, ..WeatherCondition::default() },
        3 => WeatherCondition { cloud: 1.0, ..WeatherCondition::default() },
        45 => WeatherCondition { fog: 0.6, cloud: 0.45, ..WeatherCondition::default() },
        48 => WeatherCondition { fog: 0.75, cloud: 0.5, ..WeatherCondition::default() },
        51 => WeatherCondition { rain: 0.15, cloud: 0.85, fog: 0.08, ..WeatherCondition::default() },
        53 => WeatherCondition { rain: 0.3, cloud: 0.95, fog: 0.14, ..WeatherCondition::default() },
        55 => WeatherCondition { rain: 0.45, cloud: 1.0, fog: 0.22, ..WeatherCondition::default() },
        56 => WeatherCondition { rain: 0.2, cloud: 0.9, fog: 0.12, ..WeatherCondition::default() },
        57 => WeatherCondition { rain: 0.4, cloud: 1.0, fog: 0.24, ..WeatherCondition::default() },
        61 => WeatherCondition { rain: 0.3, cloud: 0.8, fog: 0.04, ..WeatherCondition::default() },
        63 => WeatherCondition { rain: 0.6, cloud: 0.95, fog: 0.1, ..WeatherCondition::default() },
        65 => WeatherCondition { rain: 1.0, cloud: 1.0, fog: 0.25, ..WeatherCondition::default() },
        66 => WeatherCondition { rain: 0.35, cloud: 0.9, fog: 0.08, ..WeatherCondition::default() },
        67 => WeatherCondition { rain: 0.9, cloud: 1.0, fog: 0.24, ..WeatherCondition::default() },
        71 => WeatherCondition { snow: 0.3, cloud: 0.85, fog: 0.08, ..WeatherCondition::default() },
        73 => WeatherCondition { snow: 0.6, cloud: 0.95, fog: 0.2, ..WeatherCondition::default() },
        75 => WeatherCondition { snow: 1.0, cloud: 1.0, fog: 0.45, ..WeatherCondition::default() },
        77 => WeatherCondition { snow: 0.25, cloud: 0.9, fog: 0.16, ..WeatherCondition::default() },
        80 => WeatherCondition { rain: 0.35, cloud: 0.6, fog: 0.02, ..WeatherCondition::default() },
        81 => WeatherCondition { rain: 0.65, cloud: 0.75, fog: 0.08, ..WeatherCondition::default() },
        82 => WeatherCondition { rain: 1.0, cloud: 0.95, fog: 0.22, ..WeatherCondition::default() },
        85 => WeatherCondition { snow: 0.35, cloud: 0.65, fog: 0.06, ..WeatherCondition::default() },
        86 => WeatherCondition { snow: 0.9, cloud: 0.9, fog: 0.32, ..WeatherCondition::default() },
        95 => WeatherCondition { rain: 0.7, cloud: 1.0, fog: 0.12, lightning: 1.0, ..WeatherCondition::default() },
        96 => WeatherCondition {
            rain: 0.75,
            cloud: 1.0,
            fog: 0.16,
            lightning: 1.0,
            hail: 0.6,
            ..WeatherCondition::default()
        },
        99 => WeatherCondition {
            rain: 0.85,
            cloud: 1.0,
            fog: 0.3,
            lightning: 1.0,
            hail: 1.0,
            ..WeatherCondition::default()
        },
        _ => WeatherCondition::default(),
    }
}
