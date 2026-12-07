//! Home Assistant transport for the lighting policy. Pairing and remote bindings stay in HA.

use super::{Action, Color, Environment, Visit, Zone, history::History, readings};
use crate::{
    floor_plan::RoomId,
    net::{Light, LightTrigger, Snapshot, radar::Frame, server::service_command, tracks::Detection},
};
use glam::Vec2;
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, time::Duration};
use tokio::time::Instant;

pub(in crate::net) const SERVICE_EVENTS: u64 = 3;
const EXPECTED_STATE_WINDOW: Duration = Duration::from_secs(2);
const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CONTEXT_LIFETIME: Duration = Duration::from_secs(30);
const RAIN_MAX_AGE: i64 = 24 * 60 * 60;
const RAIN: &str = "sensor.pirateweather_precip_probability_0d";
const SPARE_LIGHTS: &str = "light.spare_downlights";
const LUX: &str = "sensor.lounge_shelly_presence_gen4_2_illuminance";

#[derive(Default)]
pub(in crate::net) struct Conditions {
    environment: Environment,
    rain_reported: Option<Timestamp>,
}

impl Conditions {
    pub(in crate::net) fn observe(&mut self, entity: &str, state: &Value) {
        let value = state["state"].as_str();
        let number = || value?.parse::<f32>().ok().filter(|value| value.is_finite() && *value >= 0.0);
        match entity {
            "sun.sun" => self.environment.sun_below = value == Some("below_horizon"),
            LUX => self.environment.lounge_lux = number(),
            RAIN => {
                self.environment.rain = number().filter(|&percent| percent <= 100.0);
                self.rain_reported = state["last_reported"].as_str().and_then(|time| time.parse().ok());
            }
            _ => {}
        }
    }

    fn at(&self, ts: Timestamp) -> Environment {
        let fresh = self.rain_reported.is_none_or(|sent| ts.as_second() - sent.as_second() <= RAIN_MAX_AGE);
        Environment { rain: self.environment.rain.filter(|_| fresh), ..self.environment }
    }
}

struct Group {
    target: String,
    visit: Visit,
    previous: Option<LightState>,
    detection: Option<Detection>,
}

impl Group {
    fn current(&self, state: &Snapshot) -> Option<LightState> {
        LightState::from_light(state.lights.get(&self.target)?)
    }

    fn matches(&self, zone: Zone, entity: &str) -> bool {
        let devices = zone.devices();
        self.target == entity
            || devices.target == entity
            || devices.native.is_some_and(|(native, _)| native == entity)
            || devices.members(&self.target).contains(&entity)
    }
}

pub(in crate::net) struct Lighting {
    floor_origin: Vec2,
    timezone: TimeZone,
    groups: [Group; 5],
    conditions: Conditions,
    since: Instant,
    echoes: Echoes,
    history: History,
}

