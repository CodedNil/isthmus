//! Device commands and live updates between the Lares server and the plan, sent as postcard frames.
use equipment::{Device, Equipment, PowerSeries};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io;

pub mod calibration;
pub mod equipment;
pub mod socket;
pub mod tracks;

pub const LIGHT_HISTORY_LIMIT: usize = 8;
#[cfg(feature = "server")]
pub const POWER_ENTITY: &str = "sensor.smart_meter_electricity_power";
#[cfg(feature = "server")]
pub const POWER_BUCKETS: usize = 24 * 60 / 5;
#[cfg(feature = "server")]
pub const TOWER_FAN: &str = "fan.tower_fan";

pub fn encode(value: &impl Serialize) -> io::Result<Vec<u8>> {
    postcard::to_stdvec(value).map_err(io::Error::other)
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    let (value, remaining) =
        postcard::take_from_bytes(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if !remaining.is_empty() {
        return Err(socket::invalid("unexpected trailing Postcard data"));
    }
    Ok(value)
}

/// The Home Assistant light groups on the plan. The first five follow presence.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum LightGroup {
    Hall,
    Kitchen,
    LoungeLeft,
    LoungeRight,
    Bedroom,
    Spare,
}

impl LightGroup {
    pub const ALL: [Self; 6] =
        [Self::Hall, Self::Kitchen, Self::LoungeLeft, Self::LoungeRight, Self::Bedroom, Self::Spare];

    #[cfg(feature = "client")]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hall => "Hall lights",
            Self::Kitchen => "Kitchen lights",
            Self::LoungeLeft => "Lounge lights, left",
            Self::LoungeRight => "Lounge lights, right",
            Self::Bedroom => "Bedroom lights",
            Self::Spare => "Spare room lights",
        }
    }

    /// The group's default Home Assistant entity, which `LARES_LIGHT_MAP` can replace.
    #[cfg(feature = "server")]
    pub const fn entity(self) -> &'static str {
        match self {
            Self::Hall => "light.hall_downlights",
            Self::Kitchen => "light.kitchen_downlights",
            Self::LoungeLeft => "light.lounge_left_downlights",
            Self::LoungeRight => "light.lounge_right_downlights",
            Self::Bedroom => "light.bedroom_downlights",
            Self::Spare => "light.spare_downlights",
        }
    }
}

/// Doors with Home Assistant contact sensors, in snapshot order.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Door {
    Entrance,
    Bedroom,
    Bathroom,
    Ensuite,
}

impl Door {
    pub const ALL: [Self; 4] = [Self::Entrance, Self::Bedroom, Self::Bathroom, Self::Ensuite];

    #[cfg(feature = "server")]
    pub const fn entity(self) -> &'static str {
        match self {
            Self::Entrance => "binary_sensor.hall_parasoll_door_sensor_opening",
            Self::Bedroom => "binary_sensor.myggbett_door_window_sensor",
            Self::Bathroom => "binary_sensor.bathroom_parasoll_door_sensor_opening_2",
            Self::Ensuite => "binary_sensor.ensuite_parasoll_door_opening",
        }
    }
}

/// Every device the plan shows: what commands address, and what each interactive object stands for.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum DeviceId {
    Equipment(Device),
    Purifier(Purifier),
    AirMonitor(AirMonitor),
    TowerFan,
    Heater,
    /// Indexes `Snapshot::bin_days`.
    Bin(u8),
    Light(LightGroup),
    Door(Door),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum LightOverride {
    On,
    Off,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Light {
    pub level: Option<f32>,
    pub awaiting_brightness: bool,
    pub kelvin: Option<u16>,
    pub rgb: Option<[u8; 3]>,
    pub dimmable: bool,
}

/// Everything live about the home, or the default while Home Assistant is out of reach.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Snapshot {
    pub connected: bool,
    /// Indexed by `LightGroup`, and present only while Home Assistant reports the group.
    pub lights: [Option<Light>; LightGroup::ALL.len()],
    pub energy: EnergyReadings,
    pub heater: Heater,
    /// Days until the blue and black bins are collected.
    pub bin_days: [Option<u16>; 2],
    /// Indexed by `Purifier`.
    pub fans: [Fan; 2],
    pub tower_fan: Fan,
    pub tower_fan_oscillating: Option<bool>,
    /// Current readings, indexed by `AirSensor::index`.
    pub air: [Option<f32>; AirSensor::COUNT],
    /// Indexed by `LightGroup`.
    pub light_overrides: [Option<LightOverride>; LightGroup::ALL.len()],
    pub equipment: Equipment,
    /// The latest confirmed switches first, indexed by `LightGroup`.
    pub light_history: [Vec<LightEvent>; LightGroup::ALL.len()],
    /// Contact states in `Door` order.
    pub doors_open: [Option<bool>; Door::ALL.len()],
}

