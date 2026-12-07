//! Translate Home Assistant entity snapshots and recorder rows into Lares telemetry.

use super::{HEATER_METER, HEATER_SWITCH, HISTORY_WINDOW, POWER_ENTITY};
use crate::net::{AirMetric, HistorySample, Light, POWER_BUCKETS, Purifier, Snapshot};
use jiff::Timestamp;
use serde_json::Value;
use std::mem;

pub(super) fn apply_history(state: &mut Snapshot, rows: &Value, start: i64) {
    state.power_history = Some(power_buckets(&rows[POWER_ENTITY], start));
    for (fan, reading) in Purifier::ALL.into_iter().zip(&mut state.particulates) {
        reading.history = Some(history_samples(&rows[fan.pm_entity()], start, pm_reading));
    }
    for (metric, reading) in AirMetric::ALL.into_iter().zip(&mut state.bedroom_air) {
        reading.history = Some(history_samples(&rows[metric.entity()], start, |value| air_reading(metric, value)));
    }
}

fn replace<T: Copy + PartialEq>(slot: &mut T, next: T) -> bool {
    mem::replace(slot, next) != next
}

fn history_samples(rows: &Value, start: i64, parse: impl Fn(Option<&str>) -> Option<f32>) -> Vec<HistorySample> {
    let mut samples: Vec<_> = recorder_rows(rows)
        .map(|(timestamp, value)| HistorySample {
            time: ((timestamp - start as f64) / HISTORY_WINDOW as f64).clamp(0.0, 1.0) as f32,
            value: parse(value),
        })
        .collect();
    samples.sort_by(|a, b| a.time.total_cmp(&b.time));
    samples
}

fn pm_reading(value: Option<&str>) -> Option<f32> {
    air_reading(AirMetric::Particles, value)
}

fn air_reading(metric: AirMetric, value: Option<&str>) -> Option<f32> {
    let value: f32 = value?.parse().ok()?;
    let valid = match metric {
        AirMetric::Particles => (0.0..5500.0).contains(&value),
        AirMetric::Humidity => (0.0..=100.0).contains(&value),
        AirMetric::Voc => value.is_finite() && value >= 0.0,
        AirMetric::Temperature => value.is_finite(),
    };
    valid.then_some(value)
}

fn recorder_rows(rows: &Value) -> impl Iterator<Item = (f64, Option<&str>)> {
    rows.as_array().into_iter().flatten().filter_map(|row| {
        let timestamp = row["lu"].as_f64().or_else(|| row["lc"].as_f64())?;
        Some((timestamp, row["s"].as_str()))
    })
}

fn power_buckets(rows: &Value, start: i64) -> Vec<Option<f32>> {
    let step = HISTORY_WINDOW as f64 / POWER_BUCKETS as f64;
    let start = start as f64;
    let mut bins = [(0.0, 0.0); POWER_BUCKETS];
    let mut rows = recorder_rows(rows)
        .filter_map(|(timestamp, value)| {
            let watts = value?.parse::<f64>().ok().filter(|watts| watts.is_finite());
            Some(((timestamp - start).clamp(0.0, HISTORY_WINDOW as f64), watts))
        })
        .peekable();
    while let Some((from, watts)) = rows.next() {
        let Some(watts) = watts else { continue };
        let to = rows.peek().map_or(HISTORY_WINDOW as f64, |next| next.0);
        let first = (from / step) as usize;
        let last = ((to / step).ceil() as usize).min(POWER_BUCKETS);
        for (index, (sum, covered)) in bins.iter_mut().enumerate().take(last).skip(first) {
            let edge = index as f64 * step;
            let duration = to.min(edge + step) - from.max(edge);
            *sum += watts * duration;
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
    let kelvin = matches!(attributes["color_mode"].as_str(), None | Some("color_temp"))
        .then(|| u16::try_from(attributes["color_temp_kelvin"].as_u64()?).ok())
        .flatten();
    Light {
        name: attributes["friendly_name"].as_str().map(str::to_owned),
        level,
        awaiting_brightness: power == Some("on") && level.is_none(),
        kelvin,
        rgb: serde_json::from_value(attributes["rgb_color"].clone()).ok(),
        dimmable,
    }
}

pub(super) fn update(message: &Value, state: &mut Snapshot, heater_since: &mut Option<Timestamp>) -> bool {
    if message["type"] != "event" || message["id"] != 1 {
        return false;
    }
    let data = &message["event"]["data"];
    data["entity_id"].as_str().is_some_and(|id| apply_state(state, id, &data["new_state"], heater_since))
}

fn last_changed(state: &Value) -> Option<Timestamp> {
    state["last_changed"].as_str()?.parse().ok()
}

pub(super) fn apply_state(
    snapshot: &mut Snapshot,
    entity: &str,
    state: &Value,
    heater_since: &mut Option<Timestamp>,
) -> bool {
    if entity.starts_with("light.") {
        if state.is_null() {
            return snapshot.lights.remove(entity).is_some();
        }
        let next = light(state);
        if snapshot.lights.get(entity) == Some(&next) {
            return false;
        }
        snapshot.lights.insert(entity.to_owned(), next);
        return true;
    }

    let value = state["state"].as_str();
    if let Some(fan) = Purifier::from_entity(entity) {
        let auto = value == Some("on") && state["attributes"]["preset_mode"] == "auto";
        let level =
            device_level(value, || state["attributes"]["percentage"].as_u64().map(|v| v.min(100) as f32 / 100.0));
        let speed_changed = replace(&mut snapshot.purifiers[fan as usize], level);
        let preset_changed = replace(&mut snapshot.purifier_auto[fan as usize], auto);
        return speed_changed || preset_changed;
    }
    for fan in Purifier::ALL {
        let reading = &mut snapshot.particulates[fan as usize];
        if entity == fan.pm_entity() {
            return replace(&mut reading.current, pm_reading(value));
        }
        if entity == fan.filter_entity() {
            return replace(&mut reading.replace_filter, value == Some("on"));
        }
    }
    if let Some(metric) = AirMetric::ALL.into_iter().find(|metric| metric.entity() == entity) {
        return replace(&mut snapshot.bedroom_air[metric as usize].current, air_reading(metric, value));
    }
    let bin = match entity {
        "sensor.recycling_bin_days" => Some(&mut snapshot.bin_days.blue),
        "sensor.black_bin_days" => Some(&mut snapshot.bin_days.black),
        _ => None,
    };
    if let Some(days) = bin {
        return replace(days, value.and_then(|value| value.parse().ok()));
    }
    if entity == HEATER_SWITCH {
        let powered = value == Some("on");
        let changed = replace(&mut snapshot.heater.powered, powered);
        if changed {
            *heater_since = if powered { last_changed(state) } else { None };
            snapshot.heater.watts = None;
        }
        return changed;
    }
    let reading = match entity {
        HEATER_METER
            if snapshot.heater.powered
                && last_changed(state).zip(*heater_since).is_none_or(|(reading, on)| reading >= on) =>
        {
            &mut snapshot.heater.watts
        }
        POWER_ENTITY => &mut snapshot.energy.watts,
        "sensor.smart_meter_electricity_import_today" => &mut snapshot.energy.today_kwh,
        "sensor.smart_meter_electricity_cost_today" => &mut snapshot.energy.today_gbp,
        _ => return false,
    };
    let next = value.and_then(|value| value.parse::<f32>().ok()).filter(|value| value.is_finite());
    mem::replace(reading, next).map(f32::to_bits) != next.map(f32::to_bits)
}
