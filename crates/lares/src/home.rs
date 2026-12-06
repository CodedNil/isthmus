use crate::{
    net::tracks::Sensor,
    render::{
        DOOR_HEIGHT, EXTERIOR_WALL_THICKNESS, WALL_HEIGHT, WALL_THICKNESS, WINDOW_HEAD, WINDOW_SILL,
        geometry::{layout, motion::Inputs},
        light::photometry::indoor_white,
    },
};
use isthmus::{
    ShaderData,
    glam::{Vec2, Vec3, vec2},
};
use isthmus_2d::Rect;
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
    AirFryer,
    Toaster,
    KitchenSink,
    Kettle,
    KettleHandle,
    Door,
    EntryDoor,
    Microwave,
    Blind,
    Cupboard,
    KitchenUpper,
    Fridge,
    Oven,
    Sink,
    PedestalSink,
    SinkPedestal,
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
    DeskHeater,
    DiningChair,
    DiningChairBack,
    ShoeStorage,
    DisplayShelf,
    BlueBin,
    BlackBin,
    Palm,
    DeskSillPlant,
    KitchenPlant,
    DresserPlant,
    DresserSucculent,
    SillGrass,
    Alocasia,
    PurifierTable,
    PurifierDrum,
    PurifierLeg,
    StandingPurifier,
    Blossom,
    Window,
    SillArrangement,
    DiningBouquet,
    Downlight,
    Lamp,
    PresenceSensor,
    ExteriorWall,
    WallFace,
}

/// 2700 K Planckian white, linear sRGB normalized to photometric Y=1.
pub const DEFAULT_LIGHT_COLOR: Vec3 = Vec3::new(1.929_37, 0.805_206_9, 0.192_963_1);

/// One representation for architecture and procedural furniture.
#[derive(Clone, Copy, PartialEq)]
pub struct Object {
    pub pos: Vec3,
    pub size: Vec3,
    /// Precomputed sine and cosine around z.
    pub rotation: Vec2,
    pub kind: Kind,
    pub material: Material,
    /// Confirmed light output; zero for objects that do not emit light.
    pub emission: f32,
    /// Linear RGB source colour, separate from the fixture's material.
    pub emission_color: Vec3,
}

impl Object {
    /// An unrotated, non-emissive object centred at `pos`.
    pub const fn new(kind: Kind, pos: Vec3, size: Vec3, material: Material) -> Self {
        Self { pos, size, rotation: Vec2::Y, kind, material, emission: 0.0, emission_color: DEFAULT_LIGHT_COLOR }
    }

    /// Ceiling downlights and table lamps.
    pub const fn is_light(self) -> bool {
        matches!(self.kind, Kind::Downlight | Kind::Lamp)
    }
}

bitflags::bitflags! {
    #[derive(Clone, Copy)]
    pub struct Walls: u32 { const LEFT=1; const TOP=2; const RIGHT=4; const BOTTOM=8; }
}

/// A fixture and its optional Home Assistant group.
pub struct Light {
    pub entity_id: Option<&'static str>,
    pub fixture: Object,
}

pub(crate) struct Door {
    pub leaf: Object,
    pub outward: bool,
}

const SHOWER_TRAY_HEIGHT: f32 = 0.15;
const SHOWER_GLASS_HEIGHT: f32 = WALL_HEIGHT - SHOWER_TRAY_HEIGHT;
const KITCHEN_JOINERY_TOP: f32 = WALL_HEIGHT - 0.08;
const KITCHEN_LEFT_UPPER_X: f32 = -1.40;
const KITCHEN_LEFT_UPPER_END: f32 = -1.25;
const HEADBOARD_POS: Vec3 = Vec3::new(1.84, -0.45, 0.15);
const HEADBOARD_SIZE: Vec3 = Vec3::new(1.44, 0.11, 1.11);

