//! Home Assistant connection, telemetry and device commands.
use super::{
    home::Home,
    lighting::controller::{Conditions, Lighting},
    radar::Frame,
};
use crate::protocol::{
    AirSensor, Command, DeviceId, History, LevelAction, POWER_ENTITY, TOWER_FAN,
    equipment::Device,
    socket::{Socket, invalid, secret},
};
use event::{Call, EntityState, Message, SERVICE_EVENTS, STATE_EVENTS};
use jiff::Timestamp;
use readings::apply_state;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, fs, io, mem, path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout},
};
use tracing::{info, warn};

mod equipment;
pub(super) mod event;
mod readings;

const HA_URL: &str = "ws://192.168.0.235:5020/api/websocket";
pub(super) const TIMEOUT: Duration = Duration::from_secs(10);
const HEATER_SWITCH: &str = "switch.desk_heater_switch_2";
const HEATER_METER: &str = "sensor.desk_heater_power_2";
const HEATER_CYCLE: Duration = Duration::from_millis(500);
const HISTORY_WINDOW: i64 = 24 * 60 * 60;

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

pub(super) struct Config {
    url: String,
    token: String,
    pub(super) aliases: BTreeMap<String, String>,
}

impl Config {
    pub(super) fn load() -> io::Result<Option<Self>> {
        let path = env::var_os("LARES_ENV_FILE").map_or_else(
            || {
                let local = PathBuf::from("crates/lares/.env");
                if local.is_file() { local } else { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".env") }
            },
            PathBuf::from,
        );
        let contents = fs::read_to_string(path).unwrap_or_default();
        let value = |name: &str| {
            let stored = || {
                contents.lines().find_map(|line| {
                    let (key, value) = line.trim().split_once('=')?;
                    (key.trim() == name).then(|| value.trim().trim_matches(['"', '\'']).to_owned())
                })
            };
            env::var(name).ok().or_else(stored).filter(|value| !value.is_empty())
        };
        let Some(token) = secret("HA_ACCESS_TOKEN")?.or_else(|| value("HA_ACCESS_TOKEN")) else { return Ok(None) };
        let aliases = value("LARES_LIGHT_MAP").and_then(|raw| {
            let parsed = serde_json::from_str(&raw).ok();
            if parsed.is_none() {
                warn!("LARES_LIGHT_MAP must be a JSON object mapping Lares groups to Home Assistant light IDs");
            }
            parsed
        });
        let url = value("HA_WS_URL").unwrap_or_else(|| HA_URL.to_owned());
        Ok(Some(Self { url, token, aliases: aliases.unwrap_or_default() }))
    }
}

/// An authenticated Home Assistant connection, which numbers each request after the last.
struct Bridge {
    socket: Socket,
    next_id: u64,
    heater_since: Option<Timestamp>,
    equipment: equipment::Readings,
}

impl Bridge {
    async fn send(&mut self, request: Value) -> io::Result<u64> {
        timeout(TIMEOUT, self.socket.json(&request)).await??;
        let id = self.next_id;
        self.next_id += 1;
        Ok(id)
    }

    async fn receive(&mut self) -> io::Result<Value> {
        timeout(TIMEOUT, self.socket.receive()).await?
    }

    /// Sends a setup request and waits for its result, keeping the events that overtake it.
    async fn request(&mut self, mut request: Value, buffered: &mut Vec<Value>) -> io::Result<Option<Value>> {
        request["id"] = self.next_id.into();
        let id = self.send(request).await?;
        timeout(TIMEOUT, async {
            loop {
                let mut message = self.receive().await?;
                if message["type"] == "result" && message["id"] == id {
                    return Ok((message["success"] == true).then(|| message["result"].take()));
                }
                if message["type"] == "event" {
                    buffered.push(message);
                }
            }
        })
        .await?
    }

    async fn authenticate(config: &Config) -> io::Result<Self> {
        if !config.url.starts_with("ws://") {
            return Err(invalid("HA_WS_URL must use ws://"));
        }
        let socket = timeout(TIMEOUT, Socket::connect(&config.url, None)).await??;
        let mut bridge = Self { socket, next_id: 0, heater_since: None, equipment: equipment::Readings::default() };
        if bridge.receive().await?["type"] != "auth_required" {
            return Err(invalid("Home Assistant did not request authentication"));
        }
        // Authentication carries no ID, so the subscriptions below start from one.
        bridge.send(json!({"type": "auth", "access_token": config.token})).await?;
        if bridge.receive().await?["type"] != "auth_ok" {
            return Err(denied("Home Assistant rejected authentication"));
        }
        Ok(bridge)
    }

