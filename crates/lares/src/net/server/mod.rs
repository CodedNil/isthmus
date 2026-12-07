//! Publish Home Assistant snapshots and relay client commands.
use super::{
    AirSensor, Command, LOCAL_ADDRESS, LevelAction, LevelCommand, Snapshot, TOWER_FAN, Update, access_token,
    lighting::ha::{Conditions, Lighting},
    radar::{self, Frame},
    secret,
    tracks::Track,
    websocket::{Socket, invalid},
};
use data::{apply_history, apply_state, update};
use jiff::Timestamp;
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, fs, io, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout},
};
use tracing::{debug, info, warn};

mod data;

const HA_URL: &str = "ws://192.168.0.235:5020/api/websocket";
const TIMEOUT: Duration = Duration::from_secs(10);
const POWER_ENTITY: &str = "sensor.smart_meter_electricity_power";
const HEATER_SWITCH: &str = "switch.desk_heater_switch_2";
const HEATER_METER: &str = "sensor.desk_heater_power_2";
const HEATER_CYCLE: Duration = Duration::from_millis(500);
const HISTORY_WINDOW: i64 = 24 * 60 * 60;

struct Config {
    url: String,
    token: String,
    aliases: BTreeMap<String, String>,
}

impl Config {
    fn load() -> io::Result<Option<Self>> {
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

pub async fn bind() -> io::Result<TcpListener> {
    TcpListener::bind(env::var("LARES_LISTEN_ADDR").as_deref().unwrap_or(LOCAL_ADDRESS)).await
}

pub async fn serve(listener: TcpListener) -> io::Result<()> {
    let token = access_token()?.map(Arc::from);
    if !listener.local_addr()?.ip().is_loopback() && token.is_none() {
        return Err(invalid("a non-loopback Lares listener requires LARES_ACCESS_TOKEN or LARES_ACCESS_TOKEN_FILE"));
    }
    serve_with(listener, Config::load()?, radar::subscribe(), token).await
}

async fn serve_with(
    listener: TcpListener,
    config: Option<Config>,
    radar: watch::Receiver<Frame>,
    token: Option<Arc<str>>,
) -> io::Result<()> {
    let (latest, subscription) = watch::channel(Snapshot::default());
    let (commands, incoming) = mpsc::channel(32);
    if let Some(config) = config {
        let lighting = Lighting::new(&config.aliases)?;
        tokio::spawn(follow_home_assistant(config, lighting, latest.clone(), incoming, radar.clone()));
    } else {
        debug!("Home Assistant bridge is waiting for an access token at startup");
    }
    loop {
        let (stream, _) = listener.accept().await?;
        let subscriber = publish(stream, subscription.clone(), radar.clone(), commands.clone(), token.clone());
        tokio::spawn(async move {
            if let Err(error) = subscriber.await {
                debug!(%error, "Lares subscriber disconnected");
            }
        });
    }
}

async fn publish(
    stream: TcpStream,
    mut state: watch::Receiver<Snapshot>,
    mut tracks: watch::Receiver<Frame>,
    commands: mpsc::Sender<Command>,
    token: Option<Arc<str>>,
) -> io::Result<()> {
    let mut socket = timeout(TIMEOUT, Socket::accept(stream, "/", token.as_deref())).await??;
    // A new subscriber starts with the current snapshot, then the current tracks.
    state.mark_changed();
    tracks.mark_changed();
    loop {
        let update = tokio::select! {
            biased;
            changed = state.changed() => {
                changed.map_err(io::Error::other)?;
                serde_json::to_string(&Update::<_, Vec<Track>>::Snapshot(&*state.borrow_and_update()))?
            }
            changed = tracks.changed() => {
                changed.map_err(io::Error::other)?;
                serde_json::to_string(&Update::<Snapshot, _>::Presence(&tracks.borrow_and_update().tracks))?
            }
            text = socket.next() => {
                let Some(text) = text? else { return Ok(()) };
                let Ok(command) = serde_json::from_str(&text) else { return socket.reject().await };
                if state.borrow().connected {
                    commands.try_send(command).map_err(io::Error::other)?;
                }
                continue;
            }
        };
        timeout(TIMEOUT, socket.text(update)).await??;
    }
}

/// An authenticated Home Assistant connection, which numbers each request after the last.
struct Bridge {
    socket: Socket,
    next_id: u64,
    heater_since: Option<Timestamp>,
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

    async fn open(config: &Config, lighting: &mut Lighting) -> io::Result<(Self, Snapshot)> {
        if !config.url.starts_with("ws://") {
            return Err(invalid("HA_WS_URL must use ws://"));
        }
        let denied = |message| io::Error::new(io::ErrorKind::PermissionDenied, message);
        let socket = timeout(TIMEOUT, Socket::connect(&config.url, None)).await??;
        let mut bridge = Self { socket, next_id: 0, heater_since: None };
        if bridge.receive().await?["type"] != "auth_required" {
            return Err(invalid("Home Assistant did not request authentication"));
        }
        // Authentication carries no ID, so the subscriptions below start from one.
        bridge.send(json!({"type": "auth", "access_token": config.token})).await?;
        if bridge.receive().await?["type"] != "auth_ok" {
            return Err(denied("Home Assistant rejected authentication"));
        }
        let mut buffered = Vec::new();
        let subscribed = bridge.request(subscribe_events("state_changed"), &mut buffered).await?;
        subscribed.ok_or_else(|| invalid("Home Assistant rejected the state subscription"))?;
        let states = bridge.request(json!({"type": "get_states"}), &mut buffered).await?;
        let states = states.ok_or_else(|| invalid("Home Assistant rejected the state snapshot"))?;
        let items = states.as_array().ok_or_else(|| invalid("invalid Home Assistant state snapshot"))?;
        bridge.request(subscribe_events("call_service"), &mut buffered).await?.ok_or_else(|| {
            denied("Home Assistant rejected the service event subscription; HA_ACCESS_TOKEN must belong to an admin")
        })?;
        let mut state = Snapshot { connected: true, aliases: config.aliases.clone(), ..Snapshot::default() };
        lighting.restore_history(&mut state);
        let mut conditions = Conditions::default();
        // The heater's meter reading only counts once its switch is known to be on.
        let (switch, others): (Vec<_>, Vec<_>) = items.iter().partition(|item| item["entity_id"] == HEATER_SWITCH);
        for item in switch.into_iter().chain(others) {
            if let Some(entity) = item["entity_id"].as_str() {
                apply_state(&mut state, entity, item, &mut bridge.heater_since);
                conditions.observe(entity, item);
            }
        }
        for event in &buffered {
            update(event, &mut state, &mut bridge.heater_since);
        }
        lighting.reconnect(conditions, &state, Instant::now());
        for event in buffered {
            lighting.message(&event, &state, Instant::now());
        }
        lighting.history(&mut state, Instant::now());
        Ok((bridge, state))
    }

    /// Asks for the last day of readings, returning the request's ID and when the window starts.
    async fn request_history(&mut self) -> io::Result<(u64, i64)> {
        let end = Timestamp::now().as_second();
        let start = end - HISTORY_WINDOW;
        let [from, to] = [start, end].map(|second| Timestamp::from_second(second).map(|time| time.to_string()));
        let entities: Vec<_> = AirSensor::ENTITIES.iter().map(|(_, entity)| *entity).chain([POWER_ENTITY]).collect();
        let request = json!({
            "id": self.next_id, "type": "history/history_during_period", "entity_ids": entities,
            "start_time": from.map_err(io::Error::other)?, "end_time": to.map_err(io::Error::other)?,
            "minimal_response": true, "no_attributes": true, "significant_changes_only": false
        });
        Ok((self.send(request).await?, start))
    }

    async fn follow(
        &mut self,
        latest: &watch::Sender<Snapshot>,
        incoming: &mut mpsc::Receiver<Command>,
        restore_at: &mut Option<Instant>,
        lighting: &mut Lighting,
        radar: &watch::Receiver<Frame>,
    ) -> io::Result<()> {
        let mut heartbeat = interval(Duration::from_secs(25));
        heartbeat.tick().await;
        let mut history_timer = interval(Duration::from_secs(300));
        history_timer.tick().await;
        let mut history = self.request_history().await?;
        let mut restoring = None;
        let mut zone_tick = interval(Duration::from_millis(100));
        zone_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let text = tokio::select! {
                text = self.socket.next() => text?.ok_or(io::ErrorKind::ConnectionAborted)?,
                Some(request) = incoming.recv() => {
                    let command = match request {
                        Command::Level(request) => level_command(&latest.borrow(), self.next_id, &request),
                        Command::StopHeater if restore_at.is_none() && latest.borrow().heater.heating() => {
                            *restore_at = Some(Instant::now() + HEATER_CYCLE);
                            Some(heater_command(self.next_id, "turn_off"))
                        }
                        Command::StopHeater => None,
                        Command::SetTowerOscillation(oscillating) => latest
                            .borrow()
                            .tower_oscillation()
                            .filter(|&current| current != oscillating)
                            .map(|_| service_command(self.next_id, "fan", TOWER_FAN, "oscillate",
                                Some(json!({"oscillating": oscillating})))),

                    };
                    if let Some(command) = command {
                        lighting.manual_command(&command, &latest.borrow(), Instant::now());
                        self.send(command).await?;
                    }
                    continue;
                }
                _ = zone_tick.tick() => {
                    let now = Instant::now();
                    latest.send_if_modified(|state| lighting.history(state, now));
                    let actions = lighting.actions(&latest.borrow(), &radar.borrow(), now, self.next_id);
                    for action in actions {
                        self.send(action).await?;
                    }
                    continue;
                }
                () = sleep_until(restore_at.unwrap_or_else(Instant::now)), if restore_at.is_some() => {
                    restoring = Some(self.send(heater_command(self.next_id, "turn_on")).await?);
                    *restore_at = Some(Instant::now() + TIMEOUT);
                    continue;
                }
                _ = heartbeat.tick() => {
                    timeout(TIMEOUT, self.socket.heartbeat()).await??;
                    continue;
                }
                _ = history_timer.tick() => {
                    history = self.request_history().await?;
                    continue;
                }
            };
            let message: Value = serde_json::from_str(&text)?;
            let now = Instant::now();
            lighting.message(&message, &latest.borrow(), now);
            latest.send_if_modified(|state| {
                let updated = update(&message, state, &mut self.heater_since);
                lighting.history(state, now) || updated
            });
            if message["type"] != "result" {
                continue;
            }
            let id = message["id"].as_u64();
            if restoring.is_some() && restoring == id {
                restoring = None;
                *restore_at = (message["success"] != true).then(|| {
                    warn!("Home Assistant could not restore power to the desk heater; retrying");
                    Instant::now() + Duration::from_secs(2)
                });
            }
            if id == Some(history.0) {
                latest.send_modify(|state| apply_history(state, &message["result"], history.1));
            } else if message["success"] == false {
                warn!(id, "Home Assistant rejected a service call");
            }
        }
    }
}

async fn follow_home_assistant(
    config: Config,
    mut lighting: Lighting,
    latest: watch::Sender<Snapshot>,
    mut incoming: mpsc::Receiver<Command>,
    radar: watch::Receiver<Frame>,
) {
    let mut delay = 1;
    let mut restore_at = None;
    while !incoming.is_closed() {
        match Bridge::open(&config, &mut lighting).await {
            Ok((mut bridge, state)) => {
                info!(lights = state.lights.len(), "Connected to Home Assistant");
                while incoming.try_recv().is_ok() {}
                restore_at = restore_at.map(|_| Instant::now());
                latest.send_replace(state);
                delay = 1;
                if let Err(error) = bridge.follow(&latest, &mut incoming, &mut restore_at, &mut lighting, &radar).await
                {
                    warn!(%error, "Home Assistant light stream disconnected");
                }
            }
            Err(error) => warn!(%error, "Home Assistant light stream unavailable"),
        }
        let mut disconnected = Snapshot::default();
        lighting.restore_history(&mut disconnected);
        lighting.history(&mut disconnected, Instant::now() + TIMEOUT);
        latest.send_replace(disconnected);
        sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

fn subscribe_events(event: &str) -> Value {
    json!({"type": "subscribe_events", "event_type": event})
}

fn level_command(state: &Snapshot, id: u64, request: &LevelCommand) -> Option<Value> {
    let group = &request.group;
    let (domain, entity, service, data) = if let Some((current, steps)) = state.fan(group) {
        if !current.available() {
            return None;
        }
        let on = current.running();
        // Home Assistant maps the truncated percentage for a speed back to that same speed.
        let percentage = |level: f32| (level * f32::from(steps)).round() as u16 * 100 / u16::from(steps);
        let (service, data) = match request.action {
            LevelAction::Toggle if on => ("turn_off", None),
            LevelAction::Toggle if group == TOWER_FAN => ("turn_on", None),
            LevelAction::Toggle | LevelAction::Auto => {
                (if on { "set_preset_mode" } else { "turn_on" }, Some(json!({"preset_mode": "auto"})))
            }
            LevelAction::Set(level) if !(0.0..=1.0).contains(&level) => return None,
            LevelAction::Set(level) if percentage(level) == 0 => ("turn_off", None),
            LevelAction::Set(level) if group == TOWER_FAN && (!on || current.auto) => {
                ("turn_on", Some(json!({"preset_mode": "normal", "percentage": percentage(level)})))
            }
            LevelAction::Set(level) => ("set_percentage", Some(json!({"percentage": percentage(level)}))),
        };
        ("fan", group.as_str(), service, data)
    } else {
        let dimmable = state.light(group)?.dimmable;
        let (service, data) = match request.action {
            LevelAction::Toggle => ("toggle", None),
            LevelAction::Set(0.0) if dimmable => ("turn_off", None),
            LevelAction::Set(level) if dimmable && (0.0..=1.0).contains(&level) => {
                ("turn_on", Some(json!({"brightness": (level * 255.0).round().max(1.0) as u8})))
            }
            LevelAction::Auto | LevelAction::Set(_) => return None,
        };
        ("light", state.entity(group), service, data)
    };
    Some(service_command(id, domain, entity, service, data))
}

fn heater_command(id: u64, service: &str) -> Value {
    service_command(id, "switch", HEATER_SWITCH, service, None)
}

pub(super) fn service_command(
    id: u64,
    domain: &str,
    entity: impl Serialize,
    service: &str,
    data: Option<Value>,
) -> Value {
    let mut command = json!({
        "id": id, "type": "call_service", "domain": domain, "service": service, "target": {"entity_id": entity},
    });
    if let Some(data) = data {
        command["service_data"] = data;
    }
    command
}

#[cfg(test)]
mod tests;
