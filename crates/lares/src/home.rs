use crate::render::{
    DOOR_HEIGHT, EXTERIOR_WALL_THICKNESS, WALL_HEIGHT, WINDOW_HEAD, WINDOW_SILL, geometry::motion::Inputs,
    light::photometry::warm_white,
};
use isthmus::{
    ShaderData,
    glam::{Vec2, Vec3, vec2},
};
use std::sync::Arc;

#[derive(Clone, Copy, Default, PartialEq, Eq, ShaderData)]
#[repr(u32)]
pub enum Material {
    #[default]
    Wood,
    Carpet,
    Tile,
    Satin,
    Stone,
    Ceramic,
    Metal,
    Paint,
    Floorboards,
    Knit,
    Maple,
    MapleHorizontal,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, ShaderData)]
#[repr(u32)]
pub enum Kind {
    #[default]
    Box,
    Bed,
    Bedcover,
    BedPillow,
    Headboard,
    Dresser,
    Nightstand,
    Vanity,
    Wardrobe,
    TowerFan,
    Sofa,
    SofaCushion,
    Pillow,
    Table,
    Counter,
    DrawerUnit,
    KnifeBlock,
    AirFryer,
    KitchenSink,
    Kettle,
    Door,
    EntryDoor,
    Microwave,
    Blind,
    Cupboard,
    Fridge,
    Oven,
    Sink,
    Toilet,
    ToiletTank,
    ToiletPedestal,
    Bath,
    Shower,
    GlassPane,
    Radiator,
    Boiler,
    Chair,
    ChairBack,
    ChairArm,
    ChairFoot,
    Plant,
    Ottoman,
    Rug,
    Workstation,
    DeskMonitor,
    DiningChair,
    DiningChairBack,
    ShoeStorage,
    DisplayShelf,
    Palm,
    DeskSillPlant,
    KitchenPlant,
    DresserPlant,
    DresserSucculent,
    SillGrass,
    Alocasia,
    SideTable,
    Blossom,
    Window,
    SillArrangement,
    DiningBouquet,
    Downlight,
    Lamp,
}

/// 2700 K Planckian white, linear sRGB normalized to photometric Y=1.
pub const DEFAULT_LIGHT_COLOR: Vec3 = Vec3::new(1.929_37, 0.805_206_9, 0.192_963_1);

/// One representation for architecture and procedural furniture.
#[derive(Clone, Copy)]
pub struct Object {
    pub pos: Vec3,
    pub size: Vec3,
    /// Precomputed sine and cosine around z.
    pub rotation: Vec2,
    pub kind: Kind,
    pub material: Material,
    /// Preview light output; zero for objects that do not emit light.
    pub emission: f32,
    /// Linear RGB source colour, separate from the fixture's material.
    pub emission_color: Vec3,
}

impl Object {
    /// An unrotated, non-emissive object centred at `pos`.
    pub const fn new(kind: Kind, pos: Vec3, size: Vec3, material: Material) -> Self {
        Self { pos, size, rotation: Vec2::Y, kind, material, emission: 0.0, emission_color: DEFAULT_LIGHT_COLOR }
    }

    /// Ceiling downlights and table lamps, bound to Home Assistant entities.
    pub const fn is_light(self) -> bool {
        matches!(self.kind, Kind::Downlight | Kind::Lamp)
    }
}

#[derive(Clone, Copy)]
pub struct Opening {
    pub pos: Vec3,
    pub size: Vec3,
}

#[derive(Clone, Copy)]
pub(crate) struct Door {
    pub position: Vec2,
    pub axis: Vec2,
    pub width: f32,
}

bitflags::bitflags! {
    #[derive(Clone, Copy)]
    pub struct Walls: u32 { const LEFT=1; const TOP=2; const RIGHT=4; const BOTTOM=8; }
}

/// A fixture and its Home Assistant entity; fixtures sharing an ID are controlled together.
pub struct Light {
    pub entity_id: &'static str,
    pub fixture: Object,
}

