//! Translate Home Assistant entity snapshots and recorder rows into Lares telemetry.

use super::{HEATER_METER, HEATER_SWITCH, HISTORY_WINDOW, POWER_ENTITY};
use crate::net::{
    AirMetric, AirSensor, Fan, Heater, HistorySample, Light, POWER_BUCKETS, Purifier, Snapshot, TOWER_FAN,
};
use jiff::Timestamp;
use serde_json::Value;
use std::mem;

pub(super) fn apply_history(state: &mut Snapshot, rows: &Value, start: i64) {
    state.power_history = Some(power_buckets(&rows[POWER_ENTITY], start));
    for (sensor, entity) in AirSensor::ENTITIES {
        let mut samples: Vec<_> = recorder_rows(&rows[entity], start)
            .map(|(time, value)| HistorySample {
                time: (time / HISTORY_WINDOW as f64) as f32,
                value: air_reading(sensor, value),
            })
            .collect();
        samples.sort_by(|a, b| a.time.total_cmp(&b.time));
        state.air_reading_mut(sensor).history = Some(samples);
    }
}

fn air_reading(sensor: AirSensor, value: Option<&str>) -> Option<f32> {
    let value = number(value)?;
    let valid = match sensor {
        AirSensor::Purifier(_) | AirSensor::Monitor(_, AirMetric::Particles) => (0.0..5500.0).contains(&value),
        AirSensor::Monitor(_, AirMetric::Humidity) => (0.0..=100.0).contains(&value),
        AirSensor::Monitor(_, AirMetric::Voc | AirMetric::CarbonDioxide) => value >= 0.0,
        AirSensor::Monitor(_, AirMetric::Temperature) => true,
    };
    valid.then_some(value)
}

fn number(value: Option<&str>) -> Option<f32> {
    value?.parse().ok().filter(|value: &f32| value.is_finite())
}

/// Each state with the seconds into the window at which it was reported.
fn recorder_rows(rows: &Value, start: i64) -> impl Iterator<Item = (f64, Option<&str>)> {
    rows.as_array().into_iter().flatten().filter_map(move |row| {
        let timestamp = row["lu"].as_f64().or_else(|| row["lc"].as_f64())?;
        Some(((timestamp - start as f64).clamp(0.0, HISTORY_WINDOW as f64), row["s"].as_str()))
    })
}

/// Average power over each slice of the window, weighted by how long each reading held.
fn power_buckets(rows: &Value, start: i64) -> Vec<Option<f32>> {
    let step = HISTORY_WINDOW as f64 / POWER_BUCKETS as f64;
    let mut bins = [(0.0, 0.0); POWER_BUCKETS];
    let mut rows = recorder_rows(rows, start).filter(|(_, value)| value.is_some()).peekable();
    while let Some((from, watts)) = rows.next() {
        let Some(watts) = number(watts) else { continue };
        let to = rows.peek().map_or(HISTORY_WINDOW as f64, |next| next.0);
        let last = ((to / step).ceil() as usize).min(POWER_BUCKETS);
        for (index, (sum, covered)) in bins.iter_mut().enumerate().take(last).skip((from / step) as usize) {
            let edge = index as f64 * step;
            let duration = to.min(edge + step) - from.max(edge);
            *sum += f64::from(watts) * duration;
            *covered += duration;
        }
    }
    if bins.iter().all(|&(_, covered)| covered <= 0.0) {
        return Vec::new();
    }
    bins.into_iter().map(|(sum, covered)| (covered > 0.0).then(|| (sum / covered) as f32)).collect()
}

fn device_level(power: Option<&str>, on: impl FnOnce() -> Option<f32>) -> Option<f32> {
    match power? {
        "on" => on(),
        "off" => Some(0.0),
        _ => None,
    }
}

