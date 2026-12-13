//! Solar direction from NOAA's equations (<https://gml.noaa.gov/grad/solcalc/solareqns.PDF>).
use super::photometry;
use core::{f32::consts::PI, f64::consts::TAU};
use isthmus::{
    ShaderData,
    glam::{FloatExt, Vec3, vec3},
};
use jiff::{Timestamp, tz::TimeZone};
use std::time::{SystemTime, UNIX_EPOCH};

/// Deliberately coarse, with longitude east-positive.
pub const LATITUDE: f64 = 52.5;
pub const LONGITUDE: f64 = -1.5;
/// Clockwise from screen-up.
const NORTH_DEGREES: f64 = 100.0;

#[derive(Clone, Copy, PartialEq, ShaderData)]
pub struct Sun {
    /// Direction toward the sun in the renderer's z-up world.
    pub direction: Vec3,
    pub radiance: Vec3,
    pub sky: Vec3,
}

impl Sun {
    pub fn reaches_windows(self) -> bool {
        self.sky.max_element() > 0.0 || self.radiance.max_element() > 0.0
    }

    pub fn at_utc(unix_seconds: f64) -> Self {
        let timestamp = Timestamp::from_second(unix_seconds.floor() as i64).unwrap_or(Timestamp::UNIX_EPOCH);
        let date = TimeZone::UTC.to_datetime(timestamp).date();
        let day = date.day_of_year() - 1;
        let hour = unix_seconds.rem_euclid(86_400.0) / 3600.0;
        let gamma = TAU / f64::from(date.days_in_year()) * (f64::from(day) + (hour - 12.0) / 24.0);
        let [(sin, cos), (sin2, cos2), (sin3, cos3)] = [1.0, 2.0, 3.0].map(|harmonic| (gamma * harmonic).sin_cos());
        let equation = 229.18 * (0.000_075 + 0.001_868 * cos - 0.032_077 * sin - 0.014_615 * cos2 - 0.040_849 * sin2);
        let declination = 0.006_918 - 0.399_912 * cos + 0.070_257 * sin - 0.006_758 * cos2 + 0.000_907 * sin2
            - 0.002_697 * cos3
            + 0.001_48 * sin3;
        let (sin_h, cos_h) = (hour * 15.0 + equation * 0.25 + LONGITUDE - 180.0).to_radians().sin_cos();
        let (sin_d, cos_d) = declination.sin_cos();
        let (sin_l, cos_l) = LATITUDE.to_radians().sin_cos();
        let east = -cos_d * sin_h;
        let north = cos_l * sin_d - sin_l * cos_d * cos_h;
        let up = sin_l * sin_d + cos_l * cos_d * cos_h;
        let (sin_n, cos_n) = NORTH_DEGREES.to_radians().sin_cos();
        let direction =
            vec3((east * cos_n + north * sin_n) as f32, (east * sin_n - north * cos_n) as f32, up as f32).normalize();
        let elevation = direction.z;
        let daylight = (elevation + 0.10).smoothstep(0.0, 0.55);
        let (beam_lux, diffuse_lux) = photometry::clear_sky(elevation, f32::from(day));
        // Direct sun is near-white at midday and warms with air mass; blue comes from the sky.
        let warmth = elevation.smoothstep(0.0, 0.60);
        let direct_white = if warmth < 0.4 {
            photometry::warm_white(2200.0 + warmth * 4500.0)
        } else {
            photometry::daylight(4000.0 + (warmth - 0.4) * 3000.0)
        };
        // The cached sky integrates to 0.85*pi on a horizontal receiver; scaled to diffuse horizontal lux.
        let sky = vec3(0.0015, 0.0025, 0.006) * (1.0 - daylight)
            + photometry::daylight(10000.0) * (diffuse_lux / (0.85 * PI * photometry::UNITS));
        Self { direction, radiance: direct_white * (beam_lux / photometry::UNITS), sky }
    }
}

/// Wall-clock UTC seconds.
pub fn utc_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sun_position() {
        const EQUINOX: f64 = 1_773_964_800.0; // 2026-03-20 00:00 UTC
        let [night, morning, noon, evening] = [0.0, 8.0, 12.0, 16.0].map(|hour| Sun::at_utc(EQUINOX + hour * 3600.0));
        // North is 100° clockwise from up the screen, so east is down it and slightly left.
        let east = Vec3::new(-0.173_65, 0.984_81, 0.0);
        assert!(morning.direction.dot(east) > 0.5 && evening.direction.dot(east) < -0.5);
        // The equinox sun culminates at the colatitude.
        assert!((noon.direction.z - 37.5f32.to_radians().sin()).abs() < 0.02);
        assert!(night.direction.z < 0.0 && night.radiance == Vec3::ZERO && night.sky.max_element() < 0.01);
        let [summer, winter] = [1_782_000_000.0, 1_797_811_200.0].map(|day| Sun::at_utc(day + 12.0 * 3600.0));
        assert!(summer.direction.z > winter.direction.z + 0.4);
    }
}
