//! Radar sensors, and their tracks mapped onto the centred plan.
use glam::{Mat2, Vec2, vec2};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Track {
    pub id: u32,
    pub position: Vec2,
    /// The sensor's reported height range in metres.
    pub height: Option<Vec2>,
}

#[cfg(feature = "server")]
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RadarTrack {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub z: f32,
    pub minz: Option<f32>,
    pub maxz: Option<f32>,
}

#[cfg(feature = "server")]
impl RadarTrack {
    pub(super) fn in_range(&self) -> bool {
        (-20.0..=20.0).contains(&self.x) && (0.0..=20.0).contains(&self.y) && self.z.is_finite()
    }

    pub(super) fn height_bounds(&self) -> Option<Vec2> {
        let max = self.maxz.filter(|max| (0.01..=3.0).contains(max))?;
        let min = self.minz.unwrap_or(0.0);
        (-0.25..=max).contains(&min).then(|| vec2(min.max(0.0), max))
    }
}

/// Carries a point across by the positions of three calibration samples.
fn remap(point: Vec2, from: [Vec2; 3], to: [Vec2; 3]) -> Vec2 {
    let basis = |[a, b, c]: [Vec2; 3]| Mat2::from_cols(b - a, c - a);
    to[0] + basis(to) * (basis(from).inverse() * (point - from[0]))
}

/// Map kitchen radar coordinates to the centred plan in metres.
pub fn room_position(point: Vec2) -> Vec2 {
    remap(point, [vec2(1.49, 5.19), vec2(-1.55, 1.03), vec2(-1.49, 4.85)], [
        vec2(-0.52, 1.98),
        vec2(-4.2, -1.35),
        vec2(-0.35, -0.35),
    ])
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Detection {
    pub sensor: Sensor,
    /// Metres in centred floor-plan coordinates.
    pub position: Vec2,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum Sensor {
    Kitchen,
    Lounge,
    Bedroom,
}

impl Sensor {
    pub fn to_plan(self, point: Vec2) -> Vec2 {
        match self {
            Self::Kitchen => room_position(point),
            Self::Lounge => room_position(remap(point, [vec2(0.09, 1.16), vec2(-0.10, 5.97), vec2(2.47, 2.72)], [
                vec2(1.54, 5.11),
                vec2(-1.62, 1.07),
                vec2(-1.38, 4.87),
            ])),
            Self::Bedroom => {
                // Initial alignment from the mount by the headboard and the aim toward the hall.
                let mount = vec2(5.67, 0.51);
                let forward = (vec2(3.60, -0.25) - mount).normalize();
                mount + forward * point.y - forward.perp() * point.x
            }
        }
    }
}

#[cfg(feature = "server")]
pub fn fuse<T: Copy + Ord>(frames: [(&[RadarTrack], T); 3]) -> Vec<(Track, (T, Detection))> {
    let mut tracks: Vec<(Track, (T, Detection))> = Vec::new();
    let sensors = [(Sensor::Kitchen, 0), (Sensor::Lounge, 1 << 31), (Sensor::Bedroom, 1 << 30)];
    for ((sensor, ids), (source, seen)) in sensors.into_iter().zip(frames) {
        let mut incoming: Vec<_> = source
            .iter()
            .filter(|track| track.in_range())
            .map(|track| {
                let position = sensor.to_plan(vec2(track.x, track.y));
                Some(Track { position, id: (track.id & 0x3fff_ffff) | ids, height: track.height_bounds() })
            })
            .collect();
        // People seen by two sensors are within 75 cm. Pair the closest first.
        let mut pairs: Vec<_> = tracks
            .iter()
            .enumerate()
            .flat_map(|(i, (a, _))| {
                incoming.iter().enumerate().filter_map(move |(j, b)| {
                    let distance = a.position.distance_squared(b.as_ref()?.position);
                    (distance <= 0.75 * 0.75).then_some((distance, i, j))
                })
            })
            .collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut matched = vec![false; tracks.len()];
        for (_, i, j) in pairs {
            if !matched[i]
                && let Some(other) = incoming[j].take()
            {
                matched[i] = true;
                let (track, (last, detection)) = &mut tracks[i];
                if seen > *last {
                    *last = seen;
                    *detection = Detection { sensor, position: other.position };
                }
                track.position = track.position.midpoint(other.position);
                track.height = match (track.height, other.height) {
                    (Some(a), Some(b)) => Some(vec2(a.x.min(b.x), a.y.max(b.y))),
                    (a, b) => a.or(b),
                };
            }
        }
        tracks.extend(incoming.into_iter().flatten().map(|track| {
            let detection = Detection { sensor, position: track.position };
            (track, (seen, detection))
        }));
    }
    tracks
}

#[cfg(test)]
#[cfg(feature = "server")]
mod tests {
    use super::*;

    fn merged(frames: [&[RadarTrack]; 3]) -> Vec<Track> {
        fuse(frames.map(|tracks| (tracks, ()))).into_iter().map(|(track, _)| track).collect()
    }

    #[test]
    fn radar_fusion() {
        let first =
            [RadarTrack { id: 1, x: -1.62, y: 1.07, minz: Some(0.7), maxz: Some(1.5), ..RadarTrack::default() }];
        let lounge =
            [RadarTrack { id: 1, x: -0.10, y: 5.97, minz: Some(0.8), maxz: Some(1.7), ..RadarTrack::default() }];
        let both = merged([&first, &lounge, &[]]);
        assert_eq!((both.len(), both[0].id), (1, 1));
        assert!(both[0].position.abs_diff_eq(room_position(vec2(-1.62, 1.07)), 0.001));
        assert!(both[0].height.unwrap().abs_diff_eq(vec2(0.7, 1.7), 0.001));
        let fused = fuse([(&first, 1), (&lounge, 2), (&[], 0)]);
        let (_, (seen, detection)) = &fused[0];
        assert_eq!(*seen, 2);
        assert_eq!(detection.sensor, Sensor::Lounge);
        assert!(detection.position.abs_diff_eq(Sensor::Lounge.to_plan(vec2(lounge[0].x, lounge[0].y)), 0.001));
        assert_eq!(merged([&first, &[], &[]]).len(), 1);
        assert_eq!(merged([&[], &lounge, &[]]).len(), 1);
    }

    #[test]
    fn bedroom_tracks() {
        let track = [RadarTrack { id: 1, y: 1.0, ..RadarTrack::default() }];
        let both = merged([&track, &[], &track]);
        assert_eq!(both.len(), 2);
        assert_ne!(both[0].id, both[1].id);
        let Vec2 { x, y } = both[1].position;
        assert!((4.6..4.8).contains(&x) && (0.1..0.2).contains(&y));
    }
}