impl Lighting {
    pub(in crate::net) fn new(aliases: &BTreeMap<String, String>) -> io::Result<Self> {
        let timezone = TimeZone::get("Europe/London").map_err(io::Error::other)?;
        let groups = Zone::ALL.map(|zone| Group {
            target: aliases.get(zone.devices().target).cloned().unwrap_or_else(|| zone.devices().target.to_owned()),
            visit: Visit::default(),
            previous: None,
            detection: None,
        });
        for (i, group) in groups.iter().enumerate() {
            let target = &group.target;
            let valid = target.strip_prefix("light.").is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|letter| letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == b'_')
            });
            let overlaps =
                Zone::ALL.into_iter().any(|zone| zone as usize != i && groups[zone as usize].matches(zone, target));
            if !valid || overlaps {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "auto lights require distinct light entity IDs",
                ));
            }
        }
        Ok(Self {
            floor_origin: RoomId::plan_origin(),
            timezone,
            groups,
            conditions: Conditions::default(),
            since: Instant::now(),
            echoes: Echoes::default(),
            history: History::default(),
        })
    }

    pub(in crate::net) fn reconnect(&mut self, conditions: Conditions, state: &Snapshot, now: Instant) {
        self.conditions = conditions;
        self.since = now;
        self.echoes = Echoes::default();
        self.history.reconnect();
        for group in &mut self.groups {
            let actual = group.current(state);
            group.visit.reconnect();
            group.detection = None;
            // Treat a change during a connection gap as physical control.
            if let Some((before, after)) = group.previous.zip(actual)
                && after.change_from(before).is_some()
            {
                group.visit.manual(after.on, now);
            }
            group.previous = actual.or(group.previous);
        }
    }

    fn intent(&self, entity: &str, call: &Value, state: &Snapshot) -> Option<(Zone, bool)> {
        let zone = Zone::ALL.into_iter().find(|zone| self.groups[*zone as usize].matches(*zone, entity))?;
        let actual = state
            .lights
            .get(entity)
            .and_then(LightState::from_light)
            .or_else(|| self.groups[zone as usize].current(state))
            .map(|light| light.on);
        Some((zone, intent_power(call, actual)?))
    }

    pub(in crate::net) fn actions(&mut self, state: &Snapshot, frame: &Frame, now: Instant, mut id: u64) -> Vec<Value> {
        self.flush(now);
        let utc = Timestamp::now();
        let minute = local_minute(utc, &self.timezone);
        let conditions = self.conditions.at(utc);
        let readings = readings(frame, self.floor_origin, self.since, now);
        Zone::ALL
            .into_iter()
            .zip(&mut self.groups)
            .zip(readings)
            .filter_map(|((zone, group), (reading, detection))| {
                group.detection = detection.or(group.detection);
                let current = group.current(state);
                group.previous = current.or(group.previous);
                let action = group.visit.desired(reading, now, || conditions.turn_on(zone, minute))?;
                if self.echoes.waiting(zone) {
                    return None;
                }
                let retry = group.visit.attempt.is_some_and(|try_| try_.due(action, now));
                let failed = if retry { repair_members(zone, &group.target, state, action) } else { Vec::new() };
                let actual = if failed.is_empty() { current.map(|light| light.on) } else { Some(false) };
                group.visit.drive(action, actual, now)?;
                let request = command(id, &group.target, &failed, action);
                self.echoes.expect(zone, action.powered(), &request, now);
                let trigger = LightTrigger::Auto { detection: group.detection };
                self.history.command(zone.devices().target, action.powered(), id, trigger, now);
                id += 1;
                Some(request)
            })
            .collect()
    }

    pub(in crate::net) fn manual_command(&mut self, command: &Value, state: &Snapshot, now: Instant) {
        if command["domain"] != "light" {
            return;
        }
        let Some(entity) = command["target"]["entity_id"].as_str() else { return };
        if let Some((zone, on)) = self.intent(entity, command, state) {
            self.groups[zone as usize].visit.manual(on, now);
            self.echoes.expect(zone, on, command, now);
            if let Some(id) = command["id"].as_u64() {
                self.history.command(zone.devices().target, on, id, LightTrigger::Lares, now);
            }
        } else if entity == state.entity(SPARE_LIGHTS)
            && let (Some(id), Some(on)) = (command["id"].as_u64(), spare_intent(command, state))
        {
            self.history.command(SPARE_LIGHTS, on, id, LightTrigger::Lares, now);
        }
    }

    pub(in crate::net) fn message(&mut self, message: &Value, state: &Snapshot, now: Instant) {
        let event = &message["event"];
        let data = &event["data"];
        match (message["type"].as_str(), message["id"].as_u64()) {
            (Some("result"), _) => {
                self.echoes.result(message, now);
                self.history.result(message);
            }
            (Some("event"), Some(1)) => {
                self.state_event(event, data, now);
                if let Some(entity) = data["entity_id"].as_str() {
                    let group = Zone::ALL
                        .into_iter()
                        .find(|zone| self.groups[*zone as usize].target == entity)
                        .map(|zone| zone.devices().target)
                        .or_else(|| (entity == state.entity(SPARE_LIGHTS)).then_some(SPARE_LIGHTS));
                    if let Some(group) = group {
                        self.history.observe(group, event, now);
                    }
                }
            }
            (Some("event"), Some(SERVICE_EVENTS)) if data["domain"] == "light" => {
                let target = &data["service_data"]["entity_id"];
                let entities = target.as_array().into_iter().flatten().filter_map(Value::as_str);
                for entity in target.as_str().into_iter().chain(entities) {
                    if let Some((zone, on)) = self.intent(entity, data, state) {
                        self.echoes.push(zone, on, &event["context"], now);
                        self.history.external(zone.devices().target, on, &event["context"], now);
                    } else if entity == state.entity(SPARE_LIGHTS)
                        && let Some(on) = spare_intent(data, state)
                    {
                        self.history.external(SPARE_LIGHTS, on, &event["context"], now);
                    }
                }
            }
            _ => {}
        }
        self.flush(now);
    }

    pub(in crate::net) fn history(&mut self, state: &mut Snapshot, now: Instant) -> bool {
        self.history.publish(state, now)
    }

    pub(in crate::net) fn restore_history(&self, state: &mut Snapshot) {
        state.light_history.clone_from(&self.history.entries);
    }

    fn state_event(&mut self, event: &Value, data: &Value, now: Instant) {
        let Some(entity) = data["entity_id"].as_str() else { return };
        let new = &data["new_state"];
        self.conditions.observe(entity, new);
        let Some(zone) = Zone::ALL.into_iter().find(|zone| self.groups[*zone as usize].target == entity) else {
            return;
        };
        let Some(report) = LightState::from_ha(new) else { return };
        self.groups[zone as usize].previous = Some(report.output());
        if let Some(change) = LightState::from_ha(&data["old_state"]).and_then(|old| report.change_from(old)) {
            self.echoes.report(zone, change, event.get("context").unwrap_or_else(|| &new["context"]), now);
        }
    }

    fn flush(&mut self, now: Instant) {
        self.echoes.apply(now, |zone, on, at| self.groups[zone as usize].visit.manual(on, at));
    }
}