fn light(state: &Value) -> Light {
    let attributes = &state["attributes"];
    let dimmable = attributes["supported_color_modes"]
        .as_array()
        .is_none_or(|modes| modes.iter().filter_map(Value::as_str).any(|mode| !matches!(mode, "onoff" | "unknown")));
    let power = state["state"].as_str();
    let level = device_level(power, || {
        if dimmable { attributes["brightness"].as_u64().map(|value| value.min(255) as f32 / 255.0) } else { Some(1.0) }
    });
    let kelvin = attributes["color_temp_kelvin"].as_u64().and_then(|kelvin| u16::try_from(kelvin).ok());
    Light {
        name: attributes["friendly_name"].as_str().map(str::to_owned),
        level,
        awaiting_brightness: power == Some("on") && level.is_none(),
        kelvin: kelvin.filter(|_| matches!(attributes["color_mode"].as_str(), None | Some("color_temp"))),
        rgb: serde_json::from_value(attributes["rgb_color"].clone()).ok(),
        dimmable,
    }
}

pub(super) fn update(message: &Value, state: &mut Snapshot, heater_since: &mut Option<Timestamp>) -> bool {
    let data = &message["event"]["data"];
    message["type"] == "event"
        && message["id"] == 1
        && data["entity_id"].as_str().is_some_and(|id| apply_state(state, id, &data["new_state"], heater_since))
}

/// Returns whether the snapshot changed.
pub(super) fn apply_state(
    snapshot: &mut Snapshot,
    entity: &str,
    state: &Value,
    heater_since: &mut Option<Timestamp>,
) -> bool {
    fn replace<T: Copy + PartialEq>(slot: &mut T, next: T) -> bool {
        mem::replace(slot, next) != next
    }
    if entity.starts_with("light.") {
        let next = (!state.is_null()).then(|| light(state));
        if snapshot.lights.get(entity) == next.as_ref() {
            return false;
        }
        match next {
            Some(next) => snapshot.lights.insert(entity.to_owned(), next),
            None => snapshot.lights.remove(entity),
        };
        return true;
    }
    let value = state["state"].as_str();
    let on = value == Some("on");
    let attributes = &state["attributes"];
    let mut oscillation_changed = false;
    let fan = if entity == TOWER_FAN {
        let oscillating =
            value.filter(|value| matches!(*value, "on" | "off")).and_then(|_| attributes["oscillating"].as_bool());
        oscillation_changed = replace(&mut snapshot.tower_fan_oscillating, oscillating);
        Some(&mut snapshot.tower_fan)
    } else {
        Purifier::from_entity(entity).map(|fan| &mut snapshot.fans[fan as usize])
    };
    if let Some(fan) = fan {
        let level = device_level(value, || attributes["percentage"].as_u64().map(|v| v.min(100) as f32 / 100.0));
        let changed = replace(fan, Fan { level, auto: on && attributes["preset_mode"] == "auto", ..*fan });
        return changed || oscillation_changed;
    }
    if let Some((sensor, _)) = AirSensor::ENTITIES.into_iter().find(|&(_, id)| id == entity) {
        return replace(&mut snapshot.air_reading_mut(sensor).current, air_reading(sensor, value));
    }
    let changed_at = || state["last_changed"].as_str()?.parse::<Timestamp>().ok();
    let reading = match entity {
        "binary_sensor.lounge_starkvind_purifier_table_replace_filter" => {
            return replace(&mut snapshot.fans[0].replace_filter, on);
        }
        "binary_sensor.bedroom_starkvind_purifier_replace_filter" => {
            return replace(&mut snapshot.fans[1].replace_filter, on);
        }
        "sensor.recycling_bin_days" | "sensor.black_bin_days" => {
            let bin = usize::from(entity == "sensor.black_bin_days");
            return replace(&mut snapshot.bin_days[bin], value.and_then(|value| value.parse().ok()));
        }
        HEATER_SWITCH => {
            let changed = snapshot.heater.powered != on;
            if changed {
                snapshot.heater = Heater { powered: on, watts: None };
                *heater_since = if on { changed_at() } else { None };
            }
            return changed;
        }
        // Ignore a reading from before the heater was last switched on.
        HEATER_METER
            if snapshot.heater.powered
                && changed_at().zip(*heater_since).is_none_or(|(reading, powered)| reading >= powered) =>
        {
            &mut snapshot.heater.watts
        }
        POWER_ENTITY => &mut snapshot.energy.watts,
        "sensor.smart_meter_electricity_import_today" => &mut snapshot.energy.today_kwh,
        "sensor.smart_meter_electricity_cost_today" => &mut snapshot.energy.today_gbp,
        _ => return false,
    };
    replace(reading, number(value))
}