pub struct Room {
    pub position: Vec2,
    pub outline: Vec<Vec2>,
    pub walls: Walls,
    pub floor: Material,
    pub furniture: Vec<Object>,
    pub openings: Vec<Opening>,
    pub(crate) doors: Vec<Door>,
    pub lights: Vec<Light>,
    pub motions: Vec<Motion>,
}

/// Tells a moving object whether to be at its destination; see `Room::moves`.
pub type Trigger = Arc<dyn Fn(&Inputs) -> bool + Send + Sync>;

/// A piece of furniture that slides to a second pose whenever a condition holds; see `Room::moves`.
pub struct Motion {
    pub(crate) furniture: usize,
    /// A name for the object, for code that moves it directly.
    pub entity_id: &'static str,
    /// Where it ends up, relative to where it is authored, in room axes.
    pub offset: Vec3,
    /// The rotation it ends up with, in degrees.
    pub rotation: f32,
    /// Decides, every frame, whether the object should be at its destination.
    pub trigger: Trigger,
    /// Seconds the trigger must hold before the object moves.
    pub delay: f32,
    /// Seconds the slide takes.
    pub duration: f32,
}

impl Room {
    pub fn new(position: Vec2, size: Vec2, floor: Material) -> Self {
        let h = size * 0.5;
        Self {
            position,
            outline: vec![vec2(-h.x, -h.y), vec2(h.x, -h.y), h, vec2(-h.x, h.y)],
            floor,
            walls: Walls::all(),
            furniture: vec![],
            openings: vec![],
            doors: vec![],
            lights: vec![],
            motions: vec![],
        }
    }

    /// Makes the furniture just placed slide by `offset` and turn to `rotation` degrees while `trigger` holds,
    /// and slide back when it stops. The trigger sees whatever `Inputs` offers, so it need not involve people:
    ///
    /// ```ignore
    /// .furniture(Kind::Chair, (1.83, -0.43, 0.0), (0.72, 0.72, 1.3), 115.0)
    /// .moves("desk_chair", (0.40, 0.0, 0.0), -90.0, |at| at.occupied(0.45))
    /// .after(1.5)
    /// ```
    pub fn moves(
        mut self,
        entity_id: &'static str,
        offset: impl Into<Vec3>,
        rotation: f32,
        trigger: impl Fn(&Inputs) -> bool + Send + Sync + 'static,
    ) -> Self {
        let offset = offset.into();
        let furniture = self.furniture.len().checked_sub(1).expect("moves follows a piece of furniture");
        self.motions.push(Motion {
            furniture,
            entity_id,
            offset,
            rotation,
            trigger: Arc::new(trigger),
            delay: 0.0,
            duration: 1.2,
        });
        self
    }

    /// Holds the last `moves` back until its trigger has held for `seconds`, so a passer-by does not set it off.
    pub fn after(mut self, seconds: f32) -> Self {
        self.motions.last_mut().expect("after follows moves").delay = seconds;
        self
    }

    /// Sets how long the last `moves` takes to slide, in seconds.
    pub fn over(mut self, seconds: f32) -> Self {
        self.motions.last_mut().expect("over follows moves").duration = seconds.max(0.01);
        self
    }

    pub const fn walls(mut self, walls: Walls) -> Self {
        self.walls = walls;
        self
    }

    /// Counterclockwise room-local outline, with horizontal/vertical edges.
    pub fn outline(mut self, vertices: &[(f32, f32)]) -> Self {
        self.outline = vertices.iter().copied().map(Vec2::from).collect();
        self
    }

    pub fn cut_wall(mut self, pos: Vec2, size: Vec2) -> Self {
        self.openings.push(Opening { pos: pos.extend(WALL_HEIGHT * 0.5), size: size.extend(WALL_HEIGHT * 2.0) });
        self
    }

    pub fn door(self, pos: Vec2, rotation: f32) -> Self {
        self.door_width(pos, rotation, 0.8)
    }

