//! Project the existing HA cycle helpers and readings into the client snapshot.
use super::event::{EntityState, StateChange, stamp};
use crate::protocol::equipment::{Cycle, Device, Equipment, SERVER_METRICS};
use jiff::Timestamp;
use serde_json::Value;
use std::{collections::BTreeMap, mem};

const CYCLE_HELPERS: [(&str, &str, &str); 2] = [
    ("sensor.washer_dryer_cycle_elapsed", "timer.washer_dryer_cycle_finished", "sensor.washer_dryer_finished_ago"),
    ("sensor.dishwasher_cycle_elapsed", "timer.dishwasher_cycle_finished", "sensor.dishwasher_finished_ago"),
];
const AIR_FRYER: &str = "sensor.air_fryer_map_status";
const AIR_FRYER_FINISHED: &str = "timer.air_fryer_cycle_finished";
const BOOT: &str = "sensor.system_monitor_last_boot";

// The dashboard's live meters usually report every few seconds. Allow quiet periods
// and a missed refresh without keeping a stuck running badge indefinitely.
const LIVE_AGE: i64 = 5 * 60;

#[derive(Default)]
pub(super) struct Readings {
    states: BTreeMap<&'static str, Reading>,
    power_present: [bool; Device::ALL.len()],
}

struct Reading {
    value: String,
    reported: Option<Timestamp>,
    finishes: Option<Timestamp>,
}

impl Readings {
    fn observe(&mut self, entity: &str, state: EntityState<'_>) -> bool {
        let meters = Device::ALL.map(Device::power_entity);
        let meter = meters.iter().position(|&id| id == entity);
        let mut helpers = SERVER_METRICS
            .map(|(id, ..)| id)
            .into_iter()
            .chain(CYCLE_HELPERS.into_iter().flat_map(<[_; 3]>::from))
            .chain([AIR_FRYER, AIR_FRYER_FINISHED, BOOT]);
        let id = if let Some(index) = meter {
            self.power_present[index] = state.exists;
            meters[index]
        } else if let Some(id) = helpers.find(|&id| id == entity) {
            id
        } else {
            return false;
        };
        let Some(value) = state.value else {
            self.states.remove(id);
            return true;
        };
        self.states.insert(id, Reading {
            value: value.to_owned(),
            reported: state.reported,
            finishes: stamp(&state.attributes["finishes_at"]),
        });
        true
    }

    pub(super) fn snapshot(&mut self, states: &[Value]) {
        *self = Self::default();
        for state in states {
            if let Some(id) = state["entity_id"].as_str() {
                self.observe(id, EntityState::read(state));
            }
        }
    }

    pub(super) fn event(&mut self, change: StateChange<'_>) -> bool {
        self.observe(change.entity, change.new)
    }

    fn live(&self, id: &str, now: Timestamp) -> Option<&str> {
        let reading = self.states.get(id)?;
        let age = now.as_second() - reading.reported?.as_second();
        (-60..LIVE_AGE).contains(&age).then_some(&reading.value)
    }

    fn number(&self, id: &str, now: Timestamp) -> Option<f32> {
        self.live(id, now)?.parse().ok().filter(|value: &f32| value.is_finite())
    }

    fn finished(&self, id: &str, now: Timestamp) -> bool {
        self.states.get(id).is_some_and(|timer| timer.value == "active" && timer.finishes.is_some_and(|end| end > now))
    }