fn local_minute(utc: Timestamp, timezone: &TimeZone) -> u16 {
    let local = utc.to_zoned_datetime(timezone.clone());
    local.hour() as u16 * 60 + local.minute() as u16
}

fn repair_members(zone: Zone, target: &str, state: &Snapshot, action: Action) -> Vec<&'static str> {
    let Action::On { brightness, color } = action else { return Vec::new() };
    let expected = u64::from(percent_to_level(f64::from(brightness)));
    zone.devices()
        .members(target)
        .iter()
        .copied()
        .filter(|member| {
            let Some(light) = state.lights.get(*member) else { return false };
            let Some(actual) = LightState::from_light(light) else { return false };
            !actual.on
                || actual.brightness.is_none_or(|level| level.abs_diff(expected) > 2)
                || match color {
                    Color::Kelvin(kelvin) => light.kelvin.is_some_and(|now| now.abs_diff(kelvin) > 100),
                    Color::RainBlue => light.rgb.is_some_and(|[r, g, b]| b <= r.max(g)),
                }
        })
        .collect()
}

#[derive(Clone, Copy)]
struct LightState {
    on: bool,
    brightness: Option<u64>,
}

impl LightState {
    fn from_light(light: &Light) -> Option<Self> {
        Some(Self {
            on: light.awaiting_brightness || light.level? > 0.0,
            brightness: light.level.map(|level| (level * 255.0).round() as u8).map(u64::from),
        })
    }