    pub fn window(self, pos: Vec2, rotation: f32) -> Self {
        self.window_width(pos, rotation, 1.2)
    }

    pub fn door_width(mut self, pos: Vec2, rotation: f32, width: f32) -> Self {
        self.doors.push(Door { position: pos, axis: Vec2::from_angle(rotation.to_radians()), width });
        self.opening(pos, rotation, width, 0.0, DOOR_HEIGHT)
    }

    pub fn window_width(self, pos: Vec2, rotation: f32, width: f32) -> Self {
        self.window_frame(pos, rotation, width, WINDOW_SILL, WINDOW_HEAD)
    }

    pub fn window_frame(self, pos: Vec2, rotation: f32, width: f32, sill: f32, head: f32) -> Self {
        self.opening(pos, rotation, width, sill, head).furniture(
            Kind::Window,
            pos.extend(sill),
            (width, EXTERIOR_WALL_THICKNESS, head - sill),
            rotation,
        )
    }

    fn opening(mut self, pos: Vec2, rotation: f32, width: f32, bottom: f32, top: f32) -> Self {
        let (sin, cos) = rotation.to_radians().sin_cos();
        let depth = EXTERIOR_WALL_THICKNESS * 2.0;
        self.openings.push(Opening {
            pos: pos.extend(f32::midpoint(bottom, top)),
            size: Vec3::new(cos.abs() * width + sin.abs() * depth, sin.abs() * width + cos.abs() * depth, top - bottom),
        });
        self
    }

    /// Room-local ceiling fixtures driven by one entity.
    pub fn downlights(self, entity_id: &'static str, positions: &[(f32, f32)]) -> Self {
        positions.iter().fold(self, |room, &(x, y)| {
            let pos = Vec3::new(x, y, WALL_HEIGHT - 0.032);
            room.light(entity_id, Object {
                emission_color: warm_white(4000.0),
                ..Object::new(Kind::Downlight, pos, Vec3::new(0.11, 0.11, 0.032), Material::Paint)
            })
        })
    }

    /// A table lamp resting on a surface at the supplied room-local height.
    pub fn lamp(self, entity_id: &'static str, position: impl Into<Vec3>) -> Self {
        self.light(entity_id, Object::new(Kind::Lamp, position.into(), Vec3::new(0.20, 0.20, 0.40), Material::Metal))
    }

    fn light(mut self, entity_id: &'static str, fixture: Object) -> Self {
        self.lights.push(Light { entity_id, fixture: Object { emission: 1.0, ..fixture } });
        self
    }

    pub fn furniture(self, kind: Kind, pos: impl Into<Vec3>, size: impl Into<Vec3>, rotation: f32) -> Self {
        self.furniture_material(kind, pos, size, rotation, Material::Wood)
    }

    pub fn furniture_material(
        mut self,
        kind: Kind,
        pos: impl Into<Vec3>,
        size: impl Into<Vec3>,
        rotation: f32,
        material: Material,
    ) -> Self {
        let (sin, cos) = rotation.to_radians().sin_cos();
        self.furniture
            .push(Object { rotation: vec2(sin, cos), ..Object::new(kind, pos.into(), size.into(), material) });
        self
    }
}

pub fn rooms() -> Vec<Room> {
    vec![
        hall(),
        lounge(),
        kitchen(),
        storage(vec2(-1.65, 2.5)),
        storage(vec2(-1.65, 1.4)),
        bedroom(),
        ensuite(),
        boiler_room(),
        spare_room(),
        bathroom(),
    ]
}