    async fn open(config: &Config, lighting: &mut Lighting) -> io::Result<(Self, Home)> {
        let mut bridge = Self::authenticate(config).await?;
        let mut buffered = Vec::new();
        debug_assert_eq!(bridge.next_id, STATE_EVENTS, "state events are the first subscription");
        let subscribed = bridge.request(subscribe_events("state_changed"), &mut buffered).await?;
        subscribed.ok_or_else(|| invalid("Home Assistant rejected the state subscription"))?;
        let items = &bridge.states(&mut buffered).await?;
        debug_assert_eq!(bridge.next_id, SERVICE_EVENTS, "service events follow the state snapshot");
        bridge.request(subscribe_events("call_service"), &mut buffered).await?.ok_or_else(|| {
            denied("Home Assistant rejected the service event subscription; HA_ACCESS_TOKEN must belong to an admin")
        })?;
        let mut home = Home::new(&config.aliases);
        home.snapshot.connected = true;
        lighting.restore_history(&mut home.snapshot);
        bridge.equipment.snapshot(items);
        let mut conditions = Conditions::default();
        // The heater's meter reading only counts once its switch is known to be on.
        let (switch, others): (Vec<_>, Vec<_>) = items.iter().partition(|item| item["entity_id"] == HEATER_SWITCH);
        for item in switch.into_iter().chain(others) {
            if let Some(entity) = item["entity_id"].as_str() {
                let item = EntityState::read(item);
                apply_state(&mut home, entity, item, &mut bridge.heater_since);
                conditions.observe(entity, item);
            }
        }
        let events: Vec<_> = buffered.iter().map(Message::read).collect();
        for change in events.iter().filter_map(|message| message.state()) {
            apply_state(&mut home, change.entity, change.new, &mut bridge.heater_since);
            bridge.equipment.event(change);
        }
        lighting.reconnect(conditions, &home, Instant::now());
        for message in events {
            lighting.observe(message, &home, Instant::now());
        }
        lighting.history(&mut home.snapshot, Instant::now());
        lighting.publish_overrides(&mut home.snapshot, Instant::now());
        bridge.equipment.publish(&mut home.snapshot.equipment, Timestamp::now());
        Ok((bridge, home))
    }

    async fn states(&mut self, buffered: &mut Vec<Value>) -> io::Result<Vec<Value>> {
        let states = self.request(json!({"type": "get_states"}), buffered).await?;
        match states.ok_or_else(|| invalid("Home Assistant rejected the state snapshot"))? {
            Value::Array(states) => Ok(states),
            _ => Err(invalid("invalid Home Assistant state snapshot")),
        }
    }

    /// Asks for the last day of readings, returning the request's ID and when the window starts.
    async fn request_history(&mut self) -> io::Result<(u64, i64)> {
        let end = Timestamp::now().as_second();
        let start = end - HISTORY_WINDOW;
        let [from, to] = [start, end].map(|second| Timestamp::from_second(second).map(|time| time.to_string()));
        let entities: Vec<_> = AirSensor::ENTITIES
            .iter()
            .map(|(_, entity)| *entity)
            .chain([POWER_ENTITY])
            .chain(Device::ALL.map(Device::power_entity))
            .collect();
        let request = json!({
            "id": self.next_id, "type": "history/history_during_period", "entity_ids": entities,
            "start_time": from.map_err(io::Error::other)?, "end_time": to.map_err(io::Error::other)?,
            "minimal_response": true, "no_attributes": true, "significant_changes_only": false
        });
        Ok((self.send(request).await?, start))
    }

