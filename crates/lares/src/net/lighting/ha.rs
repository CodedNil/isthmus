//! Home Assistant transport for the lighting policy. Pairing and remote bindings stay in HA.

use super::{Action, Color, Environment, Visit, Zone, readings};
use crate::{
    floor_plan::RoomId,
    net::{Light, Snapshot, radar::Frame, service_command},
};
use jiff::{Timestamp, tz::TimeZone};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, time::Duration};
use tokio::time::Instant;

pub(in crate::net) const SERVICE_EVENTS: u64 = 3;
const EXPECTED_STATE_WINDOW: Duration = Duration::from_secs(2);
const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CONTEXT_LIFETIME: Duration = Duration::from_secs(30);
const RAIN_MAX_AGE: i64 = 24 * 60 * 60;
const RAIN: &str = "sensor.pirateweather_precip_probability_0d";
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
}

impl Group {
    fn current(&self, state: &Snapshot) -> Option<LightState> {
        LightState::from_light(state.lights.get(&self.target)?)
    }
}

pub(in crate::net) struct Lighting {
    floor_origin: [f32; 2],
    timezone: TimeZone,
    groups: [Group; 5],
    conditions: Conditions,
    since: Instant,
    echoes: Echoes,
}

impl Lighting {
    pub(in crate::net) fn new(aliases: &BTreeMap<String, String>) -> io::Result<Self> {
        let timezone = london().map_err(io::Error::other)?;
        let targets =
            Zone::ALL.map(|zone| aliases.get(zone.group()).cloned().unwrap_or_else(|| zone.group().to_owned()));
        if targets.iter().enumerate().any(|(i, target)| {
            let Some(name) = target.strip_prefix("light.") else { return true };
            name.is_empty()
                || !name.bytes().all(|letter| letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == b'_')
                || targets[..i].contains(target)
                || Zone::ALL.into_iter().any(|other| {
                    other as usize != i
                        && (matches_zone(other, target)
                            || group_members(other, &targets[other as usize]).contains(&target.as_str()))
                })
        }) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "auto lights require distinct light entity IDs"));
        }
        Ok(Self {
            floor_origin: RoomId::plan_origin(),
            timezone,
            groups: targets.map(|target| Group { target, visit: Visit::default(), previous: None }),
            conditions: Conditions::default(),
            since: Instant::now(),
            echoes: Echoes::default(),
        })
    }

    pub(in crate::net) fn reconnect(&mut self, conditions: Conditions, state: &Snapshot, now: Instant) {
        self.conditions = conditions;
        self.since = now;
        self.echoes = Echoes::default();
        for group in &mut self.groups {
            let actual = group.current(state);
            group.visit.reconnect();
            // Treat a change during a connection gap as physical control.
            if let Some((before, after)) = group.previous.zip(actual)
                && before.differs(after)
            {
                group.visit.manual(after.on, now);
            }
            group.previous = actual.or(group.previous);
        }
    }

    fn zone(&self, entity: &str) -> Option<Zone> {
        Zone::ALL.into_iter().find(|&zone| {
            let target = &self.groups[zone as usize].target;
            target == entity || matches_zone(zone, entity) || group_members(zone, target).contains(&entity)
        })
    }

    fn intent(&self, zone: Zone, call: &Value, state: &Snapshot) -> Option<bool> {
        intent_power(call, self.groups[zone as usize].current(state).map(|light| light.on))
    }

    pub(in crate::net) fn actions(&mut self, state: &Snapshot, frame: &Frame, now: Instant, mut id: u64) -> Vec<Value> {
        self.flush(now);
        let utc = Timestamp::now();
        let minute = local_minute(utc, &self.timezone);
        let conditions = self.conditions.at(utc);
        let mut output = Vec::new();
        for (zone, reading) in Zone::ALL.into_iter().zip(readings(frame, self.floor_origin, self.since, now)) {
            let group = &mut self.groups[zone as usize];
            let current = group.current(state);
            group.previous = current.or(group.previous);
            let Group { target, visit, .. } = group;
            let action = visit.desired(reading, now, || conditions.turn_on(zone, minute));
            if self.echoes.waiting(zone) {
                continue;
            }
            let retry_members = action
                .filter(|action| visit.attempt.is_some_and(|try_| try_.due(*action, now)))
                .map_or_else(Vec::new, |action| repair_members(zone, target, state, action));
            let actual = if retry_members.is_empty() { current.map(|light| light.on) } else { Some(false) };
            if let Some(action) = visit.drive(action, actual, now) {
                let request = if retry_members.is_empty() {
                    command(id, target, action)
                } else {
                    command(id, retry_members, action)
                };
                self.echoes.sent(id, zone, action.powered(), request_brightness(&request), now);
                output.push(request);
                id += 1;
            }
        }
        output
    }

    pub(in crate::net) fn manual_command(&mut self, command: &Value, state: &Snapshot, now: Instant) {
        if command["domain"] != "light" {
            return;
        }
        let Some(entity) = command["target"]["entity_id"].as_str() else { return };
        let Some(zone) = self.zone(entity) else { return };
        let Some(on) = self.intent(zone, command, state) else { return };
        self.groups[zone as usize].visit.manual(on, now);
        if let Some(id) = command["id"].as_u64() {
            self.echoes.sent(id, zone, on, request_brightness(command), now);
        }
    }

    pub(in crate::net) fn message(&mut self, message: &Value, state: &Snapshot, now: Instant) {
        let event = &message["event"];
        let data = &event["data"];
        match (message["type"].as_str(), message["id"].as_u64()) {
            (Some("result"), _) => self.echoes.result(message, now),
            (Some("event"), Some(1)) => {
                if let Some(entity) = data["entity_id"].as_str() {
                    let new = &data["new_state"];
                    self.conditions.observe(entity, new);
                    if let Some(zone) = Zone::ALL.into_iter().find(|zone| self.groups[*zone as usize].target == entity)
                    {
                        let previous = &mut self.groups[zone as usize].previous;
                        *previous = LightState::from_ha(new).or(*previous);
                        if let Some((on, source)) = state_signal(&data["old_state"], new) {
                            let context = event.get("context").unwrap_or_else(|| &new["context"]);
                            self.echoes.push(zone, on, context, now, source);
                        }
                    }
                }
            }
            (Some("event"), Some(SERVICE_EVENTS)) if data["domain"] == "light" => {
                let target = &data["service_data"]["entity_id"];
                let entities = target.as_array().into_iter().flatten().filter_map(Value::as_str);
                for entity in target.as_str().into_iter().chain(entities) {
                    if let Some(zone) = self.zone(entity)
                        && let Some(on) = self.intent(zone, data, state)
                    {
                        self.echoes.push(zone, on, &event["context"], now, SignalSource::Service);
                    }
                }
            }
            _ => {}
        }
        self.flush(now);
    }

    fn flush(&mut self, now: Instant) {
        self.echoes.apply(now, |zone, on, at| self.groups[zone as usize].visit.manual(on, at));
    }
}