/// Shared wood floor; only the outer edges have walls.
fn hall() -> Room {
    Room::new(vec2(1.35, 0.5), vec2(4.5, 1.1), Material::Floorboards)
        .walls(Walls::TOP)
        .downlights("light.hall_downlights", &[(-1.675, 0.0), (0.0, 0.0), (1.675, 0.0), (-1.7, 1.55)])
        .outline(&[(-2.25, -0.55), (2.25, -0.55), (2.25, 0.55), (-1.15, 0.55), (-1.15, 2.55), (-2.25, 2.55)])
        .opening(vec2(-1.7, 2.55), 0.0, 0.8, 0.0, DOOR_HEIGHT)
        .furniture(Kind::EntryDoor, (-1.7, 2.55, 0.0), (0.79, 0.045, 2.04), 0.0)
        .furniture(Kind::Radiator, (-0.425, 0.45, 0.0), (1.2, 0.1, 0.6), 0.0)
        .furniture(Kind::ShoeStorage, (-1.30, 1.47, 0.0), (0.96, 0.17, 0.90), 90.0)
        .furniture(Kind::Alocasia, (-1.35, 1.70, 0.902), (0.58, 0.58, 0.82), 0.0)
}

fn lounge() -> Room {
    let dining_chair = (0.44, 0.49, 0.94);
    Room::new(vec2(-2.75, -1.4), vec2(6.1, 2.7), Material::Floorboards)
        .walls(Walls::LEFT | Walls::BOTTOM)
        .downlights("light.lounge_left_downlights", &[(0.70, -0.65), (2.10, -0.65), (0.70, 0.65), (2.10, 0.65)])
        .downlights("light.lounge_right_downlights", &[(-2.10, -0.65), (-0.70, -0.65), (-2.10, 0.65), (-0.70, 0.65)])
        .cut_wall(vec2(-2.2, 1.35), vec2(1.6, 0.3))
        .cut_wall(vec2(-0.15, 1.8), vec2(0.2, 1.0))
        .outline(&[
            (-3.05, -1.35), (3.05, -1.35), (3.05, 1.35), (1.85, 1.35),
            (1.85, 2.25), (-0.15, 2.25), (-0.15, 1.35), (-3.05, 1.35),
        ])
        .window_width(vec2(-1.15, -1.35), 0.0, 1.4)
        .window_width(vec2(1.75, -1.35), 0.0, 0.70)
        .furniture(Kind::Radiator, (-1.15, -1.25, 0.0), (1.4, 0.1, 0.6), 0.0)
        .furniture(Kind::SillArrangement, (-1.40, -1.33, 0.945), (0.24, 0.20, 0.64), 0.0)
        .furniture(Kind::Sofa, (-2.525, 0.20, 0.0), (2.28, 0.95, 0.83), -90.0)
        .furniture_material(Kind::Pillow, (-2.54, -0.24, 0.46), (0.39, 0.25, 0.39), -98.0, Material::Satin)
        .furniture_material(Kind::Pillow, (-2.54, 0.65, 0.46), (0.40, 0.26, 0.39), -78.0, Material::Knit)
        .furniture(Kind::Ottoman, (-1.65, -0.24, 0.02), (0.78, 0.70, 0.43), -90.0)
        .furniture(Kind::Rug, (-1.50, 0.17, 0.0), (1.65, 2.94, 0.012), 0.0)
        .furniture(Kind::Plant, (-2.60, -1.075, 0.0), (0.90, 0.90, 1.9), 0.0)
        .furniture(Kind::SideTable, (-1.63, -0.98, 0.02), (0.54, 0.54, 0.55), 0.0)
        .lamp("light.lounge_table_lamp", (-1.73, -1.065, 0.57))
        .furniture(Kind::Blossom, (-2.65, 1.50, 0.0), (0.72, 0.60, 1.30), 0.0)
        .furniture(Kind::Table, (0.35, -0.70, 0.0), (1.2, 0.8, 0.75), 90.0)
        .furniture(Kind::DiningBouquet, (0.37, -0.70, 0.75), (0.45, 0.45, 0.46), 0.0)
        .furniture(Kind::DiningChair, (-0.16, -0.98, 0.0), dining_chair, -90.0)
        .furniture(Kind::DiningChair, (-0.16, -0.39, 0.0), dining_chair, -90.0)
        .furniture(Kind::DiningChair, (0.86, -0.98, 0.0), dining_chair, 90.0)
        .furniture(Kind::DiningChair, (0.86, -0.39, 0.0), dining_chair, 90.0)
        // The lower return sits under the drawer desk and runs along the window wall.
        .furniture(Kind::Table, (2.19, -1.04, 0.59), (1.16, 0.44, 0.045), 0.0)
        .furniture(Kind::Table, (2.57, -1.04, 0.0), (0.39, 0.42, 0.59), 0.0)
        .furniture(Kind::Table, (1.65, -1.04, 0.0), (0.045, 0.42, 0.59), 0.0)
        .furniture(Kind::Workstation, (2.65, -0.46, 0.65), (1.42, 0.66, 0.11), 90.0)
        .furniture(Kind::DeskMonitor, (2.90, -0.36, 0.80), (0.92, 0.036, 0.48), 90.0)
        .furniture(Kind::DeskMonitor, (2.79, -0.93, 0.77), (0.25, 0.032, 0.16), 127.0)
        .furniture(Kind::Table, (2.39, 0.14, 0.0), (0.055, 0.055, 0.65), 0.0)
        .furniture(Kind::Table, (2.89, 0.14, 0.0), (0.055, 0.055, 0.65), 0.0)
        .furniture(Kind::Palm, (2.61, 0.83, 0.0), (1.30, 1.30, 1.15), 0.0)
        .furniture(Kind::DeskSillPlant, (1.78, -1.33, 0.945), (0.24, 0.24, 0.42), 0.0)
        // Pulled up to the desk, square on, while someone sits there.
        .furniture(Kind::Chair, (2.18, -0.37, 0.0), (0.62, 0.66, 1.30), -86.0)
        .moves("desk_chair", (0.08, 0.0, 0.0), -90.0, |at| at.occupied(0.45))
        .after(1.5)

        // Display wall on the storage side of the kitchen/hall junction.
        .furniture(Kind::DisplayShelf, (0.85, 2.04, 0.0), (0.64, 0.32, 1.90), 0.0)
}