    fn from_ha(value: &Value) -> Option<Self> {
        let on = match value["state"].as_str()? {
            "on" => true,
            "off" => false,
            _ => return None,
        };
        Some(Self { on, brightness: value["attributes"]["brightness"].as_u64() })
    }

    fn output(self) -> Self {
        Self { brightness: self.brightness.filter(|&level| level <= 255), ..self }
    }

    fn change_from(self, old: Self) -> Option<Self> {
        if self.on != old.on {
            return Some(Self { brightness: None, ..self });
        }
        let (now, before) = self.brightness.zip(old.brightness)?;
        (self.on && now.abs_diff(before) > 1).then_some(Self { brightness: Some(now.min(255)), ..self })
    }
}

fn percent_to_level(percent: f64) -> u8 {
    (percent * 255.0 / 100.0).round() as u8
}

fn request_brightness(call: &Value) -> Option<u8> {
    let data = &call["service_data"];
    data["brightness"]
        .as_u64()
        .and_then(|level| u8::try_from(level).ok())
        .or_else(|| data["brightness_pct"].as_f64().map(percent_to_level))
}

fn spare_intent(call: &Value, state: &Snapshot) -> Option<bool> {
    intent_power(call, state.light(SPARE_LIGHTS).and_then(LightState::from_light).map(|light| light.on))
}

fn intent_power(call: &Value, actual: Option<bool>) -> Option<bool> {
    let data = &call["service_data"];
    match call["service"].as_str()? {
        "turn_on" => Some(!["brightness", "brightness_pct"].into_iter().any(|key| data[key].as_f64() == Some(0.0))),
        "turn_off" => Some(false),
        "toggle" => actual.map(|powered| !powered),
        _ => None,
    }
}

fn command(id: u64, group: &str, members: &[&str], action: Action) -> Value {
    let target = if members.is_empty() { json!(group) } else { json!(members) };
    let data = match action {
        Action::Off => None,
        Action::On { brightness, color } => {
            let (key, value) = match color {
                Color::Kelvin(kelvin) => ("color_temp_kelvin", json!(kelvin)),
                Color::RainBlue => ("rgb_color", json!([0, 0, 255])),
            };
            Some(json!({"brightness_pct": brightness, "transition": 0, (key): value}))
        }
    };
    service_command(id, "light", target, if action.powered() { "turn_on" } else { "turn_off" }, data)
}

struct Signal {
    zone: Zone,
    on: bool,
    context: [Option<String>; 2],
    at: Instant,
}

#[derive(Default)]
struct Echoes {
    pending: BTreeMap<u64, (Zone, Instant)>,
    expected: [Option<(LightState, Instant)>; 5],
    own: Vec<(String, Instant)>,
    signals: Vec<Signal>,
}

impl Echoes {
    fn expect(&mut self, zone: Zone, on: bool, command: &Value, now: Instant) {
        if let Some(id) = command["id"].as_u64() {
            self.pending.insert(id, (zone, now + ACK_TIMEOUT));
            let brightness = request_brightness(command).map(u64::from);
            self.expected[zone as usize] = Some((LightState { on, brightness }, now));
        }
    }

    fn result(&mut self, message: &Value, now: Instant) {
        if let Some(id) = message["id"].as_u64()
            && self.pending.remove(&id).is_some()
            && let Some(context) = message["result"]["context"]["id"].as_str()
        {
            self.own.push((context.to_owned(), now + CONTEXT_LIFETIME));
        }
    }

    fn report(&mut self, zone: Zone, state: LightState, context: &Value, at: Instant) {
        // Match fallback hardware echoes even when the integration invents a new context.
        let matching = self.expected[zone as usize].is_some_and(|(target, sent)| {
            state.on == target.on
                && (sent..sent + EXPECTED_STATE_WINDOW).contains(&at)
                && state
                    .brightness
                    .is_none_or(|level| target.brightness.is_some_and(|wanted| level.abs_diff(wanted) <= 2))
        });
        if !matching {
            self.push(zone, state.on, context, at);
        }
    }

