use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Track {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    #[serde(default)]
    pub z: f32,
    pub minz: Option<f32>,
    pub maxz: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<[f32; 2]>,
}

impl Track {
    pub fn plan_position(&self) -> [f32; 2] {
        self.plan.unwrap_or_else(|| room_position(self.x, self.y))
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

/// Map the original radar coordinate system to the centred plan, in metres.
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
pub fn fuse(frames: [&[Track]; 3]) -> Vec<Track> {
    let mut tracks = Vec::new();
    for ((sensor, source), ids) in Sensor::ALL.into_iter().zip(frames).zip([0, 1 << 31, 1 << 30]) {
        let incoming = source
            .iter()
            .cloned()
            .map(|mut track| {
                track.plan = Some(sensor.to_plan(track.x, track.y));
                track.id = (track.id & 0x3fff_ffff) | ids;
                track
            })
            .collect::<Vec<_>>();
        merge(&mut tracks, incoming);
    }
    // Keep x and y in the original radar coordinate system for older clients.
    for track in &mut tracks {
        [track.x, track.y] = remap(track.plan_position(), KITCHEN_PLAN, KITCHEN_SAMPLES);
    }
    tracks
}

#[cfg(any(feature = "server", test))]
fn merge(tracks: &mut Vec<Track>, incoming: Vec<Track>) {
    let mut pairs = Vec::new();
    for (i, a) in tracks.iter().enumerate() {
        let [ax, ay] = a.plan_position();
        for (j, b) in incoming.iter().enumerate() {
            let [bx, by] = b.plan_position();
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
        let track = &mut tracks[i];
        let a = track.plan_position();
        let b = incoming[j].plan_position();
        track.plan = Some([a[0].midpoint(b[0]), a[1].midpoint(b[1])]);
        let primary = track.height_bounds();
        if let Some([min, max]) = incoming[j].height_bounds() {
            let [min, max] = primary.map_or([min, max], |[low, high]| [low.min(min), high.max(max)]);
            track.minz = Some(min);
            track.maxz = Some(max);
        }
    }
    for (track, matched) in incoming.into_iter().zip(matched_incoming) {
        if !matched {
            tracks.push(track);
        }
    }
}
