//! Home Assistant transport for the lighting policy. Pairing and remote bindings stay in HA.

use super::{Action, Color, Environment, Visit, Zone, readings};
use crate::{
    floor_plan::RoomId,
    net::{Light, Snapshot, radar::Frame},
};
use jiff::{Timestamp, tz::TimeZone};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    time::Duration,
};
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
    sun_below: bool,
    lux: Option<f32>,
    rain: Option<(f32, Option<Timestamp>)>,
}

impl Conditions {
    pub(in crate::net) fn observe(&mut self, entity: &str, state: &Value) {
        let value = state["state"].as_str();
        let number = || value?.parse::<f32>().ok().filter(|value| value.is_finite() && *value >= 0.0);
        match entity {
            "sun.sun" => self.sun_below = value == Some("below_horizon"),
            LUX => self.lux = number(),
            RAIN => {
                self.rain = number().filter(|&percent| percent <= 100.0).map(|percent| {
                    let reported = state["last_reported"].as_str().and_then(|time| time.parse().ok());
                    (percent, reported)
                });
            }
            _ => {}
        }
    }

    fn at(&self, ts: Timestamp) -> Environment {
        let rain = self
            .rain
            .filter(|&(_, reported)| reported.is_none_or(|sent| ts.as_second() - sent.as_second() <= RAIN_MAX_AGE))
            .map(|(percent, _)| percent);
        Environment { sun_below: self.sun_below, lounge_lux: self.lux, rain }
    }
}