fn kitchen() -> Room {
    let fridge_y = -0.32;
    let fridge_width = 0.65;
    let back_edge = 1.50;
    // The worktop tucks under the fridge's rounded edge to close the joint.
    let right_start = fridge_y + fridge_width * 0.5 - 0.02;
    let right_center = f32::midpoint(right_start, back_edge);
    let right_length = back_edge - right_start;
    let upper_center = f32::midpoint(right_start, 1.25);
    let upper_length = 1.25 - right_start;
    let left_center = f32::midpoint(-1.25, back_edge);
    let left_worktop = (back_edge + 1.25, 0.55, 0.9);
    let right_upper = (upper_length, 0.30, 0.72);
    Room::new(vec2(-4.2, 1.5), vec2(3.2, 3.1), Material::Floorboards)
        .walls(Walls::LEFT | Walls::RIGHT | Walls::TOP)
        .downlights("light.kitchen_downlights", &[(-0.5, 0.0), (0.7, 0.0)])
        .cut_wall(vec2(1.35, -1.10), vec2(0.42, 1.02))
        .outline(&[(-1.6, -1.55), (1.3, -1.55), (1.3, -0.65), (1.8, -0.65), (1.8, 1.55), (-1.6, 1.55)])
        .window_frame(vec2(0.3, 1.55), 180.0, 1.4, 1.02, WINDOW_HEAD)
        .furniture_material(Kind::Counter, (-1.275, left_center, 0.0), left_worktop, -90.0, Material::Stone)
        .furniture_material(Kind::Counter, (1.475, right_center, 0.0), (right_length, 0.55, 0.9), 90.0, Material::Stone)
        .furniture_material(Kind::KitchenSink, (0.1, 1.225, 0.0), (2.2, 0.55, 0.9), 0.0, Material::Stone)
        .furniture(Kind::KnifeBlock, (1.46, 0.13, 0.905), (0.18, 0.15, 0.34), 90.0)
        // The three upper runs join at the back corners above the worktops.
        .furniture_material(Kind::Cupboard, (-1.425, 0.0, 1.45), (2.50, 0.30, 0.72), -90.0, Material::Maple)
        .furniture_material(Kind::Cupboard, (0.10, 1.39, 1.45), (3.35, 0.30, 0.72), 0.0, Material::Maple)
        .furniture_material(Kind::Cupboard, (1.625, upper_center, 1.45), right_upper, 90.0, Material::Maple)
        .furniture_material(Kind::Fridge, (1.475, fridge_y, 0.0), (fridge_width, 0.55, 2.32), 90.0, Material::Maple)
        .furniture(Kind::Oven, (-1.275, 0.125, 0.90), (0.52, 0.47, 0.028), -90.0)
        .furniture(Kind::Kettle, (1.47, 0.46, 0.905), (0.20, 0.25, 0.26), 90.0)
        .furniture(Kind::Microwave, (1.39, 1.13, 0.905), (0.48, 0.36, 0.30), 45.0)
        .furniture(Kind::KitchenPlant, (0.61, 1.12, 0.90), (0.29, 0.29, 0.48), 0.0)
        .furniture(Kind::AirFryer, (-1.27, -0.75, 0.905), (0.415, 0.27, 0.325), -90.0)
}

