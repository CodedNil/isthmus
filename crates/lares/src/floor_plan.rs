//! Authored room footprints, shared by the headless controller and the rendered floor plan.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RoomId {
    Hall,
    Lounge,
    Kitchen,
    EntranceStorage,
    Storage,
    Bedroom,
    Ensuite,
    Boiler,
    Spare,
    Bathroom,
}

pub(crate) const BED_POSITION: (f32, f32, f32) = (0.8, -0.45, 0.0);
pub(crate) const BED_SIZE: (f32, f32, f32) = (1.4, 2.1, 0.66);
pub(crate) const BED_YAW: f32 = 90.0;

pub(crate) struct Footprint {
    pub(crate) position: [f32; 2],
    pub(crate) outline: &'static [[f32; 2]],
}

impl RoomId {
    pub(crate) const ALL: [Self; 10] = [
        Self::Hall,
        Self::Lounge,
        Self::Kitchen,
        Self::EntranceStorage,
        Self::Storage,
        Self::Bedroom,
        Self::Ensuite,
        Self::Boiler,
        Self::Spare,
        Self::Bathroom,
    ];

    pub(crate) const fn footprint(self) -> Footprint {
        let (position, outline): (_, &[[f32; 2]]) = match self {
            Self::Hall => {
                ([1.35, 0.5], &[[-2.25, -0.55], [2.25, -0.55], [2.25, 0.55], [-1.15, 0.55], [-1.15, 2.55], [
                    -2.25, 2.55,
                ]])
            }
            Self::Lounge => ([-2.75, -1.4], &[
                [-3.05, -1.35],
                [3.05, -1.35],
                [3.05, 1.35],
                [1.85, 1.35],
                [1.85, 2.25],
                [-0.15, 2.25],
                [-0.15, 1.35],
                [-3.05, 1.35],
            ]),
            Self::Kitchen => {
                ([-4.2, 1.5], &[[-1.6, -1.55], [1.3, -1.55], [1.3, -0.65], [1.8, -0.65], [1.8, 1.55], [-1.6, 1.55]])
            }
            Self::EntranceStorage => ([-1.65, 2.5], &const { rectangle([1.5, 1.1]) }),
            Self::Storage => ([-1.65, 1.4], &const { rectangle([1.5, 1.1]) }),
            Self::Bedroom => {
                ([3.85, -0.95], &[[-1.95, -1.8], [1.95, -1.8], [1.95, 1.8], [-0.25, 1.8], [-0.25, 0.9], [-1.95, 0.9]])
            }
            Self::Ensuite => {
                ([1.1, -1.4], &[[-0.8, -1.35], [0.8, -1.35], [0.8, 0.35], [0.0, 0.35], [0.0, 1.35], [-0.8, 1.35]])
            }
            Self::Boiler => ([1.5, -0.55], &const { rectangle([0.8, 1.0]) }),
            Self::Spare => {
                ([4.2, 1.95], &[[-1.6, -0.9], [-0.6, -0.9], [-0.6, -1.1], [1.6, -1.1], [1.6, 1.1], [-1.6, 1.1]])
            }
            Self::Bathroom => ([1.4, 2.05], &const { rectangle([2.4, 2.0]) }),
        };
        Footprint { position, outline }
    }

    #[cfg(feature = "server")]
    pub(crate) fn at([x, y]: [f32; 2]) -> Option<Self> {
        Self::ALL.into_iter().find(|room| {
            let Footprint { position: [px, py], outline } = room.footprint();
            contains(outline.iter().copied(), [x - px, y - py])
        })
    }

    #[cfg(feature = "server")]
    pub(crate) fn bed_contains([x, y]: [f32; 2]) -> bool {
        let [rx, ry] = Self::Bedroom.footprint().position;
        // The bed is drawn with quarter-turn yaw, so its room-axis extents are swapped.
        debug_assert!((BED_YAW.abs() - 90.0).abs() < f32::EPSILON, "quarter-turn bed extents");
        (x - rx - BED_POSITION.0).abs() <= BED_SIZE.1 * 0.5 && (y - ry - BED_POSITION.1).abs() <= BED_SIZE.0 * 0.5
    }

    #[cfg(feature = "server")]
    pub(crate) fn plan_origin() -> [f32; 2] {
        origin(Self::ALL.into_iter().flat_map(|room| {
            let Footprint { position: [x, y], outline } = room.footprint();
            outline.iter().map(move |[dx, dy]| [x + dx, y + dy])
        }))
    }
}

pub(crate) const fn rectangle([width, height]: [f32; 2]) -> [[f32; 2]; 4] {
    let (x, y) = (width * 0.5, height * 0.5);
    [[-x, -y], [x, -y], [x, y], [-x, y]]
}

pub(crate) fn origin(points: impl Iterator<Item = [f32; 2]>) -> [f32; 2] {
    let (min, max) = points.fold(([f32::MAX; 2], [f32::MIN; 2]), |(min, max), [x, y]| {
        ([min[0].min(x), min[1].min(y)], [max[0].max(x), max[1].max(y)])
    });
    if min[0] <= max[0] { [min[0].midpoint(max[0]), min[1].midpoint(max[1])] } else { [0.0; 2] }
}

pub(crate) fn contains(points: impl Iterator<Item = [f32; 2]> + Clone, [x, y]: [f32; 2]) -> bool {
    // The room's edges are axis-aligned. Half-open boundaries assign a shared edge to only one room.
    let next = points.clone().cycle().skip(1);
    points.zip(next).filter(|&([ax, ay], [_, by])| (ay > y) != (by > y) && ax > x).count() % 2 != 0
}