    async fn follow(
        &mut self,
        outputs: &Outputs,
        incoming: &mut mpsc::Receiver<Command>,
        restore_at: &mut Option<Instant>,
        lighting: &mut Lighting,
        radar: &mut watch::Receiver<Frame>,
    ) -> io::Result<()> {
        let home = &outputs.state;
        let mut heartbeat = interval(Duration::from_secs(25));
        heartbeat.tick().await;
        let mut history_timer = interval(Duration::from_secs(300));
        history_timer.tick().await;
        let mut history = self.request_history().await?;
        let mut equipment_timer = interval(Duration::from_secs(60));
        equipment_timer.tick().await;
        let mut equipment_refresh = None;
        let mut equipment_clock = interval(Duration::from_secs(1));

        let mut restoring = None;
        let mut zone_tick = interval(Duration::from_millis(100));
        zone_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let text = tokio::select! {
                text = self.socket.next() => text?.ok_or(io::ErrorKind::ConnectionAborted)?,
                Some(request) = incoming.recv() => {
                    let call = match request {
                        Command::Level(device, action) => level_command(&home.borrow(), device, action),
                        Command::StopHeater if restore_at.is_none() && home.borrow().snapshot.heater.heating() => {
                            *restore_at = Some(Instant::now() + HEATER_CYCLE);
                            Some(heater_command("turn_off"))
                        }
                        Command::StopHeater | Command::Calibration(_) => None,
                        Command::SetTowerOscillation(oscillating) => home
                            .borrow()
                            .snapshot
                            .tower_oscillation()
                            .filter(|&current| current != oscillating)
                            .map(|_| Call::new("fan", TOWER_FAN, "oscillate", Some(json!({"oscillating": oscillating})))),
                    };
                    if let Some(call) = call {
                        let id = self.send(call.request(self.next_id)).await?;
                        let now = Instant::now();
                        lighting.manual(&call, id, &home.borrow(), now);
                        home.send_if_modified(|home| lighting.publish_overrides(&mut home.snapshot, now));
                        lighting.persist();
                    }
                    continue;
                }
                () = async {
                    tokio::select! {
                        _ = zone_tick.tick() => {}
                        _ = radar.changed(), if radar.has_changed().is_ok() => {}
                    }
                } => {
                    let now = Instant::now();
                    home.send_if_modified(|home| lighting.history(&mut home.snapshot, now));
                    let switches = lighting.decide(&home.borrow(), &radar.borrow_and_update(), now);
                    home.send_if_modified(|home| lighting.publish_overrides(&mut home.snapshot, now));
                    for switch in switches {
                        let id = self.send(switch.call.request(self.next_id)).await?;
                        lighting.sent(&switch, id, now);
                    }
                    lighting.persist();
                    continue;
                }
                () = sleep_until(restore_at.unwrap_or_else(Instant::now)), if restore_at.is_some() => {
                    restoring = Some(self.send(heater_command("turn_on").request(self.next_id)).await?);
                    *restore_at = Some(Instant::now() + TIMEOUT);
                    continue;
                }
                _ = heartbeat.tick() => {
                    timeout(TIMEOUT, self.socket.heartbeat()).await??;
                    continue;
                }
                _ = equipment_clock.tick() => {
                    let now = Timestamp::now();
                    home.send_if_modified(|home| self.equipment.publish(&mut home.snapshot.equipment, now));
                    continue;
                }
                _ = equipment_timer.tick() => {
                    equipment_refresh = Some(self.send(json!({"id": self.next_id, "type": "get_states"})).await?);
                    continue;
                }
                _ = history_timer.tick() => {
                    history = self.request_history().await?;
                    continue;
                }
            };
            let message: Value = serde_json::from_slice(&text)?;
            let message = Message::read(&message);
            let now = Instant::now();
            lighting.observe(message, &home.borrow(), now);
            let change = message.state();
            let equipment_changed = change.is_some_and(|change| self.equipment.event(change));
            home.send_if_modified(|home| {
                let updated =
                    change.is_some_and(|change| apply_state(home, change.entity, change.new, &mut self.heater_since));
                let overrides = lighting.publish_overrides(&mut home.snapshot, now);
                let equipment =
                    equipment_changed && self.equipment.publish(&mut home.snapshot.equipment, Timestamp::now());
                lighting.history(&mut home.snapshot, now) || updated || overrides || equipment
            });
            lighting.persist();
            let Message::Reply(reply) = message else { continue };
            if restoring == Some(reply.id) {
                restoring = None;
                *restore_at = (!reply.success).then(|| {
                    warn!("Home Assistant could not restore power to the desk heater; retrying");
                    Instant::now() + Duration::from_secs(2)
                });
            }
            if equipment_refresh == Some(reply.id) {
                if let Some(items) = reply.result.as_array() {
                    self.equipment.snapshot(items);
                    home.send_if_modified(|home| {
                        self.equipment.publish(&mut home.snapshot.equipment, Timestamp::now())
                    });
                }
            } else if reply.id == history.0 {
                let next = readings::history(reply.result, history.1);
                outputs.history.send_if_modified(|current| {
                    *current != next && {
                        *current = next;
                        true
                    }
                });
            } else if !reply.success {
                warn!(id = reply.id, "Home Assistant rejected a service call");
            }
        }
    }
}

