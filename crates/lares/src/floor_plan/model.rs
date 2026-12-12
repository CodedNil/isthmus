//! The furnished rooms, authored in metres around each room's position with y up the plan.
use crate::{
    floor_plan::{BED, RoomId},
    protocol::{AirMonitor, DeviceId, Door, LightGroup, Purifier, equipment::Device, tracks::Sensor},
    render::{EXTERIOR_WALL_THICKNESS, OPENING_HEAD, WALL_HEIGHT, WALL_THICKNESS, light::photometry::indoor_white},
};
use glam::{Vec2, Vec3, vec2, vec3};
use isthmus::ShaderData;
use isthmus_2d::Rect;

#[derive(Clone, Copy, Default, PartialEq, Eq, ShaderData)]
pub enum Kind {
    /// Painted masonry, also used for interior walls.
    #[default]
    Box,
    ExteriorWall,
    WallFace,
    Floorboards,
    Carpet,
    Tile,
    Rug,
    Door,
    EntryDoor,
    Window,
    GlassPane,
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
    KnitPillow,
    Ottoman,
    Table,
    Counter,
    KitchenSink,
    KitchenUpper,
    Cupboard,
    Fridge,
    Oven,
    AirFryer,
    Dishwasher,
    Washer,
    Toaster,
    Kettle,
    KettleHandle,
    Microwave,
    Sink,
    PedestalSink,
    SinkPedestal,
    Toilet,
    ToiletTank,
    ToiletPedestal,
    Bath,
    Shower,
    Radiator,
    Boiler,
    Chair,
    ChairBack,
    ChairArm,
    ChairFoot,
    DiningChair,
    DiningChairBack,
    Workstation,
    DeskMonitor,
    MonitorStand,
    DesktopCase,
    ServerCase,
    DeskHeater,
    ShoeStorage,
    DisplayShelf,
    BlueBin,
    BlackBin,
    PurifierTable,
    PurifierDrum,
    PurifierLeg,
    StandingPurifier,
    AirMonitor,
    PresenceSensor,
    Downlight,
    Lamp,
    Plant,
    Palm,
    Alocasia,
    Blossom,
    WhiteBlossom,
    SillArrangement,
    DiningBouquet,
    DeskSillPlant,
    KitchenPlant,
    DresserPlant,
    DresserSucculent,
    SillGrass,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Object {
    pub pos: Vec3,
    pub size: Vec3,
    /// Unit vector along the object's local x axis.
    pub axis: Vec2,
    pub kind: Kind,
    /// The live device the object stands for, which its telemetry, controls and hit area follow.
    pub device: Option<DeviceId>,
    /// Confirmed light output; zero for objects that do not emit light.
    pub emission: f32,
    pub emission_color: Vec3,
}

impl Object {
    pub const fn new(kind: Kind, pos: Vec3, size: Vec3) -> Self {
        // 2700 K Planckian white, linear sRGB normalized to photometric Y=1.
        let emission_color = vec3(1.929_37, 0.805_206_9, 0.192_963_1);
        Self { pos, size, axis: Vec2::X, kind, device: None, emission: 0.0, emission_color }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

pub struct Room {
    pub position: Vec2,
    /// Counterclockwise, with horizontal and vertical edges.
    pub outline: Vec<Vec2>,
    pub floor: Kind,
    /// The sides whose walls this room draws.
    pub walls: &'static [Side],
    pub furniture: Vec<Object>,
    pub cuts: Vec<Rect>,
    pub opening_walls: Vec<Object>,
    /// Doors open out of the room rather than into it.
    pub opens_outward: bool,
}

impl Room {
    pub fn new(position: Vec2, outline: &[Vec2], floor: Kind) -> Self {
        Self {
            position,
            outline: outline.to_vec(),
            floor,
            walls: &[Side::Left, Side::Top, Side::Right, Side::Bottom],
            furniture: Vec::new(),
            cuts: Vec::new(),
            opening_walls: Vec::new(),
            opens_outward: false,
        }
    }

    const fn walls(mut self, walls: &'static [Side]) -> Self {
        self.walls = walls;
        self
    }

    fn cut(mut self, pos: Vec2, size: Vec2) -> Self {
        self.cuts.push(Rect::from_center_size(pos, size));
        self
    }

    pub fn door(self, pos: Vec2, rotation: f32, width: f32, contact: impl Into<Option<Door>>) -> Self {
        let size = (width, 0.044, OPENING_HEAD);
        self.opening(pos, rotation, width, 0.0).device(
            contact.into().map(DeviceId::Door),
            Kind::Door,
            pos.extend(0.0),
            size,
            rotation,
        )
    }

    pub fn window(self, pos: Vec2, rotation: f32, width: f32, sill: f32) -> Self {
        let size = (width, EXTERIOR_WALL_THICKNESS, OPENING_HEAD - sill);
        self.opening(pos, rotation, width, sill).furniture(Kind::Window, pos.extend(sill), size, rotation)
    }

    /// Cuts the wall, and keeps the parts above and below the opening to block light.
    fn opening(mut self, pos: Vec2, rotation: f32, width: f32, sill: f32) -> Self {
        let axis = Vec2::from_angle(rotation.to_radians());
        let thickness = if sill > 0.0 { EXTERIOR_WALL_THICKNESS } else { WALL_THICKNESS };
        let offset = axis.perp() * ((thickness - WALL_THICKNESS) * 0.5) * vec2(1.0, -1.0);
        for (base, head) in [(0.0, sill), (OPENING_HEAD, WALL_HEIGHT)] {
            if head > base {
                let size = vec3(width, thickness, head - base);
                self.opening_walls.push(Object { axis, ..Object::new(Kind::Box, (pos + offset).extend(base), size) });
            }
        }
        self.cut(pos, axis.abs() * width + axis.perp().abs() * (EXTERIOR_WALL_THICKNESS * 2.0))
    }

    /// Ceiling fixtures with an optional shared control.
    pub fn downlights(mut self, group: impl Into<Option<LightGroup>>, positions: &[(f32, f32)]) -> Self {
        let device = group.into().map(DeviceId::Light);
        for &(x, y) in positions {
            let fixture = Object::new(Kind::Downlight, vec3(x, y, WALL_HEIGHT - 0.032), vec3(0.11, 0.11, 0.032));
            self.furniture.push(Object { emission_color: indoor_white(2700.0), device, ..fixture });
        }
        self
    }

    fn sensor(mut self, sensor: Sensor, pos: Vec3, size: Vec3) -> Self {
        let axis = (sensor.to_plan(Vec2::Y) - sensor.to_plan(Vec2::ZERO)).normalize();
        self.furniture.push(Object { axis, ..Object::new(Kind::PresenceSensor, pos, size) });
        self
    }

    fn air_monitor(self, monitor: AirMonitor, pos: (f32, f32, f32), rotation: f32) -> Self {
        self.device(DeviceId::AirMonitor(monitor), Kind::AirMonitor, pos, (0.075, 0.056, 0.080), rotation)
    }

    fn equipment(self, device: Device, kind: Kind, pos: impl Into<Vec3>, size: impl Into<Vec3>, rotation: f32) -> Self {
        self.device(DeviceId::Equipment(device), kind, pos, size, rotation)
    }

    fn device(
        self,
        device: impl Into<Option<DeviceId>>,
        kind: Kind,
        pos: impl Into<Vec3>,
        size: impl Into<Vec3>,
        rotation: f32,
    ) -> Self {
        let mut room = self.furniture(kind, pos, size, rotation);
        if let Some(object) = room.furniture.last_mut() {
            object.device = device.into();
        }
        room
    }

    /// Stands a piece on `pos`, turned by `rotation` degrees.
    pub fn furniture(mut self, kind: Kind, pos: impl Into<Vec3>, size: impl Into<Vec3>, rotation: f32) -> Self {
        let axis = Vec2::from_angle(rotation.to_radians());
        self.furniture.push(Object { axis, ..Object::new(kind, pos.into(), size.into()) });
        self
    }
}

pub fn rooms() -> Vec<Room> {
    RoomId::ALL.iter().copied().map(furnished).collect()
}

fn furnished(id: RoomId) -> Room {
    let floor = match id {
        RoomId::Bedroom | RoomId::Spare => Kind::Carpet,
        RoomId::Ensuite | RoomId::Bathroom => Kind::Tile,
        _ => Kind::Floorboards,
    };
    let (position, outline) = id.footprint();
    let room = Room::new(position, outline, floor);
    match id {
        RoomId::Hall => room
            .walls(&[Side::Top])
            .downlights(LightGroup::Hall, &[(-1.675, 0.0), (0.0, 0.0), (1.675, 0.0), (-1.7, 1.55)])
            .opening(vec2(-1.7, 2.55), 0.0, 0.8, 0.0)
            .device(
                DeviceId::Door(Door::Entrance),
                Kind::EntryDoor,
                (-1.7, 2.55, 0.0),
                (0.79, 0.045, OPENING_HEAD),
                0.0,
            )
            .furniture(Kind::Radiator, (-0.425, 0.45, 0.0), (1.2, 0.1, 0.6), 0.0)
            .furniture(Kind::ShoeStorage, (-1.30, 1.47, 0.0), (0.96, 0.17, 0.90), 90.0)
            .furniture(Kind::Alocasia, (-1.35, 1.70, 0.902), (0.58, 0.58, 0.82), 0.0),
        RoomId::Lounge => lounge(room),
        RoomId::Kitchen => kitchen(room),
        RoomId::EntranceStorage | RoomId::Storage => room.door(vec2(0.75, 0.0), -90.0, 0.8, None),
        RoomId::Bedroom => room
            .downlights(LightGroup::Bedroom, &[(-0.95, -0.95), (0.95, -0.95), (-0.95, 0.15), (0.95, 0.15)])
            .window(vec2(0.0, -1.8), 0.0, 1.2, 0.9)
            .furniture(Kind::Bed, BED.0.extend(0.0), (BED.1.y, BED.1.x, 0.66), 90.0)
            .furniture(Kind::Headboard, (1.84, -0.45, 0.15), (1.44, 0.11, 1.11), 90.0)
            .furniture(Kind::Nightstand, (1.625, -1.45, 0.0), (0.4, 0.55, 0.5), 90.0)
            .furniture(Kind::Wardrobe, (1.225, 1.45, 0.0), (1.35, 0.6, WALL_HEIGHT), 0.0)
            .furniture(Kind::Dresser, (-1.69, 0.08, 0.0), (1.54, 0.48, 0.8), -90.0)
            .furniture(Kind::Radiator, (0.0, -1.7, 0.0), (1.4, 0.1, 0.6), 0.0)
            .furniture(Kind::DresserPlant, (-1.64, 0.60, 0.80), (0.30, 0.30, 0.36), 0.0)
            .furniture(Kind::DresserSucculent, (-1.64, -0.35, 0.80), (0.23, 0.23, 0.29), 0.0)
            .air_monitor(AirMonitor::Bedroom, (-1.55, 0.36, 0.80), 90.0)
            .device(
                DeviceId::Purifier(Purifier::Bedroom),
                Kind::StandingPurifier,
                (-1.67, 0.035, 0.80),
                (0.19, 0.46, 0.53),
                0.0,
            )
            .furniture(Kind::WhiteBlossom, (1.625, -1.45, 0.50), (0.34, 0.34, 0.40), 0.0)
            .device(DeviceId::TowerFan, Kind::TowerFan, (1.60, 0.82, 0.0), (0.18, 0.18, 0.98), 90.0)
            .door(vec2(-0.25, 1.35), 90.0, 0.8, Door::Bedroom)
            .sensor(Sensor::Bedroom, vec3(1.84, 0.126, 1.26), vec3(0.075, 0.09, 0.055)),
        RoomId::Ensuite => room
            .downlights(None, &[(0.0, -0.4), (-0.4, 0.7)])
            .door(vec2(0.8, -0.85), -90.0, 0.8, Door::Ensuite)
            .window(vec2(0.0, -1.35), 0.0, 0.8, 0.9)
            .furniture(Kind::Shower, (-0.4, 0.65, 0.0), (0.7, 1.3, 0.15), 0.0)
            .furniture(Kind::Toilet, (-0.425, -0.9, 0.0), (0.40, 0.65, 0.80), -90.0)
            .furniture(Kind::PedestalSink, (0.35, 0.075, 0.0), (0.49, 0.45, 0.85), 0.0)
            .furniture(Kind::GlassPane, (-0.4, 0.025, 0.15), (0.65, 0.006, 2.25), 0.0)
            .furniture(Kind::GlassPane, (-0.075, 0.65, 0.15), (0.006, 1.24, 2.25), 0.0)
            .furniture(Kind::SillGrass, (-0.22, -1.35, 1.0), (0.22, 0.22, 0.29), 0.0),
        RoomId::Boiler => Room { opens_outward: true, ..room.door(vec2(0.0, 0.5), 180.0, 0.6, None) }.furniture(
            Kind::Boiler,
            (0.0, -0.1, 0.0),
            (0.6, 0.6, 1.6),
            180.0,
        ),
        RoomId::Spare => room
            .downlights(LightGroup::Spare, &[(-0.725, -0.1), (0.725, -0.1)])
            .door(vec2(-1.1, -0.9), 0.0, 0.8, None)
            .window(vec2(1.6, 0.0), -90.0, 1.2, 0.9)
            .furniture(Kind::Cupboard, (0.0, 0.75, 0.0), (3.1, 0.6, WALL_HEIGHT), 0.0)
            .furniture(Kind::Radiator, (1.5, 0.0, 0.0), (0.75, 0.1, 0.6), 90.0),
        RoomId::Bathroom => room
            .downlights(None, &[(0.0, 0.0), (0.85, 0.55)])
            .door(vec2(0.7, -1.0), 180.0, 0.8, Door::Bathroom)
            .furniture(Kind::Shower, (0.85, 0.525, 0.0), (0.6, 0.85, 0.15), 0.0)
            // The bath ends at the face of the wall nib, 24 cm out from the end wall.
            .furniture(Kind::Bath, (-0.75, -0.095, 0.0), (0.8, 1.71, 0.55), 0.0)
            .furniture(Kind::Toilet, (0.075, 0.625, 0.0), (0.40, 0.65, 0.80), 0.0)
            .furniture(Kind::Sink, (0.0, -0.72, 0.65), (0.49, 0.46, 0.20), -180.0)
            .furniture(Kind::Vanity, (0.0, -0.72, 0.0), (0.49, 0.46, 0.65), -180.0)
            .furniture(Kind::Radiator, (1.1, -0.375, 0.0), (0.7, 0.1, 0.6), 90.0)
            .furniture(Kind::GlassPane, (0.85, 0.12, 0.15), (0.55, 0.006, 2.25), 0.0)
            .furniture(Kind::GlassPane, (0.575, 0.525, 0.15), (0.006, 0.80, 2.25), 0.0)
            .furniture(Kind::Box, (-0.775, 0.88, 0.0), (0.85, 0.24, WALL_HEIGHT), 0.0),
    }
}

fn lounge(room: Room) -> Room {
    let dining_chair = (0.44, 0.49, 0.94);
    // The sensor hangs 3.5 cm off the wall where its calibration puts it.
    let mount = Sensor::Lounge.to_plan(Vec2::ZERO);
    let off_wall = (Sensor::Lounge.to_plan(Vec2::Y) - mount).normalize() * 0.035;
    let sensor = RoomId::plan_origin() + (mount + off_wall) * vec2(1.0, -1.0) - room.position;
    room.walls(&[Side::Left, Side::Bottom])
        .downlights(LightGroup::LoungeLeft, &[(0.70, -0.65), (2.10, -0.65), (0.70, 0.65), (2.10, 0.65)])
        .downlights(LightGroup::LoungeRight, &[(-2.10, -0.65), (-0.70, -0.65), (-2.10, 0.65), (-0.70, 0.65)])
        .cut(vec2(-2.2, 1.35), vec2(1.6, 0.3))
        .cut(vec2(-0.15, 1.8), vec2(0.2, 1.0))
        .window(vec2(-1.15, -1.35), 0.0, 1.4, 0.9)
        .window(vec2(1.75, -1.35), 0.0, 0.70, 0.9)
        .furniture(Kind::Radiator, (-1.15, -1.25, 0.0), (1.4, 0.1, 0.6), 0.0)
        .furniture(Kind::SillArrangement, (-1.40, -1.33, 0.945), (0.24, 0.20, 0.64), 0.0)
        .furniture(Kind::Sofa, (-2.525, 0.20, 0.0), (2.28, 0.95, 0.83), -90.0)
        .furniture(Kind::Pillow, (-2.54, -0.24, 0.46), (0.39, 0.25, 0.39), -98.0)
        .furniture(Kind::KnitPillow, (-2.54, 0.65, 0.46), (0.40, 0.26, 0.39), -78.0)
        .furniture(Kind::Ottoman, (-1.65, 0.64, 0.02), (0.78, 0.70, 0.43), -90.0)
        .furniture(Kind::Rug, (-1.50, 0.17, 0.0), (1.65, 2.54, 0.012), 0.0)
        .furniture(Kind::Plant, (-2.60, -1.075, 0.0), (0.90, 0.90, 1.9), 0.0)
        .device(
            DeviceId::Purifier(Purifier::Lounge),
            Kind::PurifierTable,
            (-1.63, -0.82, 0.02),
            (0.54, 0.54, 0.55),
            0.0,
        )
        .furniture(Kind::Lamp, (-1.73, -0.905, 0.57), (0.20, 0.20, 0.40), 0.0)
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
        .equipment(Device::Desktop, Kind::DesktopCase, (1.91, -1.04, 0.635), (0.37, 0.32, 0.065), 0.0)
        .equipment(Device::Server, Kind::ServerCase, (2.43, -1.04, 0.635), (0.42, 0.32, 0.058), 0.0)
        .furniture(Kind::Workstation, (2.65, -0.46, 0.65), (1.42, 0.66, 0.11), 90.0)
        .equipment(Device::Monitor, Kind::DeskMonitor, (2.90, -0.36, 0.80), (0.92, 0.076, 0.48), 90.0)
        .furniture(Kind::MonitorStand, (2.80, -0.36, 0.76), (0.22, 0.16, 0.023), 90.0)
        .furniture(Kind::MonitorStand, (2.85, -0.36, 0.78), (0.095, 0.14, 0.078), 90.0)
        .furniture(Kind::DeskMonitor, (2.79, -0.93, 0.77), (0.25, 0.032, 0.16), 127.0)
        .furniture(Kind::MonitorStand, (2.79, -0.93, 0.76), (0.12, 0.10, 0.035), 127.0)
        .device(DeviceId::Heater, Kind::DeskHeater, (2.18, 0.16, 0.0), (0.22, 0.22, 0.33), 90.0)
        .furniture(Kind::Table, (2.39, 0.14, 0.0), (0.055, 0.055, 0.65), 0.0)
        .furniture(Kind::Table, (2.89, 0.14, 0.0), (0.055, 0.055, 0.65), 0.0)
        .furniture(Kind::Palm, (2.61, 0.83, 0.0), (1.30, 1.30, 1.15), 0.0)
        .air_monitor(AirMonitor::Lounge, (2.00, -1.33, 0.90), 0.0)
        .furniture(Kind::DeskSillPlant, (1.78, -1.33, 0.945), (0.24, 0.24, 0.42), 0.0)
        .furniture(Kind::Chair, (2.18, -0.37, 0.0), (0.62, 0.66, 1.30), -86.0)
        .furniture(Kind::DisplayShelf, (0.85, 2.04, 0.0), (0.64, 0.32, 1.90), 0.0)
        .device(DeviceId::Bin(0), Kind::BlueBin, (-0.12, 2.08, 0.0), (0.205, 0.28, 0.57), 0.0)
        .device(DeviceId::Bin(1), Kind::BlackBin, (0.107, 2.08, 0.0), (0.205, 0.28, 0.57), 0.0)
        .sensor(Sensor::Lounge, (sensor + Vec2::Y * 0.09).extend(1.2725), vec3(0.095, 0.12, 0.055))
}

fn kitchen(room: Room) -> Room {
    // The upper cabinets meet in the back corners, and stop 3 cm short of the window.
    let joinery_top = 2.32;
    let upper = |length| (length, 0.30, joinery_top - 1.45);
    room.walls(&[Side::Left, Side::Right, Side::Top])
        .downlights(LightGroup::Kitchen, &[(-0.5, 0.0), (0.7, 0.0)])
        .cut(vec2(1.35, -1.10), vec2(0.42, 1.02))
        .window(vec2(0.3, 1.55), 180.0, 1.4, 1.02)
        .furniture(Kind::Counter, (-1.275, 0.125, 0.0), (2.75, 0.55, 0.9), -90.0)
        // This worktop tucks under the fridge's rounded edge to close the joint.
        .furniture(Kind::Counter, (1.475, 0.7425, 0.0), (1.515, 0.55, 0.9), 90.0)
        .furniture(Kind::KitchenSink, (0.1, 1.225, 0.86), (2.2, 0.55, 0.04), 0.0)
        .furniture(Kind::Cupboard, (-0.86, 1.225, 0.0), (0.28, 0.55, 0.86), 0.0)
        .equipment(Device::Dishwasher, Kind::Dishwasher, (-0.46, 1.225, 0.0), (0.52, 0.55, 0.86), 0.0)
        .furniture(Kind::Cupboard, (0.24, 1.225, 0.0), (0.88, 0.55, 0.86), 0.0)
        .equipment(Device::Washer, Kind::Washer, (0.94, 1.225, 0.0), (0.52, 0.55, 0.86), 0.0)
        .furniture(Kind::KitchenUpper, (-1.40, -0.025, 1.45), upper(2.45), -90.0)
        .furniture(Kind::KitchenUpper, (1.60, 0.6025, 1.45), upper(1.195), 90.0)
        .furniture(Kind::Fridge, (1.475, -0.32, 0.0), (0.65, 0.55, joinery_top), 90.0)
        .furniture(Kind::Oven, (-1.275, 0.125, 0.90), (0.52, 0.47, 0.028), -90.0)
        .equipment(Device::Kettle, Kind::Kettle, (1.38, 0.46, 0.905), (0.21, 0.25, 0.26), 90.0)
        .equipment(Device::Microwave, Kind::Microwave, (1.38, 1.08, 0.905), (0.46, 0.33, 0.30), 45.0)
        .furniture(Kind::KitchenPlant, (-0.66, 1.12, 0.90), (0.29, 0.29, 0.48), 0.0)
        .equipment(Device::AirFryer, Kind::AirFryer, (-1.18, -0.75, 0.905), (0.415, 0.27, 0.325), -90.0)
        .air_monitor(AirMonitor::Kitchen, (-1.18, -1.08, 0.90), -90.0)
        .equipment(Device::Toaster, Kind::Toaster, (1.36, 0.13, 0.905), (0.28, 0.18, 0.18), 90.0)
        .furniture(Kind::KitchenUpper, (-0.99, 1.35, 1.45), upper(1.12), 0.0)
        .furniture(Kind::KitchenUpper, (1.39, 1.35, 1.45), upper(0.72), 0.0)
        .sensor(Sensor::Kitchen, vec3(-1.33, -1.16, joinery_top), vec3(0.095, 0.12, 0.055))
}

#[cfg(test)]
#[cfg(feature = "server")]
mod tests {
    use super::*;
    use crate::render::{geometry::layout, scene::Scene};

    #[test]
    fn rendered_rooms_match_server_footprints() {
        let rooms = rooms();
        let origin = layout::origin(&rooms);
        assert_eq!(origin, RoomId::plan_origin());
        let scene = Scene::new(&rooms, 1_782_043_200.0);
        // Sample throughout the plan, offset from shared zero-width edges.
        for x in -48..48 {
            for y in -28..28 {
                let point = vec2(x as f32 * 0.125 + 0.027, y as f32 * 0.125 + 0.037);
                let displayed = scene.room_at(layout::world(point, origin)).map(|index| RoomId::ALL[index]);
                assert_eq!(displayed, RoomId::at(point), "room differs at {point}");
            }
        }
    }
}
