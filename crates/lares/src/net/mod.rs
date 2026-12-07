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

pub const POWER_BUCKETS: usize = 144;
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
    /// Indexed by `AirSensor`.
    pub air: [SensorReading; 6],
    pub power_history: Option<Vec<Option<f32>>>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Fan {
    pub level: Option<f32>,
    pub auto: bool,
    pub replace_filter: bool,
}

impl Fan {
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

/// The particle sensor in each purifier, in `Purifier` order, then the bedroom air monitor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AirSensor {
    LoungePurifier,
    BedroomPurifier,
    Particles,
    Temperature,
    Humidity,
    Voc,
}

#[cfg(feature = "server")]
impl AirSensor {
    const ALL: [(Self, &str); 6] = [
        (Self::LoungePurifier, "sensor.lounge_starkvind_purifier_table_pm2_5"),
        (Self::BedroomPurifier, "sensor.bedroom_starkvind_purifier_pm2_5"),
        (Self::Particles, "sensor.vindstyrka_air_sensor_bedroom_pm2_5"),
        (Self::Temperature, "sensor.vindstyrka_air_sensor_bedroom_temperature"),
        (Self::Humidity, "sensor.vindstyrka_air_sensor_bedroom_humidity"),
        (Self::Voc, "sensor.vindstyrka_air_sensor_bedroom_voc_index"),
    ];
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

    #[cfg(feature = "client")]
    pub const fn sensor(self) -> AirSensor {
        match self {
            Self::Lounge => AirSensor::LoungePurifier,
            Self::Bedroom => AirSensor::BedroomPurifier,
        }
    }

    pub fn from_entity(entity: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|fan| fan.entity() == entity)
    }

    pub fn snap(level: f32) -> f32 {
        (level * 10.0).round() / 10.0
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