pub struct Room {
    pub position: Vec2,
    pub outline: Vec<Vec2>,
    pub walls: Walls,
    pub floor: Material,
    pub furniture: Vec<Object>,
    pub(crate) cuts: Vec<Rect>,
    pub(crate) opening_walls: Vec<Object>,
    pub(crate) doors: Vec<Door>,
    pub(crate) power_meter: bool,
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
            cuts: vec![],
            opening_walls: vec![],
            doors: vec![],
            power_meter: false,
            lights: vec![],
            motions: vec![],
        }
    }

    /// Moves the last piece of furniture while its trigger holds.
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
        self.cuts.push(Rect::from_center_size(pos, size));
        self
    }

    pub fn door(self, pos: Vec2, rotation: f32) -> Self {
        self.door_width(pos, rotation, 0.8)
    }

    pub fn window(self, pos: Vec2, rotation: f32) -> Self {
        self.window_width(pos, rotation, 1.2)
    }

    pub fn door_width(self, pos: Vec2, rotation: f32, width: f32) -> Self {
        self.door_with_swing(pos, rotation, width, false)
    }

    fn door_with_swing(mut self, pos: Vec2, rotation: f32, width: f32, outward: bool) -> Self {
        let (sin, cos) = rotation.to_radians().sin_cos();
        let leaf = Object {
            rotation: vec2(sin, cos),
            ..Object::new(Kind::Door, pos.extend(0.0), Vec3::new(width, 0.044, DOOR_HEIGHT), Material::Wood)
        };
        self.doors.push(Door { leaf, outward });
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
        // The cutaway intersects the opening at this height.
        if !(bottom < 1.4 && top > 1.4) {
            return self;
        }
        let axis = Vec2::from_angle(rotation.to_radians());
        let thickness = if bottom > 0.0 { EXTERIOR_WALL_THICKNESS } else { WALL_THICKNESS };
        let offset = axis.perp() * ((thickness - WALL_THICKNESS) * 0.5) * vec2(1.0, -1.0);
        for (base, head) in [(0.0, bottom), (top, WALL_HEIGHT)] {
            if head > base {
                self.opening_walls.push(Object {
                    rotation: vec2(axis.y, axis.x),
                    ..Object::new(
                        Kind::Box,
                        (pos + offset).extend(base),
                        Vec3::new(width, thickness, head - base),
                        Material::Paint,
                    )
                });
            }
        }
        self.cut_wall(pos, axis.abs() * width + axis.perp().abs() * (EXTERIOR_WALL_THICKNESS * 2.0))
    }

    /// Room-local ceiling fixtures with an optional shared control.
    pub fn downlights(mut self, entity_id: impl Into<Option<&'static str>>, positions: &[(f32, f32)]) -> Self {
        let entity_id = entity_id.into();
        self.lights.extend(positions.iter().map(|&(x, y)| {
            let pos = Vec3::new(x, y, WALL_HEIGHT - 0.032);
            Light {
                entity_id,
                fixture: Object {
                    emission_color: indoor_white(2700.0),
                    ..Object::new(Kind::Downlight, pos, Vec3::new(0.11, 0.11, 0.032), Material::Paint)
                },
            }
        }));
        self
    }

    /// A table lamp resting on a surface at the supplied room-local height.
    fn lamp(mut self, position: impl Into<Vec3>) -> Self {
        let fixture = Object::new(Kind::Lamp, position.into(), Vec3::new(0.20, 0.20, 0.40), Material::Metal);
        self.lights.push(Light { entity_id: None, fixture });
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
    let mut entrance_storage = storage(vec2(-1.65, 2.5));
    entrance_storage.power_meter = true;
    let mut rooms = vec![
        hall(),
        lounge(),
        kitchen(),
        entrance_storage,
        storage(vec2(-1.65, 1.4)),
        bedroom(),
        ensuite(),
        boiler_room(),
        spare_room(),
        bathroom(),
    ];
    let origin = layout::origin(&rooms);
    for (sensor, index) in Sensor::ALL.into_iter().zip([2, 1, 5]) {
        let room = &mut rooms[index];
        let (mount, forward, height) = sensor.mount();
        let mount = Vec2::from_array(mount);
        let axis = (Vec2::from_array(forward) - mount).normalize();
        let point = origin + (mount + axis * 0.035) * vec2(1.0, -1.0) - room.position;
        let size = if matches!(sensor, Sensor::Bedroom) {
            Vec3::new(0.075, 0.09, 0.055)
        } else {
            Vec3::new(0.095, 0.12, 0.055)
        };
        let pos = match sensor {
            Sensor::Kitchen => {
                Vec3::new(KITCHEN_LEFT_UPPER_X + 0.07, KITCHEN_LEFT_UPPER_END + 0.09, KITCHEN_JOINERY_TOP)
            }
            Sensor::Lounge => (point + Vec2::Y * 0.09).extend(height - size.z * 0.5),
            Sensor::Bedroom => HEADBOARD_POS + Vec3::new(0.0, HEADBOARD_SIZE.x * 0.40, HEADBOARD_SIZE.z),
        };
        room.furniture.push(Object {
            rotation: vec2(axis.y, axis.x),
            ..Object::new(Kind::PresenceSensor, pos, size, Material::Paint)
        });
    }
    rooms
}