fn london() -> Result<TimeZone, jiff::Error> {
    // Prefer installed tzdata; this matches current GMT/BST rules on minimal images.
    TimeZone::get("Europe/London").or_else(|_| TimeZone::posix("GMT0BST,M3.5.0/1,M10.5.0/2"))
}

fn local_minute(utc: Timestamp, timezone: &TimeZone) -> u16 {
    let local = utc.to_zoned_datetime(timezone.clone());
    local.hour() as u16 * 60 + local.minute() as u16
}

/// These native Zigbee groups do not expose member IDs in HA state. Only
/// use these IDs with the checked installation defaults, never with a custom group.
fn group_members(zone: Zone, target: &str) -> &'static [&'static str] {
    if !matches_zone(zone, target) {
        return &[];
    }
    macro_rules! bulbs {
        ($room:literal; $($suffix:literal),+) => {
            &[$(concat!("light.", $room, "_gu10_light", $suffix)),+]
        };
    }
    match zone {
        Zone::Hall => bulbs!("hall"; "", "_2", "_3", "_4"),
        Zone::Kitchen => bulbs!("kitchen"; "", "_2"),
        Zone::Bedroom => bulbs!("bedroom"; "", "_2", "_8", "_9"),
        Zone::LoungeLeft => {
            const LEFT: &[&str] = bulbs!("lounge_left"; "_3", "_4", "_5", "_6");
            if target == zone.native_group() { &LEFT[..3] } else { LEFT }
        }
        Zone::LoungeRight => bulbs!("lounge_right"; "", "_2", "_3", "_4"),
    }
}

fn repair_members(zone: Zone, target: &str, state: &Snapshot, action: Action) -> Vec<&'static str> {
    let Action::On { brightness, color } = action else { return Vec::new() };
    let expected = (f32::from(brightness) * 255.0 / 100.0).round() as u8;
    group_members(zone, target)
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

fn matches_zone(zone: Zone, entity: &str) -> bool {
    zone.group() == entity || zone.native_group() == entity
}

