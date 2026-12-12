//! Translate Home Assistant entity snapshots and recorder rows into Lares telemetry.

use super::{HEATER_METER, HEATER_SWITCH, HISTORY_WINDOW, POWER_ENTITY, event::EntityState};
use crate::{
    protocol::{
        AirMetric, AirSensor, Door, Fan, Heater, History, HistorySample, Light, POWER_BUCKETS, Purifier, TOWER_FAN,
        equipment::{Device, RECENT_POWER_MINUTES},
    },
    server::home::Home,
};
use jiff::Timestamp;
use serde_json::Value;
use std::mem;

/// The graphs from a recorder response for the window that begins at `start`.
pub(super) fn history(rows: &Value, start: i64) -> History {
    let mut history = History {
        power: Some(power_buckets(&rows[POWER_ENTITY], start, HISTORY_WINDOW, POWER_BUCKETS)),
        ..History::default()
    };
    for device in Device::ALL {
        let (window, buckets) = if Device::SMALL_APPLIANCES.contains(&device) {
            (RECENT_POWER_MINUTES as i64 * 60, RECENT_POWER_MINUTES)
        } else {
            (HISTORY_WINDOW, POWER_BUCKETS)
        };
        let from = start + HISTORY_WINDOW - window;
        history.devices[device as usize] = Some(power_buckets(&rows[device.power_entity()], from, window, buckets));
    }
    for (sensor, entity) in AirSensor::ENTITIES {
        let mut samples: Vec<_> = recorder_rows(&rows[entity], start)
            .map(|(time, value)| HistorySample {
                time: (time / HISTORY_WINDOW as f64).clamp(0.0, 1.0) as f32,
                value: air_reading(sensor, value),
            })
            .collect();
        samples.sort_by(|a, b| a.time.total_cmp(&b.time));
        history.air[sensor.index()] = Some(samples);
    }
    history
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
        Some((timestamp - start as f64, row["s"].as_str()))
    })
}

/// Average power over each slice of the window, weighted by how long each reading held.
fn power_buckets(rows: &Value, start: i64, window: i64, count: usize) -> Vec<Option<f32>> {
    let step = window as f64 / count as f64;
    let mut bins = vec![(0.0, 0.0); count];
    let mut ordered: Vec<_> = recorder_rows(rows, start).collect();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut rows = ordered.into_iter().peekable();
    while let Some((from, watts)) = rows.next() {
        let Some(watts) = number(watts) else { continue };
        let from = from.clamp(0.0, window as f64);
        let to = rows.peek().map_or(window as f64, |next| next.0.clamp(0.0, window as f64));
        let last = ((to / step).ceil() as usize).min(count);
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

fn light(state: EntityState<'_>) -> Light {
    let attributes = state.attributes;
    let dimmable = attributes["supported_color_modes"]
        .as_array()
        .is_none_or(|modes| modes.iter().filter_map(Value::as_str).any(|mode| !matches!(mode, "onoff" | "unknown")));
    let power = state.value;
    let level = device_level(power, || {
        if dimmable { attributes["brightness"].as_u64().map(|value| value.min(255) as f32 / 255.0) } else { Some(1.0) }
    });
    let kelvin = attributes["color_temp_kelvin"].as_u64().and_then(|kelvin| u16::try_from(kelvin).ok());
    Light {
        level,
        awaiting_brightness: power == Some("on") && level.is_none(),
        kelvin: kelvin.filter(|_| matches!(attributes["color_mode"].as_str(), None | Some("color_temp"))),
        rgb: serde_json::from_value(attributes["rgb_color"].clone()).ok(),
        dimmable,
    }
}

/// Returns whether the snapshot that plans see changed.
pub(super) fn apply_state(
    home: &mut Home,
    entity: &str,
    state: EntityState<'_>,
    heater_since: &mut Option<Timestamp>,
) -> bool {
    fn replace<T: Copy + PartialEq>(slot: &mut T, next: T) -> bool {
        mem::replace(slot, next) != next
    }
    if entity.starts_with("light.") {
        return home.set_light(entity, state.exists.then(|| light(state)));
    }
    let snapshot = &mut home.snapshot;
    let value = state.value;
    if let Some(door) = Door::ALL.into_iter().find(|door| door.entity() == entity) {
        return replace(&mut snapshot.doors_open[door as usize], state.power());
    }
    let on = value == Some("on");
    let attributes = state.attributes;
    let mut oscillation_changed = false;
    let fan = if entity == TOWER_FAN {
        let oscillating =
            value.filter(|value| matches!(*value, "on" | "off")).and_then(|_| attributes["oscillating"].as_bool());
        oscillation_changed = replace(&mut snapshot.tower_fan_oscillating, oscillating);
        Some(&mut snapshot.tower_fan)
    } else {
        Purifier::ALL.into_iter().find(|fan| fan.entity() == entity).map(|fan| &mut snapshot.fans[fan as usize])
    };
    if let Some(fan) = fan {
        let level = device_level(value, || attributes["percentage"].as_u64().map(|v| v.min(100) as f32 / 100.0));
        let changed = replace(fan, Fan { level, auto: on && attributes["preset_mode"] == "auto", ..*fan });
        return changed || oscillation_changed;
    }
    if let Some((sensor, _)) = AirSensor::ENTITIES.into_iter().find(|&(_, id)| id == entity) {
        return replace(&mut snapshot.air[sensor.index()], air_reading(sensor, value));
    }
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
                *heater_since = if on { state.changed } else { None };
            }
            return changed;
        }
        // Ignore a reading from before the heater was last switched on.
        HEATER_METER
            if snapshot.heater.powered
                && state.changed.zip(*heater_since).is_none_or(|(reading, powered)| reading >= powered) =>
        {
            &mut snapshot.heater.watts
        }
        POWER_ENTITY => &mut snapshot.energy.watts,
        "sensor.smart_meter_electricity_import_today" => &mut snapshot.energy.today_kwh,
        "sensor.smart_meter_electricity_cost_today" => &mut snapshot.energy.today_gbp,
        _ => return false,
    };
    replace(reading, state.number())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recent_power_uses_last_state_before_window_and_preserves_gaps() {
        let rows = json!([
            {"s": "1200", "lu": 990},
            {"s": "0", "lu": 980},
            {"s": "unavailable", "lu": 1030},
            {"s": "0", "lu": 1120}
        ]);
        assert_eq!(power_buckets(&rows, 1000, 180, 3), vec![Some(1200.0), None, Some(0.0)]);
    }

    #[test]
    fn five_minute_power_averages_are_weighted_and_leave_missing_buckets() {
        let start = 1_800_000_000;
        let rows = json!([
            {"s":"90", "lu":start + 350},
            {"s":"30", "lu":start + 300},
            {"s":"unavailable", "lu":start + 600},
            {"s":"0", "lu":start + 900},
            {"lu":start + 1200},
        ]);
        let buckets = power_buckets(&rows, start, HISTORY_WINDOW, POWER_BUCKETS);
        assert_eq!(buckets.len(), 288);
        assert_eq!(buckets[..5], [None, Some(80.0), None, Some(0.0), None]);
        assert_eq!(power_buckets(&json!([]), start, HISTORY_WINDOW, POWER_BUCKETS), Vec::<Option<f32>>::new());
    }
}