/// What the bridge publishes: live state, and the graphs that refresh every few minutes.
pub(super) struct Outputs {
    pub state: watch::Sender<Home>,
    pub history: watch::Sender<History>,
}

pub(super) async fn follow(
    config: Config,
    mut lighting: Lighting,
    outputs: Outputs,
    mut incoming: mpsc::Receiver<Command>,
    mut radar: watch::Receiver<Frame>,
) {
    let mut delay = 1;
    let mut restore_at = None;
    while !incoming.is_closed() {
        match Bridge::open(&config, &mut lighting).await {
            Ok((mut bridge, home)) => {
                info!(lights = home.lights.len(), "Connected to Home Assistant");
                while incoming.try_recv().is_ok() {}
                restore_at = restore_at.map(|_| Instant::now());
                lighting.persist();
                outputs.state.send_replace(home);
                delay = 1;
                if let Err(error) =
                    bridge.follow(&outputs, &mut incoming, &mut restore_at, &mut lighting, &mut radar).await
                {
                    warn!(%error, "Home Assistant light stream disconnected");
                }
            }
            Err(error) => warn!(%error, "Home Assistant light stream unavailable"),
        }
        let mut disconnected = Home::default();
        lighting.restore_history(&mut disconnected.snapshot);
        lighting.history(&mut disconnected.snapshot, Instant::now() + TIMEOUT);
        lighting.persist();
        outputs.state.send_replace(disconnected);
        outputs.history.send_if_modified(|history| mem::take(history) != History::default());
        sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

fn subscribe_events(event: &str) -> Value {
    json!({"type": "subscribe_events", "event_type": event})
}

fn level_command(home: &Home, device: DeviceId, action: LevelAction) -> Option<Call> {
    let state = &home.snapshot;
    if !state.controllable(device) {
        return None;
    }
    if let DeviceId::Light(group) = device {
        let dimmable = state.light(group).is_some_and(|light| light.dimmable);
        let (service, data) = match action {
            LevelAction::Toggle => ("toggle", None),
            LevelAction::Set(0.0) if dimmable => ("turn_off", None),
            LevelAction::Set(level) if dimmable && (0.0..=1.0).contains(&level) => {
                ("turn_on", Some(json!({"brightness": (level * 255.0).round().max(1.0) as u8})))
            }
            LevelAction::Auto | LevelAction::Set(_) => return None,
        };
        return Some(Call::new("light", home.entity(group), service, data));
    }
    let (current, steps) = state.fan(device)?;
    let tower = device == DeviceId::TowerFan;
    let on = current.running();
    // Home Assistant maps the truncated percentage for a speed back to that same speed.
    let percentage = |level: f32| (level * f32::from(steps)).round() as u16 * 100 / u16::from(steps);
    let (service, data) = match action {
        LevelAction::Toggle if on => ("turn_off", None),
        LevelAction::Toggle if tower => ("turn_on", None),
        LevelAction::Toggle | LevelAction::Auto => {
            (if on { "set_preset_mode" } else { "turn_on" }, Some(json!({"preset_mode": "auto"})))
        }
        LevelAction::Set(level) if !(0.0..=1.0).contains(&level) => return None,
        LevelAction::Set(level) if percentage(level) == 0 => ("turn_off", None),
        LevelAction::Set(level) if tower && (!on || current.auto) => {
            ("turn_on", Some(json!({"preset_mode": "normal", "percentage": percentage(level)})))
        }
        LevelAction::Set(level) => ("set_percentage", Some(json!({"percentage": percentage(level)}))),
    };
    let entity = if let DeviceId::Purifier(fan) = device { fan.entity() } else { TOWER_FAN };
    Some(Call::new("fan", entity, service, data))
}

/// Every Home Assistant light and its name, for choosing the entities in `LARES_LIGHT_MAP`.
pub(super) async fn list_lights(config: &Config) -> io::Result<Vec<(String, String)>> {
    let mut bridge = Bridge::authenticate(config).await?;
    let states = bridge.states(&mut Vec::new()).await?;
    let lights = states.iter().filter_map(|state| {
        let entity = state["entity_id"].as_str().filter(|entity| entity.starts_with("light."))?;
        Some((entity.to_owned(), state["attributes"]["friendly_name"].as_str().unwrap_or_default().to_owned()))
    });
    Ok(lights.collect())
}

fn heater_command(service: &'static str) -> Call {
    Call::new("switch", HEATER_SWITCH, service, None)
}

#[cfg(test)]
mod tests;