#[derive(Clone, Copy, Debug)]
struct LightState {
    on: bool,
    brightness: Option<u8>,
}

impl LightState {
    fn from_light(light: &Light) -> Option<Self> {
        let lit = light.level.map(|level| level > 0.0);
        let on = if light.awaiting_brightness { true } else { lit? };
        let brightness = light.level.map(|level| (level * 255.0).round() as u8);
        Some(Self { on, brightness })
    }

    fn from_ha(value: &Value) -> Option<Self> {
        let on = state_power(value)?;
        let brightness = value["attributes"]["brightness"].as_u64().and_then(|value| u8::try_from(value).ok());
        Some(Self { on, brightness })
    }

    fn differs(self, other: Self) -> bool {
        self.on != other.on
            || (self.on && self.brightness.zip(other.brightness).is_some_and(|(a, b)| a.abs_diff(b) > 1))
    }
}

fn request_brightness(call: &Value) -> Option<u8> {
    let data = &call["service_data"];
    data["brightness"]
        .as_u64()
        .and_then(|level| u8::try_from(level).ok())
        .or_else(|| data["brightness_pct"].as_f64().map(|percent| (percent * 255.0 / 100.0).round() as u8))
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

fn state_power(state: &Value) -> Option<bool> {
    match state["state"].as_str()? {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

fn state_signal(old: &Value, new: &Value) -> Option<(bool, SignalSource)> {
    let before = state_power(old)?;
    let on = state_power(new)?;
    if before != on {
        return Some((on, SignalSource::PowerReport));
    }
    let a = old["attributes"]["brightness"].as_u64()?;
    let b = new["attributes"]["brightness"].as_u64()?;
    (on && a.abs_diff(b) > 1).then_some((true, SignalSource::DimmerReport(b.min(255) as u8)))
}

fn command(id: u64, entity: impl Serialize, action: Action) -> Value {
    let Action::On { brightness, color } = action else {
        return service_command(id, "light", entity, "turn_off", None);
    };
    let (key, value) = match color {
        Color::Kelvin(kelvin) => ("color_temp_kelvin", json!(kelvin)),
        Color::RainBlue => ("rgb_color", json!([0, 0, 255])),
    };
    service_command(
        id,
        "light",
        entity,
        "turn_on",
        Some(json!({"brightness_pct": brightness, "transition": 0, (key): value})),
    )
}

#[derive(Clone, Copy, Debug)]
enum SignalSource {
    Service,
    PowerReport,
    DimmerReport(u8),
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
    fn sent(&mut self, id: u64, zone: Zone, on: bool, brightness: Option<u8>, now: Instant) {
        self.pending.insert(id, (zone, now + ACK_TIMEOUT));
        self.expected[zone as usize] = Some((LightState { on, brightness }, now));
    }

    fn result(&mut self, message: &Value, now: Instant) {
        if let Some(id) = message["id"].as_u64()
            && self.pending.remove(&id).is_some()
            && let Some(context) = message["result"]["context"]["id"].as_str()
        {
            self.own.push((context.to_owned(), now + CONTEXT_LIFETIME));
        }
    }

    fn push(&mut self, zone: Zone, on: bool, context: &Value, at: Instant, source: SignalSource) {
        // Generated radio contexts can still echo our expected canonical state, but never erase remote service intent.
        if self.expected[zone as usize].is_some_and(|(target, sent)| {
            on == target.on
                && (sent..sent + EXPECTED_STATE_WINDOW).contains(&at)
                && match source {
                    SignalSource::Service => false,
                    SignalSource::PowerReport => true,
                    SignalSource::DimmerReport(level) => {
                        target.brightness.is_some_and(|wanted| level.abs_diff(wanted) <= 2)
                    }
                }
        }) {
            return;
        }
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
        let modern_fallback = TimeZone::posix("GMT0BST,M3.5.0/1,M10.5.0/2").unwrap();
        for timezone in [london().unwrap(), modern_fallback] {
            for (stamp, minute) in [
                ("2026-03-29T00:59:59Z", 59),
                ("2026-03-29T01:00:00Z", 120),
                ("2026-10-25T00:59:59Z", 119),
                ("2026-10-25T01:00:00Z", 60),
            ] {
                assert_eq!(local_minute(stamp.parse().unwrap(), &timezone), minute, "wrong local time for {stamp}");
            }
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
        let push = |echoes: &mut Echoes, on, id: &str, at, source| echoes.push(zone, on, &json!({"id":id}), at, source);
        echoes.sent(5, zone, true, Some(80), now);
        push(&mut echoes, true, "our-context", now, SignalSource::Service);
        push(&mut echoes, true, "same-state-remote-on", now, SignalSource::Service);
        assert!(drain(&mut echoes, now).is_empty());
        let later = now + Duration::from_millis(250);
        echoes.result(&json!({"id": 5, "result":{"context":{"id":"our-context"}}}), later);
        assert_eq!(drain(&mut echoes, later), [(zone, true, now)]);

        push(&mut echoes, true, "radio-context", later, SignalSource::PowerReport);
        assert!(drain(&mut echoes, later).is_empty());
        push(&mut echoes, true, "radio-dim", later, SignalSource::DimmerReport(81));
        assert!(drain(&mut echoes, later).is_empty());
        push(&mut echoes, false, "different-intent", later, SignalSource::PowerReport);
        assert_eq!(drain(&mut echoes, later), [(zone, false, later)]);

        let after = now + EXPECTED_STATE_WINDOW;
        push(&mut echoes, true, "late-physical", after, SignalSource::PowerReport);
        assert_eq!(drain(&mut echoes, after), [(zone, true, after)]);
    }

    #[test]
    fn noncanonical_lounge_native_group_still_supplies_manual_services() {
        let mut lighting = Lighting::new(&BTreeMap::new()).unwrap();
        let now = Instant::now();
        let display_alias = Zone::LoungeLeft.native_group();
        let mut event = |id, data| {
            lighting.message(
                &json!({"type":"event", "id":id, "event":{"context":{"id":"external"}, "data":data}}),
                &Snapshot::default(),
                now,
            );
            lighting.groups[Zone::LoungeLeft as usize].visit.manual
        };
        assert_eq!(
            event(
                1,
                json!({
                    "entity_id": display_alias, "old_state":{"state":"off"}, "new_state":{"state":"on"}
                })
            ),
            Manual::Auto
        );
        let manual = event(
            SERVICE_EVENTS,
            json!({
                "domain":"light", "service":"turn_on", "service_data":{"entity_id":[display_alias]}
            }),
        );
        assert!(matches!(manual, Manual::OnUntil(_)));
    }

    #[test]
    fn occupied_group_retry_targets_only_the_mismatched_available_bulb() {
        use crate::net::{radar::Coverage, tracks::Track};
        let mut lighting = Lighting::new(&BTreeMap::new()).unwrap();
        let start = Instant::now();
        let mut state = Snapshot::default();
        let off =
            Light { level: Some(0.0), dimmable: true, awaiting_brightness: false, name: None, kelvin: None, rgb: None };
        let group = Zone::Kitchen.group();
        state.lights.insert(group.into(), off.clone());
        lighting.reconnect(Conditions::default(), &state, start);
        let [ox, oy] = lighting.floor_origin;
        let mut frame = Frame {
            tracks: vec![Track { id: 1, position: [-4.2 - ox, oy - 1.5], height: None }],
            seen: vec![start],
            coverage: [Coverage::Tracking(start), Coverage::Empty(start + Duration::from_secs(10)), Coverage::Unknown],
        };
        assert!(lighting.actions(&state, &frame, start, 5).is_empty());
        let arrived = start + Duration::from_millis(400);
        frame.seen[0] = arrived;
        let initial = lighting.actions(&state, &frame, arrived, 5);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0]["target"]["entity_id"], group);
        let level = request_brightness(&initial[0]).unwrap();
        let on = Light { level: Some(f32::from(level) / 255.0), kelvin: Some(3000), ..off.clone() };
        state.lights.insert(group.into(), on.clone());
        state.lights.insert("light.kitchen_gu10_light".into(), on);
        state.lights.insert("light.kitchen_gu10_light_2".into(), off);
        let due = arrived + Duration::from_millis(500);
        let retry = lighting.actions(&state, &frame, due, 6);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0]["target"]["entity_id"], json!(["light.kitchen_gu10_light_2"]));
        assert!(lighting.actions(&state, &frame, due + Duration::from_secs(1), 7).is_empty());
    }

    #[test]
    fn forecast_staleness_uses_last_reported_not_value_change_time() {
        let mut conditions = Conditions::default();
        conditions.observe(
            RAIN,
            &json!({
                "state": "80",
                "last_reported": "2026-12-07T07:30:00Z",
                "last_updated": "2026-12-01T07:00:00Z",
            }),
        );
        assert_eq!(conditions.at("2026-12-07T08:00:00Z".parse().unwrap()).rain, Some(80.0));
        assert_eq!(conditions.at("2026-12-08T08:00:00Z".parse().unwrap()).rain, None);
    }
}
