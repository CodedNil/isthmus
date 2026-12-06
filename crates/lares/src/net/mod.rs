//! Light commands and live updates between the Home Assistant bridge and the plan.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env};

#[cfg(feature = "client")]
pub mod client;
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
    #[serde(default)]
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
    #[serde(default)]
    pub energy: EnergyReadings,
    #[serde(default)]
    pub heater: Heater,
    #[serde(default)]
    pub bin_days: BinDays,
    #[serde(default)]
    pub purifiers: [Option<f32>; 2],
    #[serde(default)]
    pub purifier_auto: [bool; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_history: Option<Vec<Option<f32>>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Purifier {
    Lounge,
    Bedroom,
}

impl Purifier {
    pub(crate) const ALL: [Self; 2] = [Self::Lounge, Self::Bedroom];

    pub(crate) const fn entity(self) -> &'static str {
        match self {
            Self::Lounge => "fan.lounge_starkvind_purifier_table_fan",
            Self::Bedroom => "fan.bedroom_starkvind_purifier_fan",
        }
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
            |fan| self.connected && self.purifiers[fan as usize].is_some(),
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
pub(crate) enum Packet {
    Lights(Snapshot),
    Presence {
        tracks: Vec<tracks::Track>,
    },
    #[serde(rename = "light_command")]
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
    #[serde(rename = "brightness")]
    Set(f32),
}

pub fn server_address() -> String {
    env::var("LARES_SERVER_ADDR").unwrap_or_else(|_| "127.0.0.1:8765".to_owned())
}
