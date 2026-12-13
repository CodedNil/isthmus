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
    pub facing: Option<Vec2>,
    pub provisional: bool,
    pub uncertainty: f32,
}

/// Opt-in timing for the newest radar observation in a presence update.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct PresenceTiming {
    pub sensor: Sensor,
    pub received_to_publish_ms: u32,
    pub published_unix_ms: i64,
}

#[cfg(feature = "server")]
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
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
