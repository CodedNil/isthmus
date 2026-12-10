//! Authored room footprints, shared by the headless controller and the rendered floor plan.
use glam::{Vec2, vec2};

#[cfg(feature = "client")]
pub mod model;

/// The bed's centre and footprint in the bedroom, as it lies along the room's x axis.
pub const BED: (Vec2, Vec2) = (vec2(0.8, -0.45), vec2(2.1, 1.4));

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

pub fn contains(outline: &[Vec2], point: Vec2) -> bool {
    // The room's edges are axis-aligned. Half-open boundaries assign a shared edge to only one room.
    let next = outline.iter().cycle().skip(1);
    outline.iter().zip(next).filter(|(a, b)| (a.y > point.y) != (b.y > point.y) && a.x > point.x).count() % 2 != 0
}
