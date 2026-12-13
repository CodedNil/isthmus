//! Authored room footprints, shared by the headless controller and the rendered floor plan.
use crate::protocol::LightGroup;
#[cfg(feature = "client")]
use crate::protocol::tracks::Sensor;
use glam::{Vec2, vec2};
#[cfg(feature = "client")]
use glam::{Vec3, vec3};

#[cfg(feature = "client")]
pub mod model;

/// The bed's centre and footprint in the bedroom, as it lies along the room's x axis.
pub const BED: (Vec2, Vec2) = (vec2(0.8, -0.45), vec2(2.1, 1.4));

// Shared plan-space footprints, in room-local coordinates.
pub const DESK: (Vec2, Vec2) = (vec2(2.65, -0.46), vec2(0.66, 1.42));
pub const SOFA: (Vec2, Vec2) = (vec2(-2.525, 0.20), vec2(0.95, 2.28));
pub const PASSAGES: [(Vec2, Vec2); 2] = [(vec2(-2.2, 1.35), vec2(1.6, 0.3)), (vec2(-0.15, 1.8), vec2(0.2, 1.0))];

/// The modelled mounting point and aim, in the room's authored coordinates.
#[cfg(feature = "client")]
pub struct RadarMount {
    pub room: RoomId,
    pub position: Vec3,
    aim: Vec2,
}

#[cfg(feature = "client")]
impl RadarMount {
    pub fn forward(&self) -> Vec2 {
        ((self.aim - self.position.truncate()) * vec2(1.0, -1.0)).normalize()
    }
}

#[cfg(feature = "client")]
impl Sensor {
    pub const fn mount(self) -> RadarMount {
        match self {
            Self::Kitchen => {
                RadarMount { room: RoomId::Kitchen, position: vec3(-1.33, -1.16, 2.32), aim: vec2(0.85, -1.66) }
            }
            Self::Lounge => {
                RadarMount { room: RoomId::Lounge, position: vec3(2.89, -1.19, 1.2725), aim: vec2(-0.1, 1.80) }
            }
            Self::Bedroom => {
                RadarMount { room: RoomId::Bedroom, position: vec3(1.84, 0.126, 2.0), aim: vec2(-0.25, 0.95) }
            }
        }
    }
}

// The declaration order is also the scene’s room-index order.
macro_rules! plan {
    ($($room:ident: $position:expr, [$($corner:expr),+ $(,)?];)+) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum RoomId { $($room),+ }

        impl RoomId {
            pub const ALL: &'static [Self] = &[$(Self::$room),+];

            /// The room's position, and its counterclockwise outline of axis-aligned edges around it.
            pub const fn footprint(self) -> (Vec2, &'static [Vec2]) {
                match self {
                    $(Self::$room => (vec2($position.0, $position.1), &const { [$(vec2($corner.0, $corner.1)),+] })),+
                }
            }
        }
    };
}

plan! {
    Hall: (1.35, 0.5), [(-2.25, -0.55), (2.25, -0.55), (2.25, 0.55), (-1.15, 0.55), (-1.15, 2.55), (-2.25, 2.55)];
    Lounge: (-2.75, -1.4), [
        (-3.05, -1.35), (3.05, -1.35), (3.05, 1.35), (1.85, 1.35),
        (1.85, 2.25), (-0.15, 2.25), (-0.15, 1.35), (-3.05, 1.35),
    ];
    Kitchen: (-4.2, 1.5), [(-1.6, -1.55), (1.3, -1.55), (1.3, -0.65), (1.8, -0.65), (1.8, 1.55), (-1.6, 1.55)];
    EntranceStorage: (-1.65, 2.5), [(-0.75, -0.55), (0.75, -0.55), (0.75, 0.55), (-0.75, 0.55)];
    Storage: (-1.65, 1.4), [(-0.75, -0.55), (0.75, -0.55), (0.75, 0.55), (-0.75, 0.55)];
    Bedroom: (3.85, -0.95), [(-1.95, -1.8), (1.95, -1.8), (1.95, 1.8), (-0.25, 1.8), (-0.25, 0.9), (-1.95, 0.9)];
    Ensuite: (1.1, -1.4), [(-0.8, -1.35), (0.8, -1.35), (0.8, 0.35), (0.0, 0.35), (0.0, 1.35), (-0.8, 1.35)];
    Boiler: (1.5, -0.55), [(-0.4, -0.5), (0.4, -0.5), (0.4, 0.5), (-0.4, 0.5)];
    Spare: (4.2, 1.95), [(-1.6, -0.9), (-0.6, -0.9), (-0.6, -1.1), (1.6, -1.1), (1.6, 1.1), (-1.6, 1.1)];
    Bathroom: (1.4, 2.05), [(-1.2, -1.0), (1.2, -1.0), (1.2, 1.0), (-1.2, 1.0)];
}