/// Recorder graphs, which change only every few minutes and so travel apart from the live snapshot.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct History {
    pub power: PowerSeries,
    pub devices: [PowerSeries; Device::ALL.len()],
    /// Indexed by `AirSensor::index`.
    pub air: [Option<Vec<HistorySample>>; AirSensor::COUNT],
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct LightEvent {
    pub time: i64,
    pub on: bool,
    pub trigger: LightTrigger,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum LightTrigger {
    Auto { detection: Option<tracks::Detection> },
    Remote,
    HomeAssistant,
    Lares,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Fan {
    pub level: Option<f32>,
    pub auto: bool,
    pub replace_filter: bool,
}

impl Fan {
    #[cfg(feature = "client")]
    pub fn snap(level: f32, steps: u8) -> f32 {
        let steps = f32::from(steps);
        (level * steps).round() / steps
    }

    pub fn running(self) -> bool {
        self.auto || self.level.is_some_and(|level| level > 0.0)
    }

    pub const fn available(self) -> bool {
        self.auto || self.level.is_some()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct HistorySample {
    pub time: f32,
    pub value: Option<f32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum AirMonitor {
    Bedroom,
    Kitchen,
    Lounge,
}

impl AirMonitor {
    pub const ALL: [Self; 3] = [Self::Bedroom, Self::Kitchen, Self::Lounge];
}

#[derive(Clone, Copy)]
pub enum AirMetric {
    Particles,
    Temperature,
    Humidity,
    Voc,
    CarbonDioxide,
}

#[derive(Clone, Copy)]
pub enum AirSensor {
    Purifier(Purifier),
    Monitor(AirMonitor, AirMetric),
}

impl AirSensor {
    pub const COUNT: usize = 2 + 4 * AirMonitor::ALL.len();
    #[cfg(feature = "server")]
    pub const ENTITIES: [(Self, &str); Self::COUNT] = {
        use AirMetric::{CarbonDioxide, Humidity, Particles, Temperature, Voc};
        use AirMonitor::{Bedroom, Kitchen, Lounge};
        use AirSensor::Monitor;
        [
            (Self::Purifier(Purifier::Lounge), "sensor.lounge_starkvind_purifier_table_pm2_5"),
            (Self::Purifier(Purifier::Bedroom), "sensor.bedroom_starkvind_purifier_pm2_5"),
            (Monitor(Bedroom, Particles), "sensor.vindstyrka_air_sensor_bedroom_pm2_5"),
            (Monitor(Bedroom, Temperature), "sensor.vindstyrka_air_sensor_bedroom_temperature"),
            (Monitor(Bedroom, Humidity), "sensor.vindstyrka_air_sensor_bedroom_humidity"),
            (Monitor(Bedroom, Voc), "sensor.vindstyrka_air_sensor_bedroom_voc_index"),
            (Monitor(Kitchen, Particles), "sensor.vindstyrka_air_sensor_kitchen_pm2_5"),
            (Monitor(Kitchen, Temperature), "sensor.vindstyrka_air_sensor_kitchen_temperature"),
            (Monitor(Kitchen, Humidity), "sensor.vindstyrka_air_sensor_kitchen_humidity"),
            (Monitor(Kitchen, Voc), "sensor.vindstyrka_air_sensor_kitchen_voc_index"),
            (Monitor(Lounge, Particles), "sensor.alpstuga_air_quality_monitor_pm2_5"),
            (Monitor(Lounge, Temperature), "sensor.alpstuga_air_quality_monitor_temperature"),
            (Monitor(Lounge, Humidity), "sensor.alpstuga_air_quality_monitor_humidity"),
            (Monitor(Lounge, CarbonDioxide), "sensor.alpstuga_air_quality_monitor_carbon_dioxide"),
        ]
    };

    pub const fn index(self) -> usize {
        match self {
            Self::Purifier(room) => room as usize,
            Self::Monitor(room, metric) => {
                2 + room as usize * 4
                    + match metric {
                        AirMetric::CarbonDioxide => AirMetric::Voc as usize,
                        _ => metric as usize,
                    }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Purifier {
    Lounge,
    Bedroom,
}

impl Purifier {
    pub const ALL: [Self; 2] = [Self::Lounge, Self::Bedroom];

    #[cfg(feature = "server")]
    pub const fn entity(self) -> &'static str {
        match self {
            Self::Lounge => "fan.lounge_starkvind_purifier_table_fan",
            Self::Bedroom => "fan.bedroom_starkvind_purifier_fan",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Heater {
    pub powered: bool,
    pub watts: Option<f32>,
}

impl Heater {
    pub fn heating(self) -> bool {
        self.powered && self.watts.is_some_and(|watts| watts >= 20.0)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct EnergyReadings {
    pub watts: Option<f32>,
    pub today_kwh: Option<f32>,
    pub today_gbp: Option<f32>,
}

impl Snapshot {
    pub fn tower_oscillation(&self) -> Option<bool> {
        self.tower_fan_oscillating.filter(|_| self.tower_fan.running())
    }

    /// A fan's state and how many speeds it has.
    pub const fn fan(&self, device: DeviceId) -> Option<(Fan, u8)> {
        match device {
            DeviceId::TowerFan => Some((self.tower_fan, 9)),
            DeviceId::Purifier(fan) => Some((self.fans[fan as usize], 10)),
            _ => None,
        }
    }

    pub const fn light(&self, group: LightGroup) -> Option<&Light> {
        self.lights[group as usize].as_ref()
    }

    /// Whether a level command for the device can do anything now.
    pub fn controllable(&self, device: DeviceId) -> bool {
        match device {
            DeviceId::Light(group) => self.light(group).is_some(),
            _ => self.fan(device).is_some_and(|(fan, _)| fan.available()),
        }
    }

    #[cfg(any(feature = "client", test))]
    pub const fn air(&self, sensor: AirSensor) -> Option<f32> {
        self.air[sensor.index()]
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum Update<State = Snapshot, Graphs = History, Tracks = Vec<tracks::Track>> {
    Snapshot(State),
    History(Graphs),
    Presence(Tracks, calibration::Readiness, Option<tracks::PresenceTiming>),
    Calibration(calibration::Status),
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub enum Command {
    /// Applies to a light group, a purifier, or the tower fan.
    Level(DeviceId, LevelAction),
    StopHeater,
    SetTowerOscillation(bool),
    Calibration(calibration::Action),
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum LevelAction {
    Toggle,
    Auto,
    Set(f32),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postcard_round_trips_and_stays_compact() {
        let mut snapshot = Snapshot {
            connected: true,
            doors_open: [Some(false), Some(true), None, Some(false)],
            ..Snapshot::default()
        };
        snapshot.lights[LightGroup::Kitchen as usize] =
            Some(Light { level: Some(0.5), awaiting_brightness: false, kelvin: Some(2700), rgb: None, dimmable: true });
        let mut bytes = encode(&Update::<_, History, Vec<tracks::Track>>::Snapshot(&snapshot)).unwrap();
        assert!(bytes.len() < 160, "{} bytes", bytes.len());
        let Update::Snapshot(decoded) = decode::<Update>(&bytes).unwrap() else { panic!("expected a snapshot") };
        assert_eq!(decoded, snapshot);
        bytes.push(0);
        assert_eq!(decode::<Update>(&bytes).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let command = Command::Level(DeviceId::Light(LightGroup::Spare), LevelAction::Set(0.25));
        assert_eq!(decode::<Command>(&encode(&command).unwrap()).unwrap(), command);
    }
}
