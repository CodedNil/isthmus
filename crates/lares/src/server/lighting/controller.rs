//! Lighting decisions and their attribution. The bridge delivers the calls and reports back what happened.
//! Pairing and remote bindings stay in HA.

use super::{Action, Color, Environment, Manual, Visit, ZONES, history::History, persistence::Store, readings};
use crate::{
    floor_plan::RoomId,
    protocol::{
        LIGHT_HISTORY_LIMIT, Light, LightGroup, LightOverride, LightTrigger, Snapshot, socket::invalid,
        tracks::Detection,
    },
    server::{
        home::Home,
        home_assistant::event::{Call, EntityState, Message, Reply},
        radar::Frame,
    },
};
use glam::Vec2;
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};
use std::{array, collections::BTreeMap, io, mem, path::PathBuf, time::Duration};
use tokio::time::Instant;

const EXPECTED_STATE_WINDOW: Duration = Duration::from_secs(2);
const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const CONTEXT_LIFETIME: Duration = Duration::from_secs(30);
const RAIN_MAX_AGE: i64 = 24 * 60 * 60;
const RAIN: &str = "sensor.pirateweather_precip_probability_0d";
const LUX: &str = "sensor.lounge_shelly_presence_gen4_2_illuminance";

#[derive(Default)]
pub(in crate::server) struct Conditions {
    environment: Environment,
    rain_reported: Option<Timestamp>,
}

impl Conditions {
    pub(in crate::server) fn observe(&mut self, entity: &str, state: EntityState<'_>) {
        let value = state.value;
        let number = || state.number().filter(|value| *value >= 0.0);
        match entity {
            "sun.sun" => self.environment.sun_below = value == Some("below_horizon"),
            LUX => self.environment.lounge_lux = number(),
            RAIN => {
                self.environment.rain = number().filter(|&percent| percent <= 100.0);
                self.rain_reported = state.reported;
            }
            _ => {}
        }
    }

    fn at(&self, ts: Timestamp) -> Environment {
        let fresh = self.rain_reported.is_none_or(|sent| ts.as_second() - sent.as_second() <= RAIN_MAX_AGE);
        Environment { rain: self.environment.rain.filter(|_| fresh), ..self.environment }
    }
}

#[derive(Default)]
struct Group {
    visit: Visit,
    previous: Option<LightState>,
    detection: Option<Detection>,
}

fn current(zone: LightGroup, home: &Home) -> Option<LightState> {
    LightState::from_light(home.lights.get(home.entity(zone))?)
}

/// Whether an entity switches a zone: its group, a native group over some of its bulbs, or one of the bulbs.
fn matches(zone: LightGroup, entity: &str, home: &Home) -> bool {
    let (devices, target) = (zone.devices(), home.entity(zone));
    target == entity
        || devices.target == entity
        || devices.native.is_some_and(|(native, _)| native == entity)
        || devices.members(target).contains(&entity)
}

/// An automatic switch the policy wants made, with the detection that caused it.
#[derive(Debug)]
pub(in crate::server) struct Switch {
    zone: LightGroup,
    action: Action,
    trigger: LightTrigger,
    pub call: Call,
}

pub(in crate::server) struct Lighting {
    floor_origin: Vec2,
    timezone: TimeZone,
    groups: [Group; ZONES.len()],
    conditions: Conditions,
    since: Instant,
    echoes: Echoes,
    history: History,
    store: Option<Store>,
}