impl RoomId {
    pub const fn doorway(self) -> Option<(Vec2, f32)> {
        Some(match self {
            Self::Hall => (vec2(-1.7, 2.55), 0.8),
            Self::Bedroom => (vec2(-0.25, 1.35), 0.8),
            Self::Ensuite => (vec2(0.8, -0.85), 0.8),
            Self::Storage | Self::EntranceStorage => (vec2(0.75, 0.), 0.8),
            Self::Boiler => (vec2(0., 0.5), 0.6),
            Self::Spare => (vec2(-1.1, -0.9), 0.8),
            Self::Bathroom => (vec2(0.7, -1.), 0.8),
            Self::Kitchen | Self::Lounge => return None,
        })
    }

    #[cfg(feature = "server")]
    pub fn surroundings(point: Vec2, neighbor: Vec2) -> f32 {
        let Some(room) = Self::at(point) else { return 0. };
        let inside = |p: Vec2, (center, size): (Vec2, Vec2)| (p - center).abs().cmple(size * 0.5).all();
        if Self::at(neighbor) == Some(room) {
            let local = neighbor - room.footprint().0;
            let occupied = match room {
                Self::Bedroom => inside(local, BED),
                Self::Lounge => inside(local, SOFA) || inside(local, DESK),
                _ => false,
            };
            return if occupied { 0.5 } else { 1. };
        }
        let mid = point.midpoint(neighbor);
        let open = Self::ALL
            .iter()
            .any(|r| r.doorway().is_some_and(|(center, width)| mid.distance(r.footprint().0 + center) < width * 0.5))
            || PASSAGES.iter().any(|&passage| inside(mid - Self::Lounge.footprint().0, passage));
        if open { 0.75 } else { 0. }
    }

    #[cfg(feature = "server")]
    pub fn at(point: Vec2) -> Option<Self> {
        Self::ALL.iter().copied().find(|room| {
            let (position, outline) = room.footprint();
            contains(outline, point - position)
        })
    }

    #[cfg(any(feature = "server", test))]
    pub fn plan_origin() -> Vec2 {
        origin(Self::ALL.iter().flat_map(|room| {
            let (position, outline) = room.footprint();
            outline.iter().map(move |&corner| position + corner)
        }))
    }
}

type Fixtures = (LightGroup, &'static [(f32, f32)]);

impl RoomId {
    /// The renderer and the presence controller share the same groups and fixture positions.
    pub const fn lights(self) -> &'static [Fixtures] {
        match self {
            Self::Hall => &[(LightGroup::Hall, &[(-1.675, 0.0), (0.0, 0.0), (1.675, 0.0), (-1.7, 1.55)])],
            Self::Kitchen => &[(LightGroup::Kitchen, &[(-0.5, 0.0), (0.7, 0.0)])],
            Self::Lounge => &[
                (LightGroup::LoungeLeft, &[(0.70, -0.65), (2.10, -0.65), (0.70, 0.65), (2.10, 0.65)]),
                (LightGroup::LoungeRight, &[(-2.10, -0.65), (-0.70, -0.65), (-2.10, 0.65), (-0.70, 0.65)]),
            ],
            Self::Bedroom => &[(LightGroup::Bedroom, &[(-0.95, -0.95), (0.95, -0.95), (-0.95, 0.15), (0.95, 0.15)])],
            Self::Spare => &[(LightGroup::Spare, &[(-0.725, -0.1), (0.725, -0.1)])],
            _ => &[],
        }
    }
}

pub fn origin(points: impl Iterator<Item = Vec2>) -> Vec2 {
    let (min, max) = points.map(|p| (p, p)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).unwrap_or_default();
    min.midpoint(max)
}

/// Converts authored coordinates to plan coordinates centred on the house.
#[cfg(feature = "client")]
pub fn world(point: Vec2, origin: Vec2) -> Vec2 {
    (point - origin) * vec2(1.0, -1.0)
}

pub fn contains(outline: &[Vec2], point: Vec2) -> bool {
    // The room's edges are axis-aligned. Half-open boundaries assign a shared edge to only one room.
    let next = outline.iter().cycle().skip(1);
    outline.iter().zip(next).filter(|(a, b)| (a.y > point.y) != (b.y > point.y) && a.x > point.x).count() % 2 != 0
}