fn storage(pos: Vec2) -> Room {
    Room::new(pos, vec2(1.5, 1.1), Material::Floorboards).door(vec2(0.75, 0.0), -90.0)
}

fn bedroom() -> Room {
    Room::new(vec2(3.85, -0.95), vec2(3.9, 3.6), Material::Carpet)
        .downlights("light.bedroom_downlights", &[(-0.95, -0.95), (0.95, -0.95), (-0.95, 0.15), (0.95, 0.15)])
        .outline(&[(-1.95, -1.8), (1.95, -1.8), (1.95, 1.8), (-0.25, 1.8), (-0.25, 0.9), (-1.95, 0.9)])
        .door(vec2(-0.25, 1.35), -90.0)
        .window(vec2(0.0, -1.8), 0.0)
        .furniture(Kind::Bed, (0.8, -0.45, 0.0), (1.4, 2.1, 0.66), 90.0)
        .furniture(Kind::Headboard, (1.84, -0.45, 0.15), (1.44, 0.11, 1.11), 90.0)
        .furniture(Kind::Nightstand, (1.625, -1.45, 0.0), (0.4, 0.55, 0.5), 90.0)
        .furniture_material(Kind::Wardrobe, (1.225, 1.45, 0.0), (1.35, 0.6, 2.0), 0.0, Material::Maple)
        .furniture(Kind::Dresser, (-1.69, 0.08, 0.0), (1.54, 0.48, 0.8), -90.0)
        .furniture(Kind::Radiator, (0.0, -1.7, 0.0), (1.4, 0.1, 0.6), 0.0)
        .furniture(Kind::DresserPlant, (-1.64, 0.42, 0.80), (0.30, 0.30, 0.36), 0.0)
        .furniture(Kind::DresserSucculent, (-1.64, -0.35, 0.80), (0.23, 0.23, 0.29), 0.0)
        .furniture_material(Kind::Blossom, (1.625, -1.45, 0.50), (0.34, 0.34, 0.40), 0.0, Material::Ceramic)
        .furniture(Kind::TowerFan, (1.60, 0.68, 0.0), (0.18, 0.18, 0.98), 90.0)
}

