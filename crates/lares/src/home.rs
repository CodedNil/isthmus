use crate::{
    floor_plan::{self, RoomId},
    render::{
        DOOR_HEIGHT, EXTERIOR_WALL_THICKNESS, WALL_HEIGHT, WALL_THICKNESS, WINDOW_HEAD, WINDOW_SILL,
        geometry::motion::Inputs, light::photometry::indoor_white,
    },
};
use isthmus::{
    ShaderData,
    glam::{Vec2, Vec3, vec2},
};
use isthmus_2d::Rect;
use std::sync::Arc;

mod plan;

pub use plan::rooms;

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
    AirMonitor,
}

/// 2700 K Planckian white, linear sRGB normalized to photometric Y=1.
pub const DEFAULT_LIGHT_COLOR: Vec3 = Vec3::new(1.929_37, 0.805_206_9, 0.192_963_1);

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
    pub const fn new(kind: Kind, pos: Vec3, size: Vec3, material: Material) -> Self {
        Self { pos, size, rotation: Vec2::Y, kind, material, emission: 0.0, emission_color: DEFAULT_LIGHT_COLOR }
    }

    pub const fn is_light(self) -> bool {
        matches!(self.kind, Kind::Downlight | Kind::Lamp)
    }
}

bitflags::bitflags! {
    #[derive(Clone, Copy)]
    pub struct Walls: u32 { const LEFT=1; const TOP=2; const RIGHT=4; const BOTTOM=8; }
}

pub struct Light {
    pub entity_id: Option<&'static str>,
    pub fixture: Object,
}

pub(crate) struct Door {
    pub leaf: Object,
    pub outward: bool,
}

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
    pub entity_id: &'static str,
    /// Where it ends up, relative to where it is authored, in room axes.
    pub offset: Vec3,
    /// The rotation it ends up with, in degrees.
    pub rotation: f32,
    pub trigger: Trigger,
    /// Seconds the trigger must hold before the object moves.
    pub delay: f32,
    /// Seconds the slide takes.
    pub duration: f32,
}

impl Room {
    pub fn new(position: Vec2, size: Vec2, floor: Material) -> Self {
        Self::with_outline(position, &floor_plan::rectangle(size.to_array()), floor)
    }

    fn from_plan(room: RoomId, floor: Material) -> Self {
        let footprint = room.footprint();
        Self::with_outline(Vec2::from_array(footprint.position), footprint.outline, floor)
    }

    fn with_outline(position: Vec2, outline: &[[f32; 2]], floor: Material) -> Self {
        Self {
            position,
            outline: outline.iter().copied().map(Vec2::from_array).collect(),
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
        let fixture = Object {
            emission_color: indoor_white(2700.0),
            ..Object::new(
                Kind::Downlight,
                Vec3::Z * (WALL_HEIGHT - 0.032),
                Vec3::new(0.11, 0.11, 0.032),
                Material::Paint,
            )
        };
        self.lights.extend(
            positions
                .iter()
                .map(|&(x, y)| Light { entity_id, fixture: Object { pos: Vec3::new(x, y, fixture.pos.z), ..fixture } }),
        );
        self
    }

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
