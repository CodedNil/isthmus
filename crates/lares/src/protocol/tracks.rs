//! Radar sensors, and their tracks mapped onto the centred plan.
use super::calibration::Posture;
use glam::Vec2;
#[cfg(feature = "server")]
use glam::vec2;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Track {
    pub id: u32,
    pub position: Vec2,
    /// The sensor's reported height range in metres.
    pub height: Option<Vec2>,
    pub posture: Option<Posture>,
}

#[cfg(feature = "server")]
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RadarTrack {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub minz: Option<f32>,
    pub maxz: Option<f32>,
}

#[cfg(feature = "server")]
impl RadarTrack {
    pub(crate) fn in_range(&self) -> bool {
        (-20.0..=20.0).contains(&self.x) && (0.0..=20.0).contains(&self.y) && self.z.is_finite()
    }

    pub(crate) fn height_bounds(&self) -> Option<Vec2> {
        let max = self.maxz.filter(|max| (0.01..=3.0).contains(max))?;
        let min = self.minz?;
        (-0.25..=max).contains(&min).then(|| vec2(min.max(0.0), max))
    }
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

#[cfg(feature = "server")]
impl Sensor {
    pub const ALL: [Self; 3] = [Self::Kitchen, Self::Lounge, Self::Bedroom];
}

#[cfg(feature = "server")]
pub fn fuse<T: Copy + Ord>(
    frames: [(&[RadarTrack], T); 3],
    project: impl Fn(Sensor, &RadarTrack) -> (Vec2, Option<Posture>),
) -> Vec<(Track, (T, Detection))> {
    let mut tracks: Vec<(Track, (T, Detection))> = Vec::new();
    let sensors = [(Sensor::Kitchen, 0), (Sensor::Lounge, 1 << 31), (Sensor::Bedroom, 1 << 30)];
    for ((sensor, ids), (source, seen)) in sensors.into_iter().zip(frames) {
        let mut incoming: Vec<_> = source
            .iter()
            .filter(|track| track.in_range())
            .map(|track| {
                let (position, posture) = project(sensor, track);
                Some(Track { position, id: (track.id & 0x3fff_ffff) | ids, height: track.height_bounds(), posture })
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
                track.posture = match (track.posture, other.posture) {
                    (Some(a), Some(b)) if a != b => None,
                    (a, b) => a.or(b),
                };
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

    #[test]
    fn radar_fusion_preserves_distinct_ids_and_reconciles_posture() {
        let sample = [RadarTrack { id: 1, y: 1.0, minz: Some(0.7), maxz: Some(1.5), ..RadarTrack::default() }];
        let source = [(&sample[..], 1), (&sample[..], 2), (&sample[..], 0)];
        let tracks = fuse(source, |sensor, _| match sensor {
            Sensor::Kitchen => (Vec2::ZERO, Some(Posture::Standing)),
            Sensor::Lounge => (Vec2::X * 0.2, Some(Posture::Sitting)),
            Sensor::Bedroom => (Vec2::X * 3.0, Some(Posture::Lying)),
        });
        assert_eq!(tracks.len(), 2);
        assert!(tracks[0].0.position.abs_diff_eq(Vec2::X * 0.1, 0.001));
        assert_eq!((tracks[0].1.0, tracks[0].1.1.sensor, tracks[0].0.posture), (2, Sensor::Lounge, None));
        assert_eq!(tracks[1].0.posture, Some(Posture::Lying));
        assert_ne!(tracks[0].0.id, tracks[1].0.id);
    }
}