/// Shared wood floor; only the outer edges have walls.
fn hall() -> Room {
    Room::new(vec2(1.35, 0.5), vec2(4.5, 1.1), Material::Floorboards)
        .walls(Walls::TOP)
        .downlights("light.hall_downlights", &[(-1.675, 0.0), (0.0, 0.0), (1.675, 0.0), (-1.7, 1.55)])
        .outline(&[(-2.25, -0.55), (2.25, -0.55), (2.25, 0.55), (-1.15, 0.55), (-1.15, 2.55), (-2.25, 2.55)])
        .opening(vec2(-1.7, 2.55), 0.0, 0.8, 0.0, DOOR_HEIGHT)
        .furniture(Kind::EntryDoor, (-1.7, 2.55, 0.0), (0.79, 0.045, DOOR_HEIGHT), 0.0)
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
            (-3.05, -1.35),
            (3.05, -1.35),
            (3.05, 1.35),
            (1.85, 1.35),
            (1.85, 2.25),
            (-0.15, 2.25),
            (-0.15, 1.35),
            (-3.05, 1.35),
        ])
        .window_width(vec2(-1.15, -1.35), 0.0, 1.4)
        .window_width(vec2(1.75, -1.35), 0.0, 0.70)
        .furniture(Kind::Radiator, (-1.15, -1.25, 0.0), (1.4, 0.1, 0.6), 0.0)
        .furniture(Kind::SillArrangement, (-1.40, -1.33, 0.945), (0.24, 0.20, 0.64), 0.0)
        .furniture(Kind::Sofa, (-2.525, 0.20, 0.0), (2.28, 0.95, 0.83), -90.0)
        .furniture_material(Kind::Pillow, (-2.54, -0.24, 0.46), (0.39, 0.25, 0.39), -98.0, Material::Satin)
        .furniture_material(Kind::Pillow, (-2.54, 0.65, 0.46), (0.40, 0.26, 0.39), -78.0, Material::Knit)
        .furniture(Kind::Ottoman, (-1.65, 0.64, 0.02), (0.78, 0.70, 0.43), -90.0)
        .furniture(Kind::Rug, (-1.50, 0.17, 0.0), (1.65, 2.54, 0.012), 0.0)
        .furniture(Kind::Plant, (-2.60, -1.075, 0.0), (0.90, 0.90, 1.9), 0.0)
        .furniture(Kind::PurifierTable, (-1.63, -0.82, 0.02), (0.54, 0.54, 0.55), 0.0)
        .lamp((-1.73, -0.905, 0.57))
        .furniture(Kind::Blossom, (-2.65, 1.50, 0.0), (0.72, 0.60, 1.30), 0.0)
        .furniture(Kind::Table, (0.35, -0.70, 0.0), (1.2, 0.8, 0.75), 90.0)
        .furniture(Kind::DiningBouquet, (0.37, -0.70, 0.75), (0.45, 0.45, 0.46), 0.0)
        .furniture(Kind::DiningChair, (-0.16, -0.98, 0.0), dining_chair, -90.0)
        .furniture(Kind::DiningChair, (-0.16, -0.39, 0.0), dining_chair, -90.0)
        .furniture(Kind::DiningChair, (0.86, -0.98, 0.0), dining_chair, 90.0)
        .furniture(Kind::DiningChair, (0.86, -0.39, 0.0), dining_chair, 90.0)
        .furniture(Kind::Table, (2.19, -1.04, 0.59), (1.16, 0.44, 0.045), 0.0)
        .furniture(Kind::Table, (2.57, -1.04, 0.0), (0.39, 0.42, 0.59), 0.0)
        .furniture(Kind::Table, (1.65, -1.04, 0.0), (0.045, 0.42, 0.59), 0.0)
        .furniture(Kind::Workstation, (2.65, -0.46, 0.65), (1.42, 0.66, 0.11), 90.0)
        .furniture(Kind::DeskMonitor, (2.90, -0.36, 0.80), (0.92, 0.036, 0.48), 90.0)
        .furniture(Kind::DeskMonitor, (2.79, -0.93, 0.77), (0.25, 0.032, 0.16), 127.0)
        .furniture_material(Kind::DeskHeater, (2.18, 0.16, 0.0), (0.22, 0.22, 0.33), 90.0, Material::Paint)
        .furniture(Kind::Table, (2.39, 0.14, 0.0), (0.055, 0.055, 0.65), 0.0)
        .furniture(Kind::Table, (2.89, 0.14, 0.0), (0.055, 0.055, 0.65), 0.0)
        .furniture(Kind::Palm, (2.61, 0.83, 0.0), (1.30, 1.30, 1.15), 0.0)
        .furniture(Kind::DeskSillPlant, (1.78, -1.33, 0.945), (0.24, 0.24, 0.42), 0.0)
        .furniture(Kind::Chair, (2.18, -0.37, 0.0), (0.62, 0.66, 1.30), -86.0)
        .moves("desk_chair", (0.08, 0.0, 0.0), -90.0, |at| at.occupied(0.45))
        .after(1.5)
        .furniture_material(Kind::DisplayShelf, (0.85, 2.04, 0.0), (0.64, 0.32, 1.90), 0.0, Material::Paint)
        .furniture_material(Kind::BlueBin, (-0.12, 2.08, 0.0), (0.205, 0.28, 0.57), 0.0, Material::Paint)
        .furniture_material(Kind::BlackBin, (0.107, 2.08, 0.0), (0.205, 0.28, 0.57), 0.0, Material::Paint)
}