impl Lighting {
    pub(in crate::server) fn new(aliases: &BTreeMap<String, String>) -> io::Result<Self> {
        let home = Home::new(aliases);
        for zone in ZONES {
            let target = home.entity(zone);
            let valid = target.strip_prefix("light.").is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|letter| letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == b'_')
            });
            if !valid || ZONES.into_iter().any(|other| other != zone && matches(other, target, &home)) {
                return Err(invalid("auto lights require distinct light entity IDs"));
            }
        }
        Ok(Self {
            floor_origin: RoomId::plan_origin(),
            timezone: TimeZone::get("Europe/London").map_err(io::Error::other)?,
            groups: Default::default(),
            conditions: Conditions::default(),
            since: Instant::now(),
            echoes: Echoes::default(),
            history: History::default(),
            store: None,
        })
    }

    pub(in crate::server) fn load_state(&mut self, path: PathBuf) {
        let Some(store) = Store::open(path) else { return };
        let saved = store.saved();
        for (entries, mut saved) in self.history.entries.iter_mut().zip(saved.history) {
            saved.truncate(LIGHT_HISTORY_LIMIT);
            *entries = saved;
        }
        for (group, saved) in self.groups.iter_mut().zip(saved.overrides) {
            group.visit.manual = store.manual(saved);
            group.visit.managed = matches!(group.visit.manual, Manual::OnUntil(_));
        }
        self.store = Some(store);
    }

    pub(in crate::server) fn persist(&self) {
        if let Some(store) = &self.store {
            store.record(&self.history.entries, self.groups.each_ref().map(|group| group.visit.manual));
        }
    }

    pub(in crate::server) fn reconnect(&mut self, conditions: Conditions, home: &Home, now: Instant) {
        self.conditions = conditions;
        self.since = now;
        self.echoes = Echoes::default();
        self.history.reconnect();
        for (zone, group) in ZONES.into_iter().zip(&mut self.groups) {
            let actual = current(zone, home);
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

    /// The group a light call switches, and whether it leaves it on.
    fn intent(entity: &str, service: &str, data: &Value, home: &Home) -> Option<(LightGroup, bool)> {
        let group = ZONES.into_iter().find(|&zone| matches(zone, entity, home)).or_else(|| home.group(entity))?;
        let actual = home.lights.get(entity).and_then(LightState::from_light).or_else(|| current(group, home));
        Some((group, intent_power(service, data, actual.map(|light| light.on))?))
    }

    /// The switches the rooms need now. Each must be reported back through `sent` once it has an ID.
    pub(in crate::server) fn decide(&mut self, home: &Home, frame: &Frame, now: Instant) -> Vec<Switch> {
        self.flush(now);
        let utc = Timestamp::now();
        let minute = local_minute(utc, &self.timezone);
        let conditions = self.conditions.at(utc);
        let readings = readings(frame, self.floor_origin, self.since, now);
        ZONES
            .into_iter()
            .zip(&mut self.groups)
            .zip(readings)
            .filter_map(|((zone, group), (reading, detection))| {
                group.detection = detection.or(group.detection);
                let current = current(zone, home);
                group.previous = current.or(group.previous);
                let action = group.visit.desired(reading, now, || conditions.turn_on(zone, minute))?;
                if self.echoes.waiting(zone) {
                    return None;
                }
                let retry = group.visit.attempt.is_some_and(|try_| try_.due(action, now));
                let failed = if retry { repair_members(zone, home, action) } else { Vec::new() };
                let actual = if failed.is_empty() { current.map(|light| light.on) } else { Some(false) };
                group.visit.drive(action, actual, now)?;
                let trigger = LightTrigger::Auto { detection: group.detection };
                Some(Switch { zone, action, trigger, call: command(home.entity(zone), &failed, action) })
            })
            .collect()
    }

    /// Records that a decided switch went out as request `id`, so its echoes and result can be matched.
    pub(in crate::server) fn sent(&mut self, switch: &Switch, id: u64, now: Instant) {
        let on = switch.action.powered();
        let brightness = request_brightness(&switch.call.data);
        self.echoes.expect(switch.zone, LightState { on, brightness }, id, now);
        self.history.command(switch.zone, on, id, switch.trigger, now);
    }

    /// Records a call a plan client asked for, sent as request `id`, as a manual override.
    pub(in crate::server) fn manual(&mut self, call: &Call, id: u64, home: &Home, now: Instant) {
        let Some(entity) = call.target.as_str().filter(|_| call.domain == "light") else { return };
        let Some((group, on)) = Self::intent(entity, call.service, &call.data, home) else { return };
        if let Some(zone) = self.groups.get_mut(group as usize) {
            zone.visit.manual(on, now);
            self.echoes.expect(group, LightState { on, brightness: request_brightness(&call.data) }, id, now);
        }
        self.history.command(group, on, id, LightTrigger::Lares, now);
    }

    pub(in crate::server) fn observe(&mut self, message: Message<'_>, home: &Home, now: Instant) {
        match message {
            Message::Reply(reply) => {
                self.echoes.result(reply, now);
                self.history.result(reply);
            }
            Message::State(change) => {
                self.conditions.observe(change.entity, change.new);
                let Some(group) = home.group(change.entity) else { return self.flush(now) };
                self.history.record(group, change, now);
                if let Some(zone) = self.groups.get_mut(group as usize)
                    && let Some(report) = LightState::from_ha(change.new)
                {
                    zone.previous = Some(report.output());
                    if let Some(output) = LightState::from_ha(change.old).and_then(|old| report.change_from(old)) {
                        self.echoes.report(group, output, change.context, now);
                    }
                }
            }
            Message::Service(call) if call.domain == "light" => {
                for entity in call.entities() {
                    let Some((group, on)) = Self::intent(entity, call.service, call.data, home) else { continue };
                    if ZONES.contains(&group) {
                        self.echoes.push(group, on, call.context, now);
                    }
                    self.history.external(group, on, call.context, now);
                }
            }
            Message::Service(_) | Message::Other => {}
        }
        self.flush(now);
    }

    pub(in crate::server) fn publish_overrides(&self, state: &mut Snapshot, now: Instant) -> bool {
        // Indexed by `LightGroup`, whose presence zones come first.
        let next = array::from_fn(|index| match self.groups.get(index).filter(|_| state.connected)?.visit.manual {
            Manual::OnUntil(until) if until > now => Some(LightOverride::On),
            Manual::Off => Some(LightOverride::Off),
            _ => None,
        });
        mem::replace(&mut state.light_overrides, next) != next
    }

    pub(in crate::server) fn history(&mut self, state: &mut Snapshot, now: Instant) -> bool {
        self.history.publish(state, now)
    }

    pub(in crate::server) fn restore_history(&self, state: &mut Snapshot) {
        state.light_history.clone_from(&self.history.entries);
    }

    fn flush(&mut self, now: Instant) {
        self.echoes.apply(now, |zone, on, at| self.groups[zone as usize].visit.manual(on, at));
    }
}

fn local_minute(utc: Timestamp, timezone: &TimeZone) -> u16 {
    let local = utc.to_zoned_datetime(timezone.clone());
    local.hour() as u16 * 60 + local.minute() as u16
}

fn repair_members(zone: LightGroup, home: &Home, action: Action) -> Vec<&'static str> {
    let Action::On { brightness, color } = action else { return Vec::new() };
    let expected = u64::from(percent_to_level(f64::from(brightness)));
    zone.devices()
        .members(home.entity(zone))
        .iter()
        .copied()
        .filter(|member| {
            let Some(light) = home.lights.get(*member) else { return false };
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

    fn from_ha(state: EntityState<'_>) -> Option<Self> {
        Some(Self { on: state.power()?, brightness: state.attributes["brightness"].as_u64() })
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

/// The brightness a light service call asks for, from 0 to 255.
fn request_brightness(data: &Value) -> Option<u64> {
    data["brightness"]
        .as_u64()
        .filter(|&level| level <= 255)
        .or_else(|| data["brightness_pct"].as_f64().map(|percent| u64::from(percent_to_level(percent))))
}

fn intent_power(service: &str, data: &Value, actual: Option<bool>) -> Option<bool> {
    match service {
        "turn_on" => Some(!["brightness", "brightness_pct"].into_iter().any(|key| data[key].as_f64() == Some(0.0))),
        "turn_off" => Some(false),
        "toggle" => actual.map(|powered| !powered),
        _ => None,
    }
}

fn command(group: &str, members: &[&str], action: Action) -> Call {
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
    Call::new("light", target, if action.powered() { "turn_on" } else { "turn_off" }, data)
}

struct Signal {
    zone: LightGroup,
    on: bool,
    context: [Option<String>; 2],
    at: Instant,
}

#[derive(Default)]
struct Echoes {
    pending: BTreeMap<u64, (LightGroup, Instant)>,
    expected: [Option<(LightState, Instant)>; 5],
    own: Vec<(String, Instant)>,
    signals: Vec<Signal>,
}

impl Echoes {
    fn expect(&mut self, zone: LightGroup, target: LightState, id: u64, now: Instant) {
        self.pending.insert(id, (zone, now + ACK_TIMEOUT));
        self.expected[zone as usize] = Some((target, now));
    }

    fn result(&mut self, reply: Reply<'_>, now: Instant) {
        if self.pending.remove(&reply.id).is_some()
            && let Some(context) = reply.context()
        {
            self.own.push((context.to_owned(), now + CONTEXT_LIFETIME));
        }
    }

    fn report(&mut self, zone: LightGroup, state: LightState, context: &Value, at: Instant) {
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

    fn push(&mut self, zone: LightGroup, on: bool, context: &Value, at: Instant) {
        let context = ["id", "parent_id"].map(|key| context[key].as_str().map(str::to_owned));
        self.signals.push(Signal { zone, on, context, at });
    }

    fn waiting(&self, zone: LightGroup) -> bool {
        self.signals.iter().any(|signal| signal.zone == zone)
    }

    fn apply(&mut self, now: Instant, mut manual: impl FnMut(LightGroup, bool, Instant)) {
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
    use crate::server::{home_assistant::event::SERVICE_EVENTS, lighting::Manual};

    fn message(lighting: &mut Lighting, value: &Value, state: &Home, now: Instant) {
        lighting.observe(Message::read(value), state, now);
    }

    /// Delivers each decision as the bridge would, numbering the requests from `id`.
    fn run(lighting: &mut Lighting, state: &Home, frame: &Frame, now: Instant, id: u64) -> Vec<Value> {
        let switches = lighting.decide(state, frame, now);
        (id..)
            .zip(switches)
            .map(|(id, switch)| {
                lighting.sent(&switch, id, now);
                switch.call.request(id)
            })
            .collect()
    }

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
        let zone = LightGroup::Hall;
        let drain = |echoes: &mut Echoes, at| {
            let mut drained = Vec::new();
            echoes.apply(at, |zone, on, at| drained.push((zone, on, at)));
            drained
        };
        echoes.expect(zone, LightState { on: true, brightness: Some(80) }, 5, now);
        for id in ["our-context", "same-state-remote-on"] {
            echoes.push(zone, true, &json!({"id":id}), now);
        }
        assert_eq!(drain(&mut echoes, now), []);
        let later = now + Duration::from_millis(250);
        echoes.result(Reply { id: 5, success: true, result: &json!({"context":{"id":"our-context"}}) }, later);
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
        let display_alias = LightGroup::LoungeLeft.devices().native.unwrap().0;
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
            message(&mut lighting, &event, &Home::default(), now);
            assert_eq!(lighting.groups[LightGroup::LoungeLeft as usize].visit.manual, expected);
        }
    }

    #[test]
    fn occupied_group_retry_targets_only_the_mismatched_available_bulb() {
        use crate::{
            protocol::tracks::{Sensor, Track},
            server::radar::Coverage,
        };
        let mut lighting = Lighting::new(&BTreeMap::new()).unwrap();
        let start = Instant::now();
        let mut state = Home::new(&BTreeMap::new());
        let off = Light { level: Some(0.0), dimmable: true, awaiting_brightness: false, kelvin: None, rgb: None };
        let group = LightGroup::Kitchen.devices().target;
        state.set_light(group, Some(off.clone()));
        lighting.reconnect(Conditions::default(), &state, start);
        let origin = lighting.floor_origin;
        let position = Vec2::new(-4.2 - origin.x, origin.y - 1.5);
        let detection = Detection { sensor: Sensor::Kitchen, position };
        let mut frame = Frame {
            tracks: vec![Track { id: 1, position, height: None }],
            seen: vec![(start, detection)],
            coverage: [Coverage::Tracking(start), Coverage::Empty(start + Duration::from_secs(10)), Coverage::Unknown],
        };
        assert_eq!(run(&mut lighting, &state, &frame, start, 5), Vec::<Value>::new());
        let arrived = start + Duration::from_millis(400);
        frame.seen[0].0 = arrived;
        let initial = run(&mut lighting, &state, &frame, arrived, 5);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0]["target"]["entity_id"], group);
        let level = request_brightness(&initial[0]["service_data"]).unwrap();
        message(
            &mut lighting,
            &json!({"id":1, "type":"event", "event":{"context":{"id":"auto"}, "data":{
                "entity_id":group, "old_state":{"state":"off"}, "new_state":{"state":"on", "attributes":{"brightness":level}}
            }}}),
            &state,
            arrived,
        );
        assert!(!lighting.history(&mut state.snapshot, arrived));
        message(
            &mut lighting,
            &json!({"id":5, "type":"result", "success":true, "result":{"context":{"id":"auto"}}}),
            &state,
            arrived,
        );
        assert!(lighting.history(&mut state.snapshot, arrived));
        assert_eq!(state.snapshot.light_history[LightGroup::Kitchen as usize][0].trigger, LightTrigger::Auto {
            detection: Some(detection)
        });
        let on = Light { level: Some(level as f32 / 255.0), kelvin: Some(3000), ..off };
        state.set_light(group, Some(on.clone()));
        state.set_light("light.kitchen_gu10_light", Some(on));
        state.set_light("light.kitchen_gu10_light_2", Some(off));
        assert_eq!(
            Lighting::intent("light.kitchen_gu10_light_2", "toggle", &Value::Null, &state),
            Some((LightGroup::Kitchen, true))
        );
        assert_eq!(Lighting::intent(group, "toggle", &Value::Null, &state), Some((LightGroup::Kitchen, false)));
        let due = arrived + Duration::from_millis(500);
        let retry = run(&mut lighting, &state, &frame, due, 6);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0]["target"]["entity_id"], json!(["light.kitchen_gu10_light_2"]));
        assert_eq!(run(&mut lighting, &state, &frame, due + Duration::from_secs(1), 7), Vec::<Value>::new());
    }

    #[test]
    fn forecast_staleness_uses_last_reported_not_value_change_time() {
        let mut conditions = Conditions::default();
        conditions.observe(
            RAIN,
            EntityState::read(&json!({
                "state": "80", "last_reported": "2026-12-07T07:30:00Z", "last_updated": "2026-12-01T07:00:00Z",
            })),
        );
        assert_eq!(conditions.at("2026-12-07T08:00:00Z".parse().unwrap()).rain, Some(80.0));
        assert_eq!(conditions.at("2026-12-08T08:00:00Z".parse().unwrap()).rain, None);
    }
}
