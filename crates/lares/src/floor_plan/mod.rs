//! Authored room footprints, shared by the headless controller and the rendered floor plan.
use crate::protocol::tracks::Sensor;
use glam::{Vec2, Vec3, vec2, vec3};

#[cfg(feature = "client")]
pub mod model;

/// The bed's centre and footprint in the bedroom, as it lies along the room's x axis.
pub const BED: (Vec2, Vec2) = (vec2(0.8, -0.45), vec2(2.1, 1.4));

/// The modelled mounting point and aim, in the room's authored coordinates.
pub struct RadarMount {
    pub room: RoomId,
    pub position: Vec3,
    aim: Vec2,
}

impl RadarMount {
    pub fn forward(&self) -> Vec2 {
        ((self.aim - self.position.truncate()) * vec2(1.0, -1.0)).normalize()
    }

    #[cfg(feature = "server")]
    pub fn center(&self) -> Vec2 {
        world(self.room.footprint().0 + self.position.truncate(), RoomId::plan_origin())
    }
}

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
    #[cfg(feature = "server")]
    pub fn at(point: Vec2) -> Option<Self> {
        Self::ALL.iter().copied().find(|room| {
            let (position, outline) = room.footprint();
            contains(outline, point - position)
        })
    }

    /// Crossing between the radar-covered rooms, using authored coordinates.
    #[cfg(feature = "server")]
    pub(crate) fn opening(from: Vec2, to: Vec2) -> Option<Self> {
        let (room, axis, boundary, span) = match (Self::at(from)?, Self::at(to)?) {
            (Self::Hall, Self::Bedroom) | (Self::Bedroom, Self::Hall) => (Self::Bedroom, 0, 3.60, [0.10, 0.72]),
            (Self::Hall, Self::Lounge) | (Self::Lounge, Self::Hall) => (Self::Hall, 1, -0.05, [-0.78, 0.18]),
            (Self::Kitchen, Self::Lounge) | (Self::Lounge, Self::Kitchen) => (Self::Kitchen, 1, -0.05, [-5.10, -3.10]),
            _ => return None,
        };
        let progress = (boundary - from[axis]) / (to[axis] - from[axis]);
        ((0.0..=1.0).contains(&progress) && (span[0]..=span[1]).contains(&from.lerp(to, progress)[1 - axis]))
            .then_some(room)
    }

    #[cfg(any(feature = "server", test))]
    pub fn plan_origin() -> Vec2 {
        origin(Self::ALL.iter().flat_map(|room| {
            let (position, outline) = room.footprint();
            outline.iter().map(move |&corner| position + corner)
        }))
    }
}

pub fn origin(points: impl Iterator<Item = Vec2>) -> Vec2 {
    let (min, max) = points.map(|p| (p, p)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).unwrap_or_default();
    min.midpoint(max)
}

/// Converts authored coordinates to plan coordinates centred on the house.
pub fn world(point: Vec2, origin: Vec2) -> Vec2 {
    (point - origin) * vec2(1.0, -1.0)
}

pub fn contains(outline: &[Vec2], point: Vec2) -> bool {
    // The room's edges are axis-aligned. Half-open boundaries assign a shared edge to only one room.
    let next = outline.iter().cycle().skip(1);
    outline.iter().zip(next).filter(|(a, b)| (a.y > point.y) != (b.y > point.y) && a.x > point.x).count() % 2 != 0
}