    fn push(&mut self, zone: Zone, on: bool, context: &Value, at: Instant) {
        let context = ["id", "parent_id"].map(|key| context[key].as_str().map(str::to_owned));
        self.signals.push(Signal { zone, on, context, at });
    }

    fn waiting(&self, zone: Zone) -> bool {
        self.signals.iter().any(|signal| signal.zone == zone)
    }

    fn apply(&mut self, now: Instant, mut manual: impl FnMut(Zone, bool, Instant)) {
        self.pending.retain(|_, (_, expires)| *expires > now);
        self.own.retain(|(_, expires)| *expires > now);
        self.signals.retain(|signal| {
            if self.own.iter().any(|(id, _)| signal.context.iter().flatten().any(|context| context == id)) {
                return false;
            }
            // Echoes can precede call_service's result; wait until we can correlate their context.
            if self.pending.values().any(|(zone, _)| *zone == signal.zone) {
                return true;
            }
            manual(signal.zone, signal.on, signal.at);
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::lighting::Manual;

    #[test]
    fn london_wall_clock_uses_both_sides_of_dst_boundary() {
        let timezone = TimeZone::get("Europe/London").unwrap();
        for (stamp, minute) in [
            ("2026-03-29T00:59:59Z", 59),
            ("2026-03-29T01:00:00Z", 120),
            ("2026-10-25T00:59:59Z", 119),
            ("2026-10-25T01:00:00Z", 60),
        ] {
            assert_eq!(local_minute(stamp.parse().unwrap(), &timezone), minute, "wrong local time for {stamp}");
        }
    }

    #[test]
    fn matching_state_fallback_never_discards_an_external_service_intent() {
        let mut echoes = Echoes::default();
        let now = Instant::now();
        let zone = Zone::Hall;
        let drain = |echoes: &mut Echoes, at| {
            let mut drained = Vec::new();
            echoes.apply(at, |zone, on, at| drained.push((zone, on, at)));
            drained
        };
        echoes.expect(zone, true, &json!({"id":5,"service_data":{"brightness":80}}), now);
        for id in ["our-context", "same-state-remote-on"] {
            echoes.push(zone, true, &json!({"id":id}), now);
        }
        assert_eq!(drain(&mut echoes, now), []);
        let later = now + Duration::from_millis(250);
        echoes.result(&json!({"id": 5, "result":{"context":{"id":"our-context"}}}), later);
        assert_eq!(drain(&mut echoes, later), [(zone, true, now)]);

        let after = now + EXPECTED_STATE_WINDOW;
        for (id, at, on, brightness, manual) in [
            ("radio-context", later, true, None, None),
            ("radio-dim", later, true, Some(81), None),
            ("different-intent", later, false, None, Some((zone, false, later))),
            ("late-physical", after, true, None, Some((zone, true, after))),
        ] {
            echoes.report(zone, LightState { on, brightness }, &json!({"id":id}), at);
            assert_eq!(drain(&mut echoes, at), manual.into_iter().collect::<Vec<_>>(), "{id}");
        }
    }

    #[test]
    fn noncanonical_lounge_native_group_still_supplies_manual_services() {
        let mut lighting = Lighting::new(&BTreeMap::new()).unwrap();
        let now = Instant::now();
        let display_alias = Zone::LoungeLeft.devices().native.unwrap().0;
        for (id, data, expected) in [
            (
                1,
                json!({"entity_id":display_alias, "old_state":{"state":"off"}, "new_state":{"state":"on"}}),
                Manual::Auto,
            ),
            (
                SERVICE_EVENTS,
                json!({"domain":"light","service":"turn_on","service_data":{"entity_id":[display_alias]}}),
                Manual::OnUntil(now + super::super::MANUAL_ON),
            ),
        ] {
            let event = json!({"type":"event","id":id,"event":{"context":{"id":"external"},"data":data}});
            lighting.message(&event, &Snapshot::default(), now);
            assert_eq!(lighting.groups[Zone::LoungeLeft as usize].visit.manual, expected);
        }
    }

    #[test]
    fn occupied_group_retry_targets_only_the_mismatched_available_bulb() {
        use crate::net::{
            radar::Coverage,
            tracks::{Sensor, Track},
        };
        let mut lighting = Lighting::new(&BTreeMap::new()).unwrap();
        let start = Instant::now();
        let mut state = Snapshot::default();
        let off =
            Light { level: Some(0.0), dimmable: true, awaiting_brightness: false, name: None, kelvin: None, rgb: None };
        let group = Zone::Kitchen.devices().target;
        state.lights.insert(group.into(), off.clone());
        lighting.reconnect(Conditions::default(), &state, start);
        let origin = lighting.floor_origin;
        let position = Vec2::new(-4.2 - origin.x, origin.y - 1.5);
        let detection = Detection { sensor: Sensor::Kitchen, position };
        let mut frame = Frame {
            tracks: vec![Track { id: 1, position, height: None }],
            seen: vec![(start, detection)],
            coverage: [Coverage::Tracking(start), Coverage::Empty(start + Duration::from_secs(10)), Coverage::Unknown],
        };
        assert_eq!(lighting.actions(&state, &frame, start, 5), Vec::<Value>::new());
        let arrived = start + Duration::from_millis(400);
        frame.seen[0].0 = arrived;
        let initial = lighting.actions(&state, &frame, arrived, 5);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0]["target"]["entity_id"], group);
        let level = request_brightness(&initial[0]).unwrap();
        lighting.message(
            &json!({"id":1, "type":"event", "event":{"context":{"id":"auto"}, "data":{
                "entity_id":group, "old_state":{"state":"off"}, "new_state":{"state":"on", "attributes":{"brightness":level}}
            }}}),
            &state,
            arrived,
        );
        assert!(!lighting.history(&mut state, arrived));
        lighting.message(
            &json!({"id":5, "type":"result", "success":true, "result":{"context":{"id":"auto"}}}),
            &state,
            arrived,
        );
        assert!(lighting.history(&mut state, arrived));
        assert_eq!(state.light_history[group][0].trigger, LightTrigger::Auto { detection: Some(detection) });
        let on = Light { level: Some(f32::from(level) / 255.0), kelvin: Some(3000), ..off.clone() };
        state.lights.insert(group.into(), on.clone());
        state.lights.insert("light.kitchen_gu10_light".into(), on);
        state.lights.insert("light.kitchen_gu10_light_2".into(), off);
        let toggle = json!({"service": "toggle"});
        assert_eq!(lighting.intent("light.kitchen_gu10_light_2", &toggle, &state), Some((Zone::Kitchen, true)));
        assert_eq!(lighting.intent(group, &toggle, &state), Some((Zone::Kitchen, false)));
        let due = arrived + Duration::from_millis(500);
        let retry = lighting.actions(&state, &frame, due, 6);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0]["target"]["entity_id"], json!(["light.kitchen_gu10_light_2"]));
        assert_eq!(lighting.actions(&state, &frame, due + Duration::from_secs(1), 7), Vec::<Value>::new());
    }

    #[test]
    fn forecast_staleness_uses_last_reported_not_value_change_time() {
        let mut conditions = Conditions::default();
        conditions.observe(
            RAIN,
            &json!({
                "state": "80", "last_reported": "2026-12-07T07:30:00Z", "last_updated": "2026-12-01T07:00:00Z",
            }),
        );
        assert_eq!(conditions.at("2026-12-07T08:00:00Z".parse().unwrap()).rain, Some(80.0));
        assert_eq!(conditions.at("2026-12-08T08:00:00Z".parse().unwrap()).rain, None);
    }
}