pub(in crate::net) struct Lighting {
    floor_origin: [f32; 2],
    timezone: TimeZone,
    targets: [String; 5],
    visits: [Visit; 5],
    conditions: Conditions,
    since: Instant,
    previous: [Option<LightState>; 5],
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
            targets,
            visits: [Visit::default(); 5],
            conditions: Conditions::default(),
            since: Instant::now(),
            previous: [None; 5],
            echoes: Echoes::default(),
        })
    }

    pub(in crate::net) fn reconnect(&mut self, conditions: Conditions, state: &Snapshot, now: Instant) {
        self.conditions = conditions;
        self.since = now;
        self.echoes = Echoes::default();
        for zone in Zone::ALL {
            let i = zone as usize;
            let actual = self.current(zone, state);
            let visit = &mut self.visits[i];
            visit.reset_evidence();
            visit.occupied = false;
            visit.scene = None;
            visit.attempt = None;
            // Changed during a connection gap? Err on the side of the physical
            // control rather than restoring what Lares last remembered.
            if let (Some(before), Some(after)) = (self.previous[i], actual)
                && before.differs(after)
            {
                visit.manual(after.on, now);
            }
            if actual.is_some() {
                self.previous[i] = actual;
            }
        }
    }

    fn zone(&self, entity: &str) -> Option<Zone> {
        Zone::ALL.into_iter().find(|&zone| {
            let target = &self.targets[zone as usize];
            target == entity || matches_zone(zone, entity) || group_members(zone, target).contains(&entity)
        })
    }

    fn actual(&self, zone: Zone, state: &Snapshot) -> Option<bool> {
        self.current(zone, state).map(|light| light.on)
    }

    fn current(&self, zone: Zone, state: &Snapshot) -> Option<LightState> {
        LightState::from_light(state.lights.get(&self.targets[zone as usize])?)
    }

    pub(in crate::net) fn actions(&mut self, state: &Snapshot, frame: &Frame, now: Instant, mut id: u64) -> Vec<Value> {
        self.flush(now);
        let utc = Timestamp::now();
        let minute = local_minute(utc, &self.timezone);
        let conditions = self.conditions.at(utc);
        let mut output = Vec::new();
        for (zone, reading) in Zone::ALL.into_iter().zip(readings(frame, self.floor_origin, now)) {
            let i = zone as usize;
            let current = self.current(zone, state);
            if current.is_some() {
                self.previous[i] = current;
            }
            let actual = current.map(|light| light.on);
            // Never debounce entry using a position that predated this link.
            let reading = if matches!(reading, super::Reading::Occupied(seen) if seen < self.since) {
                super::Reading::Unknown
            } else {
                reading
            };
            let visit = &mut self.visits[i];
            let action = visit.desired(reading, now, || conditions.turn_on(zone, minute));
            if self.echoes.waiting(zone) {
                continue;
            }
            let target = &self.targets[i];
            let mismatched = match (action, visit.attempt) {
                (Some(on @ Action::On { .. }), Some(attempt))
                    if attempt.action == on && !attempt.retry && now >= attempt.next_at =>
                {
                    group_members(zone, target)
                        .iter()
                        .copied()
                        .filter(|member| state.lights.get(*member).is_some_and(|light| needs_repair(light, on)))
                        .collect::<Vec<_>>()
                }
                _ => Vec::new(),
            };
            let evidence = if mismatched.is_empty() { actual } else { Some(false) };
            if let Some((action, retry)) = visit.drive(action, evidence, now) {
                let request = if retry && !mismatched.is_empty() {
                    command(id, &mismatched, action)
                } else {
                    command(id, target, action)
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
        let Some(on) = intent_power(command, self.actual(zone, state)) else { return };
        self.visits[zone as usize].manual(on, now);
        if let Some(id) = command["id"].as_u64() {
            self.echoes.sent(id, zone, on, request_brightness(command), now);
        }
    }

    pub(in crate::net) fn message(&mut self, message: &Value, state: &Snapshot, now: Instant) {
        if message["type"] == "result" {
            self.echoes.result(message, now);
        } else if message["type"] == "event" {
            let event = &message["event"];
            let data = &event["data"];
            match message["id"].as_u64() {
                Some(1) => {
                    if let Some(entity) = data["entity_id"].as_str() {
                        self.conditions.observe(entity, &data["new_state"]);
                        if let Some(zone) = self.zone(entity)
                            && self.targets[zone as usize] == entity
                        {
                            let new = &data["new_state"];
                            let old = &data["old_state"];
                            if let Some(actual) = LightState::from_ha(new) {
                                self.previous[zone as usize] = Some(actual);
                            }
                            let context = event.get("context").unwrap_or_else(|| &new["context"]);
                            if let Some((on, source)) = state_signal(old, new) {
                                self.echoes.push(Signal::new(zone, on, context, now, source));
                            }
                        }
                    }
                }
                Some(SERVICE_EVENTS) if data["domain"] == "light" => {
                    let target = &data["service_data"]["entity_id"];
                    let direct = target.as_str().into_iter();
                    let list = target.as_array().into_iter().flatten().filter_map(Value::as_str);
                    for entity in direct.chain(list) {
                        if let Some(zone) = self.zone(entity)
                            && let Some(on) = intent_power(data, self.actual(zone, state))
                        {
                            self.echoes.push(Signal::new(zone, on, &event["context"], now, SignalSource::Service));
                        }
                    }
                }
                _ => {}
            }
        }
        self.flush(now);
    }

    fn flush(&mut self, now: Instant) {
        for (zone, on, at) in self.echoes.drain(now) {
            self.visits[zone as usize].manual(on, at);
        }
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
    match zone {
        Zone::Hall => {
            &["light.hall_gu10_light", "light.hall_gu10_light_2", "light.hall_gu10_light_3", "light.hall_gu10_light_4"]
        }
        Zone::Kitchen => &["light.kitchen_gu10_light", "light.kitchen_gu10_light_2"],
        Zone::Bedroom => &[
            "light.bedroom_gu10_light",
            "light.bedroom_gu10_light_2",
            "light.bedroom_gu10_light_8",
            "light.bedroom_gu10_light_9",
        ],
        Zone::LoungeLeft if target == zone.native_group() => {
            &["light.lounge_left_gu10_light_3", "light.lounge_left_gu10_light_4", "light.lounge_left_gu10_light_5"]
        }
        Zone::LoungeLeft => &[
            "light.lounge_left_gu10_light_3",
            "light.lounge_left_gu10_light_4",
            "light.lounge_left_gu10_light_5",
            "light.lounge_left_gu10_light_6",
        ],
        Zone::LoungeRight => &[
            "light.lounge_right_gu10_light",
            "light.lounge_right_gu10_light_2",
            "light.lounge_right_gu10_light_3",
            "light.lounge_right_gu10_light_4",
        ],
    }
}

fn needs_repair(light: &Light, action: Action) -> bool {
    let Action::On { brightness, color } = action else { return false };
    let Some(actual) = LightState::from_light(light) else { return false };
    let expected = (f32::from(brightness) * 255.0 / 100.0).round() as u8;
    !actual.on
        || actual.brightness.is_none_or(|level| level.abs_diff(expected) > 2)
        || match color {
            Color::Kelvin(kelvin) => light.kelvin.is_some_and(|now| now.abs_diff(kelvin) > 100),
            Color::RainBlue => light.rgb.is_some_and(|[r, g, b]| b <= r.max(g)),
        }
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
        let on = match value["state"].as_str()? {
            "on" => true,
            "off" => false,
            _ => return None,
        };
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

fn state_signal(old: &Value, new: &Value) -> Option<(bool, SignalSource)> {
    let before = old["state"].as_str()?;
    let after = new["state"].as_str()?;
    if !matches!(before, "on" | "off") || !matches!(after, "on" | "off") {
        return None;
    }
    if before != after {
        return Some((after == "on", SignalSource::PowerReport));
    }
    let a = old["attributes"]["brightness"].as_u64()?;
    let b = new["attributes"]["brightness"].as_u64()?;
    (after == "on" && a.abs_diff(b) > 1).then_some((true, SignalSource::DimmerReport(b.min(255) as u8)))
}

fn command(id: u64, entity: impl Serialize, action: Action) -> Value {
    let mut msg = json!({
        "id": id, "type": "call_service", "domain": "light", "target": {"entity_id": entity},
        "service": if action.powered() { "turn_on" } else { "turn_off" },
    });
    if let Action::On { brightness, color } = action {
        let mut data = json!({"brightness_pct": brightness, "transition": 0});
        match color {
            Color::Kelvin(kelvin) => data["color_temp_kelvin"] = json!(kelvin),
            Color::RainBlue => data["rgb_color"] = json!([0, 0, 255]),
        }
        msg["service_data"] = data;
    }
    msg
}

#[derive(Clone, Copy, Debug)]
enum SignalSource {
    Service,
    PowerReport,
    DimmerReport(u8),
}

#[derive(Debug)]
struct Signal {
    zone: Zone,
    on: bool,
    context: Option<String>,
    parent: Option<String>,
    at: Instant,
    source: SignalSource,
}

impl Signal {
    fn new(zone: Zone, on: bool, context: &Value, at: Instant, source: SignalSource) -> Self {
        Self {
            zone,
            on,
            context: context["id"].as_str().map(str::to_owned),
            parent: context["parent_id"].as_str().map(str::to_owned),
            at,
            source,
        }
    }
}

#[derive(Debug)]
struct Pending {
    zone: Zone,
    expires: Instant,
}

#[derive(Clone, Copy)]
struct ExpectedState {
    on: bool,
    brightness: Option<u8>,
    sent: Instant,
}

impl ExpectedState {
    fn matches(self, signal: &Signal) -> bool {
        self.on == signal.on
            && signal.at.saturating_duration_since(self.sent) < EXPECTED_STATE_WINDOW
            && signal.at >= self.sent
            && match signal.source {
                SignalSource::Service => false,
                SignalSource::PowerReport => true,
                SignalSource::DimmerReport(level) => self.brightness.is_some_and(|target| level.abs_diff(target) <= 2),
            }
    }
}

#[derive(Default)]
struct Echoes {
    pending: BTreeMap<u64, Pending>,
    expected: [Option<ExpectedState>; 5],
    own: VecDeque<(String, Instant)>,
    signals: VecDeque<Signal>,
}

impl Echoes {
    fn sent(&mut self, id: u64, zone: Zone, on: bool, brightness: Option<u8>, now: Instant) {
        self.pending.insert(id, Pending { zone, expires: now + ACK_TIMEOUT });
        self.expected[zone as usize] = Some(ExpectedState { on, brightness, sent: now });
    }

    fn result(&mut self, message: &Value, now: Instant) {
        if let Some(id) = message["id"].as_u64()
            && self.pending.remove(&id).is_some()
            && let Some(context) = message["result"]["context"]["id"].as_str()
        {
            self.own.push_back((context.to_owned(), now + CONTEXT_LIFETIME));
        }
    }

    fn push(&mut self, signal: Signal) {
        // A radio acknowledgment can arrive with an integration-generated
        // context. This fallback covers only the expected canonical state,
        // never an external service call, even one that changes no state.
        if !self.expected[signal.zone as usize].is_some_and(|expected| expected.matches(&signal)) {
            self.signals.push_back(signal);
        }
    }

    fn waiting(&self, zone: Zone) -> bool {
        self.signals.iter().any(|signal| signal.zone == zone)
    }

    fn drain(&mut self, now: Instant) -> Vec<(Zone, bool, Instant)> {
        self.pending.retain(|_, pending| pending.expires > now);
        self.own.retain(|(_, expires)| *expires > now);
        let mut overrides = Vec::new();
        self.signals.retain(|signal| {
            if self.own.iter().any(|(id, _)| signal.context.as_ref() == Some(id) || signal.parent.as_ref() == Some(id))
            {
                return false;
            }
            if self.pending.values().any(|pending| pending.zone == signal.zone) {
                // HA may deliver the event before call_service's result tells us its context.
                return true;
            }
            overrides.push((signal.zone, signal.on, signal.at));
            false
        });
        overrides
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
        echoes.sent(5, zone, true, Some(80), now);
        let service = |id, at| Signal::new(zone, true, &json!({"id":id}), at, SignalSource::Service);
        echoes.push(service("our-context", now));
        echoes.push(service("same-state-remote-on", now));
        assert!(echoes.drain(now).is_empty());
        let later = now + Duration::from_millis(250);
        echoes.result(&json!({"id": 5, "result":{"context":{"id":"our-context"}}}), later);
        // The physical switch call is captured even though the lamp was already turning on.
        assert_eq!(echoes.drain(later), [(zone, true, now)]);

        echoes.push(Signal::new(zone, true, &json!({"id":"radio-context"}), later, SignalSource::PowerReport));
        assert!(echoes.drain(later).is_empty());
        echoes.push(Signal::new(zone, true, &json!({"id":"radio-dim"}), later, SignalSource::DimmerReport(81)));
        assert!(echoes.drain(later).is_empty());
        echoes.push(Signal::new(zone, false, &json!({"id":"different-intent"}), later, SignalSource::PowerReport));
        assert_eq!(echoes.drain(later), [(zone, false, later)]);

        let after = now + EXPECTED_STATE_WINDOW;
        echoes.push(Signal::new(zone, true, &json!({"id":"late-physical"}), after, SignalSource::PowerReport));
        assert_eq!(echoes.drain(after), [(zone, true, after)]);
    }

    #[test]
    fn noncanonical_lounge_native_group_still_supplies_manual_services() {
        let mut lighting = Lighting::new(&BTreeMap::new()).unwrap();
        let now = Instant::now();
        let display_alias = Zone::LoungeLeft.native_group();
        lighting.message(
            &json!({
                "type": "event", "id": 1, "event": { "data": {
                    "entity_id": display_alias,
                    "old_state": {"state":"off"}, "new_state": {"state":"on"}
                }},
            }),
            &Snapshot::default(),
            now,
        );
        assert_eq!(lighting.visits[Zone::LoungeLeft as usize].manual, Manual::Auto);
        lighting.message(
            &json!({
                "type": "event", "id": SERVICE_EVENTS, "event": {"context": {"id": "external"}, "data": {
                    "domain": "light", "service": "turn_on", "service_data": {"entity_id": [display_alias]},
                }},
            }),
            &Snapshot::default(),
            now,
        );
        assert!(matches!(lighting.visits[Zone::LoungeLeft as usize].manual, Manual::OnUntil(_)));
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