fn kitchen() -> Room {
    let fridge_y = -0.32;
    let fridge_width = 0.65;
    let back_edge = 1.50;
    // The worktop tucks under the fridge's rounded edge to close the joint.
    let upper_start = fridge_y + fridge_width * 0.5;
    let right_start = upper_start - 0.02;
    let right_center = f32::midpoint(right_start, back_edge);
    let right_length = back_edge - right_start;
    let cabinet_depth = 0.30;
    let upper_base = 1.45;
    let upper_height = KITCHEN_JOINERY_TOP - upper_base;
    let left_wall = -1.55;
    let right_wall = 1.75;
    let window_x = 0.3;
    let window_width = 1.4;
    let window_clearance = window_width * 0.5 + 0.03;
    let upper_end = back_edge - cabinet_depth;
    let left_center = f32::midpoint(-1.25, back_edge);
    let left_worktop = (back_edge + 1.25, 0.55, 0.9);
    let mut room = Room::new(vec2(-4.2, 1.5), vec2(3.2, 3.1), Material::Floorboards)
        .walls(Walls::LEFT | Walls::RIGHT | Walls::TOP)
        .downlights("light.kitchen_downlights", &[(-0.5, 0.0), (0.7, 0.0)])
        .cut_wall(vec2(1.35, -1.10), vec2(0.42, 1.02))
        .outline(&[(-1.6, -1.55), (1.3, -1.55), (1.3, -0.65), (1.8, -0.65), (1.8, 1.55), (-1.6, 1.55)])
        .window_frame(vec2(window_x, 1.55), 180.0, window_width, 1.02, WINDOW_HEAD)
        .furniture_material(Kind::Counter, (-1.275, left_center, 0.0), left_worktop, -90.0, Material::Stone)
        .furniture_material(Kind::Counter, (1.475, right_center, 0.0), (right_length, 0.55, 0.9), 90.0, Material::Stone)
        .furniture_material(Kind::KitchenSink, (0.1, 1.225, 0.0), (2.2, 0.55, 0.9), 0.0, Material::Stone)
        .furniture_material(
            Kind::KitchenUpper,
            (KITCHEN_LEFT_UPPER_X, f32::midpoint(KITCHEN_LEFT_UPPER_END, upper_end), upper_base),
            (upper_end - KITCHEN_LEFT_UPPER_END, cabinet_depth, upper_height),
            -90.0,
            Material::Maple,
        )
        .furniture_material(
            Kind::KitchenUpper,
            (right_wall - cabinet_depth * 0.5, f32::midpoint(upper_start, upper_end), upper_base),
            (upper_end - upper_start, cabinet_depth, upper_height),
            90.0,
            Material::Maple,
        )
        .furniture_material(
            Kind::Fridge,
            (1.475, fridge_y, 0.0),
            (fridge_width, 0.55, KITCHEN_JOINERY_TOP),
            90.0,
            Material::Maple,
        )
        .furniture(Kind::Oven, (-1.275, 0.125, 0.90), (0.52, 0.47, 0.028), -90.0)
        .furniture(Kind::Kettle, (1.38, 0.46, 0.905), (0.21, 0.25, 0.26), 90.0)
        .furniture(Kind::Microwave, (1.38, 1.08, 0.905), (0.46, 0.33, 0.30), 45.0)
        .furniture(Kind::KitchenPlant, (-0.66, 1.12, 0.90), (0.29, 0.29, 0.48), 0.0)
        .furniture(Kind::AirFryer, (-1.18, -0.75, 0.905), (0.415, 0.27, 0.325), -90.0)
        .furniture(Kind::Toaster, (1.36, 0.13, 0.905), (0.28, 0.18, 0.18), 90.0);
    for (left, right) in [(left_wall, window_x - window_clearance), (window_x + window_clearance, right_wall)] {
        room = room.furniture_material(
            Kind::KitchenUpper,
            (f32::midpoint(left, right), back_edge - cabinet_depth * 0.5, upper_base),
            (right - left, cabinet_depth, upper_height),
            0.0,
            Material::Maple,
        );
    }
    room
}

