//! Screen-resolution mineral detail and dielectric specular for polished worktops.
use super::style::{Mark, coverage, grain, hash};
use crate::home::Kind;
use core::f32::consts::PI;
use isthmus::prelude::*;
use isthmus_2d::{Quad, Sdf as _, Shape};

// Jittered, faceted grains in physical units. Fade out unresolved grains as the view zooms out.
fn grains(point: Vec2, period: f32, size: f32, pixel: f32) -> Vec4 {
    let footprint = pixel / period;
    let filter = (1.0 - footprint * 1.75).clamp(0.0, 1.0);
    if filter <= 0.0 {
        return Vec4::ZERO;
    }
    let cell = (point / period).floor();
    let seed = hash(cell);
    let jitter = vec2(hash(cell + 15.3), hash(cell - 4.6)) - 0.5;
    let local = (point / period - cell - 0.5 - jitter * 0.26).rotate(Vec2::from_angle(seed * 5.9));
    let p = local.abs();
    let radius = (0.093 + hash(cell + 7.1) * 0.16) * size;
    let edge = p.y.max(p.x * 0.74 + p.y * 0.51) - radius;
    let mask = coverage(edge, footprint) * filter;
    vec4(mask, seed, jitter.x, jitter.y)
}

/// A flake contains many tiny facets. A narrow lobe catches each facet over a small angle.
fn glint(flake: Vec4, half: Vec3) -> f32 {
    let slope = half.truncate() / half.z.max(0.2);
    let angle = slope / 0.019 + flake.zw() * 6.3;
    let cell = angle.floor();
    let id = cell + flake.zw() * 43.7;
    let facet = vec2(hash(id + 3.9), hash(id - 7.4)) * 0.34 + 0.33;
    let delta = angle - cell - facet;
    let peak = (1.0 - delta.length_squared() / 0.105).clamp(0.0, 1.0).powi(3);
    peak * (0.32 + hash(id + 17.3) * 0.68)
}

fn glint_direction(lean: Vec2) -> Vec3 {
    let view = (-lean).extend(1.0).normalize();
    (view + vec3(-0.24, 0.15, 0.96)).normalize()
}

/// The RGB albedo, perceptual roughness in the normal's w component, and mica sheen.
pub fn sample(mark: Mark, point: Vec2, distance: f32, lean: Vec2, pixel: f32) -> (Vec3, Vec4, Vec3) {
    let mineral = grains(point, 0.011, 0.83, pixel);
    let dust = grains(point.rotate(vec2(0.6, 0.8)) + 0.81, 0.0045, 0.85, pixel);
    let veins = grain(point, 31.0, pixel);

    let mica = (mineral.y * 2.65 - 1.76).clamp(0.0, 1.0);
    let feldspar = mineral.z * 0.20 + 1.0;
    let crystal = vec3(0.026, 0.027, 0.029).lerp(vec3(0.21, 0.20, 0.178) * feldspar, mica);
    let base = mark.color * (0.93 + veins * 0.14 + coverage(distance + 0.005, pixel) * 0.07);
    let mut albedo = base.lerp(crystal, mineral.x * 0.79);
    albedo += vec3(0.063, 0.061, 0.055) * (dust.x * dust.y.powi(3));

    // Sparse, bigger mica grains keep a readable footprint at plan zoom.
    let flake = grains(point.rotate(vec2(0.8, -0.6)) - 2.4, 0.034, 0.45, pixel);
    let mica_mask = flake.x * coverage(0.78 - flake.y, 0.22);
    let half = glint_direction(lean);
    let fine = mineral.x * (0.36 + 0.64 * mineral.x);
    let sparkle = mica_mask * (0.075 + 1.55 * glint(flake, half)) + fine * mica * glint(mineral, half) * 0.98;
    let sheen = vec3(0.36, 0.35, 0.32) * sparkle;
    let slope = mineral.zw() * (mineral.x * 0.34) + dust.zw() * (dust.x * 0.16);
    let normal = slope.extend(1.0).normalize();
    let mut roughness = 0.34 + veins * 0.095 + mineral.x * (0.065 - mica * 0.13) + (pixel * 9.0).min(0.07);
    let mut exposed = 1.0;
    if mark.kind == Kind::KitchenSink {
        let q = mark.quad;
        let p = q.local(point);
        let basin = Shape::rounded_rect(Quad::new(Vec2::ZERO, q.size * vec2(0.35, 0.72), Vec2::X), 0.10);
        let bowl = coverage(basin.distance_at(p), pixel);
        let brushed = grain(p * vec2(1.0, 6.0), 32.0, pixel * 6.0);
        albedo = albedo.lerp(vec3(0.24, 0.25, 0.25) * (0.95 + p.y / q.size.y * 0.58 + brushed * 0.26), bowl);
        exposed = 1.0 - bowl;
        roughness *= exposed;
    }
    (albedo, normal.extend(roughness), sheen * exposed)
}

