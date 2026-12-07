//! Device commands and live updates between the Lares server and the plan.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, io};

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "server")]
mod lighting;
#[cfg(feature = "client")]
pub(crate) mod outdoor;
#[cfg(feature = "server")]
mod radar;
#[cfg(feature = "server")]
pub mod server;
pub(crate) mod tracks;
mod websocket;

pub(crate) const POWER_BUCKETS: usize = 144;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Light {
    pub name: Option<String>,
    pub level: Option<f32>,
    pub awaiting_brightness: bool,
    pub kelvin: Option<u16>,
    pub rgb: Option<[u8; 3]>,
    pub dimmable: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Snapshot {
    pub connected: bool,
    pub lights: BTreeMap<String, Light>,
    pub aliases: BTreeMap<String, String>,
    pub energy: EnergyReadings,
    pub heater: Heater,
    pub bin_days: BinDays,
    pub purifiers: [Option<f32>; 2],
    pub purifier_auto: [bool; 2],
    pub particulates: [Particulates; 2],
    pub bedroom_air: [SensorReading; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_history: Option<Vec<Option<f32>>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Particulates {
    pub current: Option<f32>,
    pub replace_filter: bool,
    pub history: Option<Vec<HistorySample>>,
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

#[derive(Clone, Copy)]
pub(crate) enum AirMetric {
    Particles,
    Temperature,
    Humidity,
    Voc,
}

impl AirMetric {
    pub(crate) const ALL: [Self; 4] = [Self::Particles, Self::Temperature, Self::Humidity, Self::Voc];

    #[cfg(feature = "server")]
    pub(crate) const fn entity(self) -> &'static str {
        match self {
            Self::Particles => "sensor.vindstyrka_air_sensor_bedroom_pm2_5",
            Self::Temperature => "sensor.vindstyrka_air_sensor_bedroom_temperature",
            Self::Humidity => "sensor.vindstyrka_air_sensor_bedroom_humidity",
            Self::Voc => "sensor.vindstyrka_air_sensor_bedroom_voc_index",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purifier {
    Lounge,
    Bedroom,
}

impl Purifier {
    pub(crate) const ALL: [Self; 2] = [Self::Lounge, Self::Bedroom];
    const ENTITIES: [(&'static str, &'static str, &'static str); 2] = [
        (
            "fan.lounge_starkvind_purifier_table_fan",
            "sensor.lounge_starkvind_purifier_table_pm2_5",
            "binary_sensor.lounge_starkvind_purifier_table_replace_filter",
        ),
        (
            "fan.bedroom_starkvind_purifier_fan",
            "sensor.bedroom_starkvind_purifier_pm2_5",
            "binary_sensor.bedroom_starkvind_purifier_replace_filter",
        ),
    ];

    pub(crate) const fn entity(self) -> &'static str {
        Self::ENTITIES[self as usize].0
    }

    #[cfg(feature = "server")]
    pub(crate) const fn pm_entity(self) -> &'static str {
        Self::ENTITIES[self as usize].1
    }

    #[cfg(feature = "server")]
    pub(crate) const fn filter_entity(self) -> &'static str {
        Self::ENTITIES[self as usize].2
    }

    pub(crate) fn from_entity(entity: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|fan| fan.entity() == entity)
    }

    pub(crate) fn snap(level: f32) -> f32 {
        (level * 10.0).round() / 10.0
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct BinDays {
    pub blue: Option<u16>,
    pub black: Option<u16>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Heater {
    pub powered: bool,
    pub watts: Option<f32>,
}

impl Heater {
    pub(crate) fn heating(self) -> bool {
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
    pub(crate) fn adjustable(&self, entity: &str) -> bool {
        Purifier::from_entity(entity).map_or_else(
            || self.light(entity).is_some(),
            |fan| self.connected && (self.purifier_auto[fan as usize] || self.purifiers[fan as usize].is_some()),
        )
    }

    fn entity<'snapshot>(&'snapshot self, group: &'snapshot str) -> &'snapshot str {
        self.aliases.get(group).map_or(group, String::as_str)
    }

    pub(crate) fn light(&self, group: &str) -> Option<&Light> {
        self.lights
            .get(self.entity(group))
            .filter(|light| self.connected && (light.level.is_some() || light.awaiting_brightness))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Update<State = Snapshot, Tracks = Vec<tracks::Track>> {
    Snapshot(State),
    Presence { tracks: Tracks },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Command {
    LevelCommand(LevelCommand),
    StopHeater,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct LevelCommand {
    pub group: String,
    pub action: LevelAction,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LevelAction {
    Toggle,
    Auto,
    Set(f32),
}

const LOCAL_ADDRESS: &str = "127.0.0.1:8765";

pub fn server_address() -> String {
    env::var("LARES_SERVER_ADDR").unwrap_or_else(|_| LOCAL_ADDRESS.to_owned())
}

#[cfg(feature = "server")]
pub fn listen_address() -> String {
    env::var("LARES_LISTEN_ADDR").unwrap_or_else(|_| LOCAL_ADDRESS.to_owned())
}

fn secret(name: &str) -> io::Result<Option<String>> {
    if let Some(path) = env::var_os(format!("{name}_FILE")) {
        let value = fs::read_to_string(path)?;
        let value = value.trim();
        return if value.is_empty() {
            Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name}_FILE is empty")))
        } else {
            Ok(Some(value.to_owned()))
        };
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

#[cfg(feature = "server")]
fn service_command(
    id: u64,
    domain: &str,
    entity: impl Serialize,
    service: &str,
    data: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut command = serde_json::json!({
        "id": id, "type": "call_service", "domain": domain, "service": service,
        "target": {"entity_id": entity},
    });
    if let Some(data) = data {
        command["service_data"] = data;
    }
    command
}