fn storage(pos: Vec2) -> Room {
    Room::new(pos, vec2(1.5, 1.1), Material::Floorboards).door(vec2(0.75, 0.0), -90.0)
}

fn bedroom() -> Room {
    Room::new(vec2(3.85, -0.95), vec2(3.9, 3.6), Material::Carpet)
        .downlights("light.bedroom_downlights", &[(-0.95, -0.95), (0.95, -0.95), (-0.95, 0.15), (0.95, 0.15)])
        .outline(&[(-1.95, -1.8), (1.95, -1.8), (1.95, 1.8), (-0.25, 1.8), (-0.25, 0.9), (-1.95, 0.9)])
        .door(vec2(-0.25, 1.35), 90.0)
        .window(vec2(0.0, -1.8), 0.0)
        .furniture(Kind::Bed, (0.8, -0.45, 0.0), (1.4, 2.1, 0.66), 90.0)
        .furniture(Kind::Headboard, HEADBOARD_POS, HEADBOARD_SIZE, 90.0)
        .furniture(Kind::Nightstand, (1.625, -1.45, 0.0), (0.4, 0.55, 0.5), 90.0)
        .furniture_material(Kind::Wardrobe, (1.225, 1.45, 0.0), (1.35, 0.6, WALL_HEIGHT), 0.0, Material::Maple)
        .furniture(Kind::Dresser, (-1.69, 0.08, 0.0), (1.54, 0.48, 0.8), -90.0)
        .furniture(Kind::Radiator, (0.0, -1.7, 0.0), (1.4, 0.1, 0.6), 0.0)
        .furniture(Kind::DresserPlant, (-1.64, 0.42, 0.80), (0.30, 0.30, 0.36), 0.0)
        .furniture(Kind::DresserSucculent, (-1.64, -0.35, 0.80), (0.23, 0.23, 0.29), 0.0)
        .furniture_material(Kind::StandingPurifier, (-1.67, 0.035, 0.80), (0.19, 0.46, 0.53), 0.0, Material::Paint)
        .furniture_material(Kind::Blossom, (1.625, -1.45, 0.50), (0.34, 0.34, 0.40), 0.0, Material::Ceramic)
        .furniture(Kind::TowerFan, (1.60, 0.82, 0.0), (0.18, 0.18, 0.98), 90.0)
}

