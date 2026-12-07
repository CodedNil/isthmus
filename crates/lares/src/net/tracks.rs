use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Track {
    pub id: u32,
    pub position: [f32; 2],
    pub height: Option<[f32; 2]>,
}

#[cfg(any(feature = "server", test))]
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

#[cfg(any(feature = "server", test))]
impl RadarTrack {
    pub(super) fn in_range(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.z.is_finite()
            && self.x.abs() <= 20.0
            && (0.0..=20.0).contains(&self.y)
    }

    /// The sensor's reported height range in metres.
    pub fn height_bounds(&self) -> Option<[f32; 2]> {
        let max = self.maxz.filter(|max| (0.01..=3.0).contains(max))?;
        let min = self.minz.unwrap_or(0.0);
        (-0.25..=max).contains(&min).then_some([min.max(0.0), max])
    }
}

fn remap(point: [f32; 2], from: [[f32; 2]; 3], to: [[f32; 2]; 3]) -> [f32; 2] {
    let [a, b, c] = from;
    let u = [b[0] - a[0], b[1] - a[1]];
    let v = [c[0] - a[0], c[1] - a[1]];
    let p = [point[0] - a[0], point[1] - a[1]];
    let determinant = u[0] * v[1] - u[1] * v[0];
    let s = (p[0] * v[1] - p[1] * v[0]) / determinant;
    let t = (u[0] * p[1] - u[1] * p[0]) / determinant;
    [0, 1].map(|i| to[0][i] + s * (to[1][i] - to[0][i]) + t * (to[2][i] - to[0][i]))
}

const KITCHEN_SAMPLES: [[f32; 2]; 3] = [[1.49, 5.19], [-1.55, 1.03], [-1.49, 4.85]];
const KITCHEN_PLAN: [[f32; 2]; 3] = [[-0.52, 1.98], [-4.2, -1.35], [-0.35, -0.35]];

/// Map kitchen radar coordinates to the centred plan in metres.
pub fn room_position(x: f32, y: f32) -> [f32; 2] {
    remap([x, y], KITCHEN_SAMPLES, KITCHEN_PLAN)
}

#[derive(Clone, Copy)]
pub enum Sensor {
    Kitchen,
    Lounge,
    Bedroom,
}

impl Sensor {
    pub const ALL: [Self; 3] = [Self::Kitchen, Self::Lounge, Self::Bedroom];
    const BEDROOM_DOOR: [f32; 2] = [3.60, -0.25];
    const BEDROOM_MOUNT: [f32; 2] = [5.67, 0.51];

    #[cfg(feature = "server")]
    pub const fn authority(self) -> &'static str {
        match self {
            Self::Kitchen => "192.168.0.133:80",
            Self::Lounge => "192.168.0.145:80",
            Self::Bedroom => "192.168.0.234:80",
        }
    }

    fn to_plan(self, x: f32, y: f32) -> [f32; 2] {
        match self {
            Self::Kitchen => room_position(x, y),
            Self::Lounge => {
                let [x, y] =
                    remap([x, y], [[0.09, 1.16], [-0.10, 5.97], [2.47, 2.72]], [[1.54, 5.11], [-1.62, 1.07], [
                        -1.38, 4.87,
                    ]]);
                room_position(x, y)
            }
            Self::Bedroom => {
                // Initial alignment from the mount by the headboard and the aim toward the hall.
                let [mx, my] = Self::BEDROOM_MOUNT;
                let [dx, dy] = Self::BEDROOM_DOOR;
                let [fx, fy] = [dx - mx, dy - my];
                let length = fx.hypot(fy);
                [mx + (fx * y + fy * x) / length, my + (fy * y - fx * x) / length]
            }
        }
    }

    #[cfg(feature = "client")]
    pub fn mount(self) -> ([f32; 2], [f32; 2], f32) {
        let height = match self {
            Self::Kitchen => 2.2,
            Self::Lounge => 1.3,
            Self::Bedroom => 2.0,
        };
        (self.to_plan(0.0, 0.0), self.to_plan(0.0, 1.0), height)
    }
}

#[cfg(any(feature = "server", test))]
pub fn fuse_timed<T: Copy + Ord>(frames: [(&[RadarTrack], T); 3]) -> Vec<(Track, T)> {
    let mut tracks = Vec::new();
    for ((sensor, (source, seen)), ids) in Sensor::ALL.into_iter().zip(frames).zip([0, 1 << 31, 1 << 30]) {
        let incoming = source
            .iter()
            .filter(|track| track.in_range())
            .map(|track| {
                (
                    Track {
                        position: sensor.to_plan(track.x, track.y),
                        id: (track.id & 0x3fff_ffff) | ids,
                        height: track.height_bounds(),
                    },
                    seen,
                )
            })
            .collect::<Vec<_>>();
        merge(&mut tracks, incoming);
    }
    tracks
}

#[cfg(any(feature = "server", test))]
fn merge<T: Copy + Ord>(tracks: &mut Vec<(Track, T)>, incoming: Vec<(Track, T)>) {
    let mut pairs = Vec::new();
    for (i, (a, _)) in tracks.iter().enumerate() {
        let [ax, ay] = a.position;
        for (j, (b, _)) in incoming.iter().enumerate() {
            let [bx, by] = b.position;
            let distance = (ax - bx).powi(2) + (ay - by).powi(2);
            if distance <= 0.75 * 0.75 {
                pairs.push((distance, i, j));
            }
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut matched_first = vec![false; tracks.len()];
    let mut matched_incoming = vec![false; incoming.len()];
    for (_, i, j) in pairs {
        if matched_first[i] || matched_incoming[j] {
            continue;
        }
        matched_first[i] = true;
        matched_incoming[j] = true;
        let (track, seen) = &mut tracks[i];
        let (other, other_seen) = &incoming[j];
        *seen = (*seen).max(*other_seen);
        let a = track.position;
        let b = other.position;
        track.position = [a[0].midpoint(b[0]), a[1].midpoint(b[1])];
        if let Some([min, max]) = other.height {
            track.height = Some(track.height.map_or([min, max], |[low, high]| [low.min(min), high.max(max)]));
        }
    }
    for (track, matched) in incoming.into_iter().zip(matched_incoming) {
        if !matched {
            tracks.push(track);
        }
    }
}

#[cfg(all(test, feature = "client"))]
pub fn fuse(frames: [&[RadarTrack]; 3]) -> Vec<Track> {
    fuse_timed(frames.map(|tracks| (tracks, ()))).into_iter().map(|(track, ())| track).collect()
}
