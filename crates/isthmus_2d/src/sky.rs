//! Shader-safe weather intensities and palette, separate from each app's projection and particles.
use crate::noise::simplex_noise;
use isthmus::prelude::*;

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

impl WeatherCondition {
    /// Interpolates the intensities of each weather effect.
    pub fn lerp(self, to: Self, amount: f32) -> Self {
        Self {
            fog: self.fog.lerp(to.fog, amount),
            cloud: self.cloud.lerp(to.cloud, amount),
            rain: self.rain.lerp(to.rain, amount),
            snow: self.snow.lerp(to.snow, amount),
            lightning: self.lightning.lerp(to.lightning, amount),
            hail: self.hail.lerp(to.hail, amount),
        }
    }
}

/// Maps a WMO weather code to the shared visual intensities.
pub fn condition(code: u8) -> WeatherCondition {
    let cloudy = |cloud, fog| WeatherCondition { cloud, fog, ..WeatherCondition::default() };
    let rain = |rain, cloud, fog| WeatherCondition { rain, ..cloudy(cloud, fog) };
    let snow = |snow, cloud, fog| WeatherCondition { snow, ..cloudy(cloud, fog) };
    let storm = |wet, fog, hail| WeatherCondition { lightning: 1.0, hail, ..rain(wet, 1.0, fog) };
    match code {
        1 => cloudy(0.25, 0.0),
        2 => cloudy(0.55, 0.0),
        3 => cloudy(1.0, 0.0),
        45 => cloudy(0.45, 0.6),
        48 => cloudy(0.5, 0.75),
        51 => rain(0.15, 0.85, 0.08),
        53 => rain(0.3, 0.95, 0.14),
        55 => rain(0.45, 1.0, 0.22),
        56 => rain(0.2, 0.9, 0.12),
        57 => rain(0.4, 1.0, 0.24),
        61 => rain(0.3, 0.8, 0.04),
        63 => rain(0.6, 0.95, 0.1),
        65 => rain(1.0, 1.0, 0.25),
        66 => rain(0.35, 0.9, 0.08),
        67 => rain(0.9, 1.0, 0.24),
        71 => snow(0.3, 0.85, 0.08),
        73 => snow(0.6, 0.95, 0.2),
        75 => snow(1.0, 1.0, 0.45),
        77 => snow(0.25, 0.9, 0.16),
        80 => rain(0.35, 0.6, 0.02),
        81 => rain(0.65, 0.75, 0.08),
        82 => rain(1.0, 0.95, 0.22),
        85 => snow(0.35, 0.65, 0.06),
        86 => snow(0.9, 0.9, 0.32),
        95 => storm(0.7, 0.12, 0.0),
        96 => storm(0.75, 0.16, 0.6),
        99 => storm(0.85, 0.3, 1.0),
        _ => WeatherCondition::default(),
    }
}

/// Three rotated octaves used as the mass and billow texture of a cloud.
pub fn cloud_noise(mut p: Vec2) -> f32 {
    let mut density = simplex_noise(p) * 0.5;
    let rotate = |p: Vec2| vec2(p.x * 1.6 + p.y * 1.2, p.y * 1.6 - p.x * 1.2);
    p = rotate(p);
    density += simplex_noise(p) * 0.25;
    p = rotate(p);
    density += simplex_noise(p) * 0.125;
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

/// Blends the sky palette at a vertical position.
pub fn gradient(vertical: f32, phase: Vec3) -> Vec3 {
    vec3(0.006, 0.012, 0.035)
        .lerp(vec3(0.025, 0.04, 0.095), vertical)
        .lerp(vec3(0.08, 0.34, 0.62).lerp(vec3(0.32, 0.67, 0.87), vertical), phase.x)
        .lerp(vec3(0.10, 0.16, 0.30).lerp(vec3(0.22, 0.25, 0.45), vertical), phase.y * 0.8)
        .lerp(vec3(0.78, 0.30, 0.20).lerp(vec3(0.38, 0.22, 0.42), vertical), phase.z * 0.9)
}

/// Computes the shared cloud tint and silhouette from the two noise samples.
pub fn cloud_appearance(mass: f32, billows: f32, phase: Vec3, cloud: f32) -> (Vec3, f32) {
    let threshold = 0.68 - cloud * 0.4;
    let density = (mass + (billows - 0.5) * 0.18).smoothstep(threshold - 0.04, threshold + 0.2);
    let lit = (billows * 0.35 + mass * 0.65).smoothstep(0.28, 0.82);
    let tint = vec3(0.20, 0.24, 0.31)
        .lerp(vec3(0.30, 0.34, 0.41), lit)
        .lerp(vec3(0.74, 0.79, 0.84).lerp(vec3(0.88, 0.91, 0.94), lit), phase.x)
        .lerp(vec3(0.58, 0.43, 0.46).lerp(vec3(0.73, 0.58, 0.57), lit), phase.z * 0.45);
    (tint, density)
}
