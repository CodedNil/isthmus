//! Device commands and live updates between the Lares server and the plan.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, io};

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "server")]
mod lighting;
#[cfg(feature = "client")]
pub mod outdoor;
#[cfg(feature = "server")]
mod radar;
#[cfg(feature = "server")]
pub mod server;
pub mod tracks;
mod websocket;

pub const LIGHT_HISTORY_LIMIT: usize = 8;
pub const POWER_BUCKETS: usize = 144;
pub const TOWER_FAN: &str = "fan.tower_fan";
const LOCAL_ADDRESS: &str = "127.0.0.1:8765";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Light {
    pub name: Option<String>,
    pub level: Option<f32>,
    pub awaiting_brightness: bool,
    pub kelvin: Option<u16>,
    pub rgb: Option<[u8; 3]>,
    pub dimmable: bool,
}

/// Everything known about the home, or the default while Home Assistant is out of reach.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Snapshot {
    pub connected: bool,
    pub lights: BTreeMap<String, Light>,
    pub aliases: BTreeMap<String, String>,
    pub energy: EnergyReadings,
    pub heater: Heater,
    /// Days until the blue and black bins are collected.
    pub bin_days: [Option<u16>; 2],
    /// Indexed by `Purifier`.
    pub fans: [Fan; 2],
    /// Purifier readings and the bedroom monitor, in their original wire order.
    pub air: [SensorReading; 6],
    /// Kitchen and lounge readings. Older servers omit this field.
    #[serde(default)]
    pub extra_air: [SensorReading; 8],
    #[serde(default)]
    pub tower_fan: Fan,
    #[serde(default)]
    pub tower_fan_oscillating: Option<bool>,
    pub power_history: Option<Vec<Option<f32>>>,
    #[serde(default)]
    pub light_history: BTreeMap<String, Vec<LightEvent>>,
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

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SensorReading {
    pub current: Option<f32>,
    pub history: Option<Vec<HistorySample>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purifier {
    Lounge,
    Bedroom,
}

impl Purifier {
    pub const ALL: [Self; 2] = [Self::Lounge, Self::Bedroom];

    pub const fn entity(self) -> &'static str {
        match self {
            Self::Lounge => "fan.lounge_starkvind_purifier_table_fan",
            Self::Bedroom => "fan.bedroom_starkvind_purifier_fan",
        }
    }

    pub fn from_entity(entity: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|fan| fan.entity() == entity)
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

    pub fn fan(&self, entity: &str) -> Option<(Fan, u8)> {
        if entity == TOWER_FAN {
            Some((self.tower_fan, 9))
        } else {
            Purifier::from_entity(entity).map(|fan| (self.fans[fan as usize], 10))
        }
    }

    #[cfg(feature = "client")]
    pub fn air_readings(&self) -> impl Iterator<Item = &SensorReading> {
        self.air.iter().chain(&self.extra_air)
    }

    #[cfg(any(feature = "client", test))]
    pub const fn air_reading(&self, sensor: AirSensor) -> &SensorReading {
        let index = sensor.index();
        if index < self.air.len() { &self.air[index] } else { &self.extra_air[index - self.air.len()] }
    }

    #[cfg(feature = "server")]
    const fn air_reading_mut(&mut self, sensor: AirSensor) -> &mut SensorReading {
        let index = sensor.index();
        if index < self.air.len() { &mut self.air[index] } else { &mut self.extra_air[index - self.air.len()] }
    }

    fn entity<'snapshot>(&'snapshot self, group: &'snapshot str) -> &'snapshot str {
        self.aliases.get(group).map_or(group, String::as_str)
    }

    pub fn light(&self, group: &str) -> Option<&Light> {
        self.lights.get(self.entity(group)).filter(|light| light.level.is_some() || light.awaiting_brightness)
    }
}

#[derive(Deserialize, Serialize)]
enum Update<State = Snapshot, Tracks = Vec<tracks::Track>> {
    Snapshot(State),
    Presence(Tracks),
}

#[derive(Debug, Deserialize, Serialize)]
pub enum Command {
    Level(LevelCommand),
    StopHeater,
    SetTowerOscillation(bool),
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LevelCommand {
    pub group: String,
    pub action: LevelAction,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum LevelAction {
    Toggle,
    Auto,
    Set(f32),
}

fn secret(name: &str) -> io::Result<Option<String>> {
    if let Some(path) = env::var_os(format!("{name}_FILE")) {
        let value = fs::read_to_string(path)?.trim().to_owned();
        if value.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name}_FILE is empty")));
        }
        return Ok(Some(value));
    }
    Ok(env::var(name).ok().filter(|value| !value.is_empty()))
}

fn access_token() -> io::Result<Option<String>> {
    let token = secret("LARES_ACCESS_TOKEN")?;
    if token.as_ref().is_some_and(|value| value.len() > 1024 || !value.bytes().all(|b| b.is_ascii_graphic())) {
        return Err(websocket::invalid("invalid Lares access token"));
    }
    Ok(token)
}