    pub(super) fn publish(&self, view: &mut Equipment, now: Timestamp) -> bool {
        let watts = Device::ALL.map(|device| self.number(device.power_entity(), now).filter(|&watts| watts >= 0.0));
        let cycles = [0, 1].map(|index| {
            let (elapsed, timer, ago) = CYCLE_HELPERS[index];
            if let Some(elapsed) = self.live(elapsed, now).filter(|&s| s != "Not timed") {
                return Some(Cycle::Running(elapsed.to_owned()));
            }
            if watts[index].is_some_and(|w| w > 3.0) {
                return Some(Cycle::Active);
            }
            self.finished(timer, now).then(|| {
                let ago = self.live(ago, now).filter(|&s| s != "Not finished");
                Cycle::Finished(ago.map(str::to_owned))
            })
        });
        let [washer, dishwasher] = cycles;
        let fryer = self
            .states
            .get(AIR_FRYER)
            .map(|reading| reading.value.as_str())
            .filter(|&status| {
                if status.starts_with('✓') {
                    self.finished(AIR_FRYER_FINISHED, now)
                } else {
                    status != "Standby" && self.live(AIR_FRYER, now).is_some()
                }
            })
            .map(|status| Cycle::AirFryer(status.to_owned()));
        let metrics = SERVER_METRICS.map(|(id, ..)| self.number(id, now));
        let boot = self
            .states
            .get(BOOT)
            .and_then(|reading| reading.value.parse::<Timestamp>().ok())
            .filter(|&boot| boot <= now)
            .map(Timestamp::as_second);
        let presence_changed = mem::replace(&mut view.power_present, self.power_present) != self.power_present;
        let changed = mem::replace(&mut view.watts, watts) != watts;
        let next = [washer, dishwasher, fryer];
        let cycles_changed = view.cycles != next;
        view.cycles = next;
        let metrics_changed = mem::replace(&mut view.server_metrics, metrics) != metrics;
        let boot_changed = mem::replace(&mut view.server_boot, boot) != boot;
        presence_changed || changed || cycles_changed || metrics_changed || boot_changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    impl Readings {
        fn state(&mut self, entity: &str, value: &Value) -> bool {
            self.observe(entity, EntityState::read(value))
        }
    }

    #[test]
    fn follows_cycle_helper_precedence_and_timer_expiry() {
        let (elapsed, timer, ago) = CYCLE_HELPERS[0];
        let now: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
        let reading = |state| json!({"state": state, "last_reported": now.to_string()});
        let mut source = Readings::default();
        let mut view = Equipment::default();
        source.state(elapsed, &reading("12m elapsed"));
        source.state(Device::Washer.power_entity(), &reading("123"));
        source.state(ago, &reading("✓ Just finished"));
        source.state(timer, &json!({"state": "active", "attributes": {"finishes_at": "2026-01-01T01:02:00Z"}}));
        source.publish(&mut view, now);
        assert_eq!(view.cycles[0], Some(Cycle::Running("12m elapsed".into())));
        source.state(elapsed, &reading("Not timed"));
        source.publish(&mut view, now);
        assert_eq!(view.cycles[0], Some(Cycle::Active));
        source.state(Device::Washer.power_entity(), &reading("unavailable"));
        source.publish(&mut view, now);
        assert_eq!(view.cycles[0], Some(Cycle::Finished(Some("✓ Just finished".into()))));
        source.publish(&mut view, "2026-01-01T01:02:00Z".parse().unwrap());
        assert_eq!(view.cycles[0], None);

        source.state(AIR_FRYER, &reading("15m elapsed"));
        source.publish(&mut view, now);
        assert_eq!(view.cycles[2], Some(Cycle::AirFryer("15m elapsed".into())));
        source.state(AIR_FRYER, &reading("✓ Just finished"));
        source.state(
            AIR_FRYER_FINISHED,
            &json!({"state": "active", "attributes": {"finishes_at": "2026-01-01T01:02:00Z"}}),
        );
        source.publish(&mut view, now);
        assert_eq!(view.cycles[2], Some(Cycle::AirFryer("✓ Just finished".into())));
        source.publish(&mut view, "2026-01-01T01:02:00Z".parse().unwrap());
        assert_eq!(view.cycles[2], None);
    }

    #[test]
    fn missing_unavailable_and_stale_are_distinct_from_zero() {
        let now: Timestamp = "2026-01-01T01:00:00Z".parse().unwrap();
        let mut source = Readings::default();
        let mut view = Equipment::default();
        let id = Device::Desktop.power_entity();
        let index = Device::Desktop as usize;
        assert!(!source.publish(&mut view, now));
        source.state(
            id,
            &json!({"state": "0", "last_updated": "2025-12-31T00:00:00Z", "last_reported": now.to_string()}),
        );
        assert!(source.publish(&mut view, now));
        assert_eq!(view.watts[index], Some(0.0));
        assert!(source.publish(&mut view, "2026-01-01T01:05:00Z".parse().unwrap()));
        assert_eq!(view.watts[index], None);
        for state in ["unknown", "unavailable", "NaN"] {
            source.state(id, &json!({"state": state, "last_reported": now.to_string()}));
            assert!(!source.publish(&mut view, now));
        }
    }
}