fn ensuite() -> Room {
    Room::new(vec2(1.1, -1.4), vec2(1.6, 2.7), Material::Tile)
        .outline(&[(-0.8, -1.35), (0.8, -1.35), (0.8, 0.35), (0.0, 0.35), (0.0, 1.35), (-0.8, 1.35)])
        .downlights(None, &[(0.0, -0.4), (-0.4, 0.7)])
        .door(vec2(0.8, -0.85), -90.0)
        .window_width(vec2(0.0, -1.35), 0.0, 0.8)
        .furniture(Kind::Shower, (-0.4, 0.65, 0.0), (0.7, 1.3, SHOWER_TRAY_HEIGHT), 0.0)
        .furniture(Kind::Toilet, (-0.425, -0.9, 0.0), (0.40, 0.65, 0.80), -90.0)
        .furniture(Kind::PedestalSink, (0.35, 0.075, 0.0), (0.49, 0.45, 0.85), 0.0)
        .furniture(Kind::GlassPane, (-0.4, 0.025, SHOWER_TRAY_HEIGHT), (0.65, 0.006, SHOWER_GLASS_HEIGHT), 0.0)
        .furniture(Kind::GlassPane, (-0.075, 0.65, SHOWER_TRAY_HEIGHT), (0.006, 1.24, SHOWER_GLASS_HEIGHT), 0.0)
        .furniture(Kind::SillGrass, (-0.22, -1.35, 1.0), (0.22, 0.22, 0.29), 0.0)
}

fn boiler_room() -> Room {
    Room::new(vec2(1.5, -0.55), vec2(0.8, 1.0), Material::Floorboards)
        .door_with_swing(vec2(0.0, 0.5), 180.0, 0.6, true)
        .furniture(Kind::Boiler, (0.0, -0.1, 0.0), (0.6, 0.6, 1.6), 180.0)
}

fn spare_room() -> Room {
    Room::new(vec2(4.2, 1.95), vec2(3.2, 2.2), Material::Carpet)
        .downlights("light.spare_downlights", &[(-0.725, -0.1), (0.725, -0.1)])
        .outline(&[(-1.6, -0.9), (-0.6, -0.9), (-0.6, -1.1), (1.6, -1.1), (1.6, 1.1), (-1.6, 1.1)])
        .door(vec2(-1.1, -0.9), 0.0)
        .window(vec2(1.6, 0.0), -90.0)
        .furniture_material(Kind::Cupboard, (0.0, 0.75, 0.0), (3.1, 0.6, WALL_HEIGHT), 0.0, Material::Maple)
        .furniture(Kind::Radiator, (1.5, 0.0, 0.0), (0.75, 0.1, 0.6), 90.0)
}

fn bathroom() -> Room {
    let size = vec2(2.4, 2.0);
    let vanity = vec2(0.49, 0.46);
    let vanity_height = 0.65;
    let vanity_y = (WALL_THICKNESS + vanity.y - size.y) * 0.5;
    Room::new(vec2(1.4, 2.05), size, Material::Tile)
        .downlights(None, &[(0.0, 0.0), (0.85, 0.55)])
        .door(vec2(0.7, -1.0), 180.0)
        .furniture(Kind::Shower, (0.85, 0.525, 0.0), (0.6, 0.85, SHOWER_TRAY_HEIGHT), 0.0)
        // The bath ends at the face of the wall nib, 24 cm out from the end wall.
        .furniture(Kind::Bath, (-0.75, -0.095, 0.0), (0.8, 1.71, 0.55), 0.0)
        .furniture(Kind::Toilet, (0.075, 0.625, 0.0), (0.40, 0.65, 0.80), 0.0)
        .furniture(Kind::Sink, (0.0, vanity_y, vanity_height), vanity.extend(0.20), -180.0)
        .furniture(Kind::Vanity, (0.0, vanity_y, 0.0), vanity.extend(vanity_height), -180.0)
        .furniture(Kind::Radiator, (1.1, -0.375, 0.0), (0.7, 0.1, 0.6), 90.0)
        .furniture(Kind::GlassPane, (0.85, 0.12, SHOWER_TRAY_HEIGHT), (0.55, 0.006, SHOWER_GLASS_HEIGHT), 0.0)
        .furniture(Kind::GlassPane, (0.575, 0.525, SHOWER_TRAY_HEIGHT), (0.006, 0.80, SHOWER_GLASS_HEIGHT), 0.0)
        .furniture_material(Kind::Box, (-0.775, 0.88, 0.0), (0.85, 0.24, WALL_HEIGHT), 0.0, Material::Paint)
}