/// Honed charcoal stone with larger, subdued inclusions and thin pale grout.
pub fn tile(albedo: Vec3, point: Vec2, lean: Vec2, pixel: f32) -> (Vec3, Vec4, f32) {
    let tile = point / 0.30;
    let id = tile.floor();
    let local = tile - id;
    let edge = local.min(Vec2::ONE - local).min_element() * 0.30;
    let grout = coverage(edge - 0.0015, pixel);
    let seed = hash(id);
    let sample = point + vec2(seed * 2.9, seed * 5.7);
    let cloudy = grain(sample, 14.0, pixel);
    let strata = ((local - 0.5) * 0.30).rotate(Vec2::from_angle(seed * 2.47));
    let curl = (strata.x * 24.0 + seed * 6.3).sin() * 0.051 + (strata.x * 47.0 + strata.y * 17.0).sin() * 0.015;
    let layer = (strata.y + curl) * (17.0 + seed * 9.0) + cloudy * 0.41;
    let ridge = (layer.fract_gl() - 0.5).abs();
    let trace = coverage(ridge - 0.024, pixel * 26.0) * (1.0 - pixel * 78.0).clamp(0.0, 1.0);
    let halo = (1.0 - ridge * 5.8).clamp(0.0, 1.0).powi(2);
    let branch = (0.59 + (strata.x * 26.0 + layer).sin() * 0.42 + cloudy * 0.22).clamp(0.0, 1.0);
    let mineral = grains(sample, 0.022, 0.91, pixel);
    let body = albedo * (1.0 + (seed - 0.5) * 0.15 + cloudy * 0.31);
    let inclusion = vec3(0.028, 0.030, 0.034).lerp(vec3(0.081, 0.084, 0.086), mineral.y);
    let stone =
        body.lerp(inclusion, mineral.x * 0.38).lerp(vec3(0.083, 0.086, 0.089), (trace * 0.13 + halo * 0.085) * branch);
    let normal = (mineral.zw() * (mineral.x * 0.13)).extend(1.0).normalize();
    let roughness = 0.75 + cloudy * 0.07 + grout * 0.12;
    let mica = grains(sample.rotate(vec2(0.8, 0.6)) + 1.18, 0.029, 0.61, pixel);
    let glimmer = mica.x * coverage(0.84 - mica.y, 0.18) * glint(mica, glint_direction(lean)) * (1.0 - grout) * 0.061;
    (stone.lerp(vec3(0.136, 0.129, 0.115), grout), normal.extend(roughness), glimmer)
}

/// GGX distribution, correlated Smith masking and Schlick Fresnel for a dielectric.
pub fn specular(finish: Vec4, view: Vec3, lamp: Vec3) -> f32 {
    let normal = finish.truncate();
    let half = (view + lamp).normalize_or_zero();
    let nl = normal.dot(lamp).max(0.0);
    let nv = normal.dot(view).max(0.0);
    let nh = normal.dot(half).max(0.0);
    let a2 = finish.w.powi(4).max(0.001);
    let distribution = a2 / (PI * (nh * nh * (a2 - 1.0) + 1.0).powi(2));
    let masking = (nv * (a2 + (1.0 - a2) * nl * nl).sqrt() + nl * (a2 + (1.0 - a2) * nv * nv).sqrt()).max(0.001);
    let fresnel = 0.041 + 0.959 * (1.0 - view.dot(half).clamp(0.0, 1.0)).powi(5);
    (distribution * 0.5 / masking * fresnel * nl).min(1.2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polish_peaks_at_the_mirror_angle() {
        let finish = Vec3::Z.extend(0.34);
        let lamp = vec3(0.4, 0.0, 1.0).normalize();
        let aligned = specular(finish, vec3(-lamp.x, 0.0, lamp.z), lamp);
        let off_axis = specular(finish, lamp, lamp);
        assert!(aligned > 0.10 && aligned > off_axis * 8.0);
        assert_eq!(specular(finish, Vec3::Z, -lamp), 0.0);
    }

    #[test]
    fn mica_glints_change_with_a_small_angle() {
        let flake = vec4(0.70, 0.85, 0.0, 0.0);
        let facet = vec2(hash(Vec2::splat(3.9)), hash(Vec2::splat(-7.4))) * 0.34 + 0.33;
        let angle = facet * 0.019;
        let aligned = glint(flake, angle.extend(1.0).normalize());
        let shifted = glint(flake, (angle + vec2(0.0076, 0.0)).extend(1.0).normalize());
        assert!(aligned > 0.30 && shifted < aligned * 0.18);
    }
}