fn ensuite() -> Room {
    Room::new(vec2(1.1, -1.4), vec2(1.6, 2.7), Material::Tile)
        .outline(&[(-0.8, -1.35), (0.8, -1.35), (0.8, 0.35), (0.0, 0.35), (0.0, 1.35), (-0.8, 1.35)])
        .downlights("light.ensuite_downlight", &[(0.0, -0.4)])
        .downlights("light.ensuite_shower_downlight", &[(-0.4, 0.7)])
        .door(vec2(0.8, -0.85), 90.0)
        .window_width(vec2(0.0, -1.35), 0.0, 0.8)
        .furniture(Kind::Shower, (-0.4, 0.65, 0.0), (0.7, 1.3, 2.0), 0.0)
        .furniture(Kind::Toilet, (-0.425, -0.9, 0.0), (0.40, 0.65, 0.80), -90.0)
        .furniture(Kind::Sink, (0.35, 0.075, 0.0), (0.45, 0.45, 0.85), 0.0)
        .furniture(Kind::GlassPane, (-0.4, 0.025, 0.08), (0.65, 0.006, 2.32), 0.0)
        .furniture(Kind::GlassPane, (-0.075, 0.65, 0.08), (0.006, 1.24, 2.32), 0.0)
        .furniture(Kind::SillGrass, (-0.22, -1.35, 1.0), (0.22, 0.22, 0.29), 0.0)
}

fn boiler_room() -> Room {
    Room::new(vec2(1.5, -0.55), vec2(0.8, 1.0), Material::Floorboards).door_width(vec2(0.0, 0.5), 180.0, 0.6).furniture(
        Kind::Boiler,
        (0.0, -0.1, 0.0),
        (0.6, 0.6, 1.6),
        180.0,
    )
}

fn spare_room() -> Room {
    Room::new(vec2(4.2, 1.95), vec2(3.2, 2.2), Material::Carpet)
        .downlights("light.office_downlights", &[(-0.725, -0.1), (0.725, -0.1)])
        .outline(&[(-1.6, -0.9), (-0.6, -0.9), (-0.6, -1.1), (1.6, -1.1), (1.6, 1.1), (-1.6, 1.1)])
        .door(vec2(-1.1, -0.9), 180.0)
        .window(vec2(1.6, 0.0), -90.0)
        .furniture_material(Kind::Cupboard, (0.0, 0.75, 0.0), (3.1, 0.6, 2.0), 0.0, Material::Maple)
        .furniture(Kind::Radiator, (1.5, 0.0, 0.0), (0.75, 0.1, 0.6), 90.0)
}

fn bathroom() -> Room {
    Room::new(vec2(1.4, 2.05), vec2(2.4, 2.0), Material::Tile)
        .downlights("light.bathroom_downlight", &[(0.0, 0.0)])
        .downlights("light.bathroom_shower_downlight", &[(0.85, 0.55)])
        .door(vec2(0.7, -1.0), 180.0)
        .furniture(Kind::Shower, (0.85, 0.525, 0.0), (0.6, 0.85, 2.0), 0.0)
        // The bath ends at the face of the wall nib, 24 cm out from the end wall.
        .furniture(Kind::Bath, (-0.75, -0.095, 0.0), (0.8, 1.71, 0.55), 0.0)
        .furniture(Kind::Toilet, (0.075, 0.625, 0.0), (0.40, 0.65, 0.80), 0.0)
        .furniture(Kind::Sink, (0.0, -0.725, 0.0), (0.45, 0.45, 0.85), -180.0)
        .furniture(Kind::Vanity, (0.0, -0.725, 0.0), (0.49, 0.46, 0.65), -180.0)
        .furniture(Kind::Radiator, (1.1, -0.375, 0.0), (0.7, 0.1, 0.6), 90.0)
        .furniture(Kind::GlassPane, (0.85, 0.12, 0.08), (0.55, 0.006, 2.32), 0.0)
        .furniture(Kind::GlassPane, (0.575, 0.525, 0.08), (0.006, 0.80, 2.32), 0.0)
        // The wall at the end of the bath.
        .furniture_material(Kind::Box, (-0.775, 0.88, 0.0), (0.85, 0.24, 2.4), 0.0, Material::Paint)
}
