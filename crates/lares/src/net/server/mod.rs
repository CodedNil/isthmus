//! Publish Home Assistant snapshots and relay client commands.
use super::{
    AirMetric, Command, LevelAction, LevelCommand, Purifier, Snapshot, Update, access_token,
    lighting::ha::{Conditions, Lighting, SERVICE_EVENTS},
    radar::{self, Frame},
    secret,
    tracks::Track,
    websocket::{Message, Socket, Writer, invalid},
};
use data::{air_reading, apply_state, history_samples, pm_reading, power_buckets, update};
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
const HISTORY_ENTITIES: [&str; 7] = [
    POWER_ENTITY,
    Purifier::Lounge.pm_entity(),
    Purifier::Bedroom.pm_entity(),
    AirMetric::Particles.entity(),
    AirMetric::Temperature.entity(),
    AirMetric::Humidity.entity(),
    AirMetric::Voc.entity(),
];

struct Config {
    url: String,
    token: String,
    aliases: BTreeMap<String, String>,
    auto_lights: bool,
}

impl Config {
    fn load() -> io::Result<Option<Self>> {
        let path = env::var_os("LARES_ENV_FILE").map_or_else(
            || {
                if PathBuf::from("crates/lares/.env").is_file() {
                    PathBuf::from("crates/lares/.env")
                } else {
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".env")
                }
            },
            PathBuf::from,
        );
        let contents = fs::read_to_string(path).unwrap_or_default();
        let value = |name: &str| {
            env::var(name)
                .ok()
                .or_else(|| {
                    contents
                        .lines()
                        .filter_map(|line| line.trim().split_once('='))
                        .find(|(key, _)| key.trim() == name)
                        .map(|(_, value)| value.trim().trim_matches(['"', '\'']).to_owned())
                })
                .filter(|value| !value.is_empty())
        };
        let Some(token) = secret("HA_ACCESS_TOKEN")?.or_else(|| value("HA_ACCESS_TOKEN")) else { return Ok(None) };
        Ok(Some(Self {
            url: value("HA_WS_URL").unwrap_or_else(|| HA_URL.to_owned()),
            token,
            auto_lights: value("LARES_AUTO_LIGHTS").is_some_and(|value| matches!(value.as_str(), "1" | "true")),
            aliases: value("LARES_LIGHT_MAP").map_or_else(BTreeMap::new, |raw| {
                serde_json::from_str(&raw).unwrap_or_else(|_| {
                    warn!("LARES_LIGHT_MAP must be a JSON object mapping Lares groups to Home Assistant light IDs");
                    BTreeMap::new()
                })
            }),
        }))
    }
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
        tokio::spawn(follow_home_assistant(config, latest.clone(), incoming, radar.clone()));
    } else {
        debug!("Home Assistant bridge is waiting for an access token at startup");
    }
    loop {
        let (stream, _) = listener.accept().await?;
        let state = subscription.clone();
        let tracks = radar.clone();
        let commands = commands.clone();
        let token = token.clone();
        tokio::spawn(async move {
            if let Err(error) = publish(stream, state, tracks, commands, token.as_deref()).await {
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
    token: Option<&str>,
) -> io::Result<()> {
    let Socket { mut reader, mut writer } = timeout(TIMEOUT, Socket::accept_at(stream, "/", token)).await??;
    macro_rules! publish {
        ($update:expr) => {{
            let frame = serde_json::to_vec(&$update)?;
            timeout(TIMEOUT, writer.frame(1, &frame)).await??;
        }};
    }
    publish!(Update::<_, Vec<Track>>::Snapshot(&*state.borrow_and_update()));
    publish!(Update::<Snapshot, _>::Presence { tracks: &tracks.borrow_and_update().tracks });
    loop {
        let packet = tokio::select! {
            update = state.changed() => {
                if update.is_err() {
                    return Ok(());
                }
                publish!(Update::<_, Vec<Track>>::Snapshot(&*state.borrow_and_update()));
                continue;
            }
            update = tracks.changed() => {
                if update.is_err() {
                    return Ok(());
                }
                publish!(Update::<Snapshot, _>::Presence { tracks: &tracks.borrow_and_update().tracks });
                continue;
            }
            packet = reader.message() => packet?,
        };
        match packet {
            Message::Ping(payload) => writer.frame(10, &payload).await?,
            Message::Pong => {}
            Message::Close(payload) => return writer.frame(8, &payload).await,
            Message::Text(text) => {
                let Ok(command) = serde_json::from_str(&text) else {
                    return writer.frame(8, &1008u16.to_be_bytes()).await;
                };
                if state.borrow().connected {
                    commands.try_send(command).map_err(io::Error::other)?;
                }
            }
        }
    }
}

async fn send_json(writer: &mut Writer, value: &(impl Serialize + Sync)) -> io::Result<()> {
    timeout(TIMEOUT, writer.json(value)).await?
}

async fn follow_home_assistant(
    config: Config,
    latest: watch::Sender<Snapshot>,
    mut incoming: mpsc::Receiver<Command>,
    radar: watch::Receiver<Frame>,
) {
    let mut delay = 1;
    let mut restore_at = None;
    let mut lighting = if config.auto_lights {
        match Lighting::new(&config.aliases) {
            Ok(lighting) => Some(lighting),
            Err(error) => {
                warn!(%error, "Lares auto lights disabled");
                None
            }
        }
    } else {
        None
    };
    let requested_manual_events = lighting.is_some();
    while !incoming.is_closed() {
        match open(&config, requested_manual_events).await {
            Ok(Opened { mut socket, state, heater_since, manual_events, conditions, buffered }) => {
                info!(lights = state.lights.len(), "Connected to Home Assistant");
                while incoming.try_recv().is_ok() {}
                if restore_at.is_some() {
                    restore_at = Some(Instant::now());
                }
                let mut auto = if manual_events { lighting.as_mut() } else { None };
                if let Some(lighting) = &mut auto {
                    lighting.reconnect(conditions, &state, Instant::now());
                    for event in buffered {
                        lighting.message(&event, &state, Instant::now());
                    }
                } else {
                    drop(buffered);
                }
                latest.send_replace(state);
                delay = 1;
                if let Err(error) = follow(
                    &mut socket,
                    &latest,
                    &mut incoming,
                    &mut restore_at,
                    heater_since,
                    auto.map(|lighting| (lighting, &radar)),
                    requested_manual_events,
                )
                .await
                {
                    warn!(%error, "Home Assistant light stream disconnected");
                }
            }
            Err(error) => warn!(%error, "Home Assistant light stream unavailable"),
        }
        latest.send_replace(Snapshot::default());
        sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

struct Opened {
    socket: Socket,
    state: Snapshot,
    heater_since: Option<Timestamp>,
    manual_events: bool,
    conditions: Conditions,
    buffered: Vec<Value>,
}

async fn open(config: &Config, auto_lights: bool) -> io::Result<Opened> {
    let url = config.url.strip_prefix("ws://").ok_or_else(|| invalid("HA_WS_URL must use ws://"))?;
    let (authority, path) = url.split_once('/').ok_or_else(|| invalid("HA_WS_URL needs a path"))?;
    let path = format!("/{path}");
    let mut socket = timeout(TIMEOUT, Socket::connect(authority, &path)).await??;
    if receive(&mut socket).await?["type"] != "auth_required" {
        return Err(invalid("Home Assistant did not request authentication"));
    }
    send(&mut socket, json!({"type": "auth", "access_token": config.token})).await?;
    if receive(&mut socket).await?["type"] != "auth_ok" {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Home Assistant rejected authentication"));
    }
    send(&mut socket, json!({"id": 1, "type": "subscribe_events", "event_type": "state_changed"})).await?;
    let subscribed = receive(&mut socket).await?;
    if subscribed["id"] != 1 || subscribed["success"] != true {
        return Err(invalid("Home Assistant rejected the state subscription"));
    }
    send(&mut socket, json!({"id": 2, "type": "get_states"})).await?;
    let mut buffered = Vec::new();
    let reply = handshake_result(&mut socket, 2, &mut buffered).await?;
    if reply["success"] != true {
        return Err(invalid("Home Assistant rejected the state snapshot"));
    }
    let mut state = Snapshot { connected: true, aliases: config.aliases.clone(), ..Snapshot::default() };
    let items = reply["result"].as_array().ok_or_else(|| invalid("invalid Home Assistant state snapshot"))?;
    let mut heater_since = None;
    let mut conditions = Conditions::default();
    if let Some(switch) = items.iter().find(|item| item["entity_id"] == HEATER_SWITCH) {
        apply_state(&mut state, HEATER_SWITCH, switch, &mut heater_since);
    }
    for item in items {
        if let Some(entity) = item["entity_id"].as_str().filter(|&entity| entity != HEATER_SWITCH) {
            apply_state(&mut state, entity, item, &mut heater_since);
            if auto_lights {
                conditions.observe(entity, item);
            }
        }
    }
    let manual_events = if auto_lights {
        send(&mut socket, json!({"id": SERVICE_EVENTS, "type": "subscribe_events", "event_type": "call_service"}))
            .await?;
        let accepted = handshake_result(&mut socket, SERVICE_EVENTS, &mut buffered).await?["success"] == true;
        if !accepted {
            warn!("Lares auto lights disabled: Home Assistant rejected the manual service event subscription");
        }
        accepted
    } else {
        false
    };
    for event in &buffered {
        update(event, &mut state, &mut heater_since);
    }
    Ok(Opened { socket, state, heater_since, manual_events, conditions, buffered })
}

async fn handshake_result(socket: &mut Socket, id: u64, buffered: &mut Vec<Value>) -> io::Result<Value> {
    timeout(TIMEOUT, async {
        loop {
            let message = receive(socket).await?;
            if message["type"] == "result" && message["id"] == id {
                return Ok(message);
            }
            if message["type"] == "event" {
                buffered.push(message);
            }
        }
    })
    .await?
}

async fn follow(
    socket: &mut Socket,
    latest: &watch::Sender<Snapshot>,
    incoming: &mut mpsc::Receiver<Command>,
    restore_at: &mut Option<Instant>,
    mut heater_since: Option<Timestamp>,
    mut auto: Option<(&mut Lighting, &watch::Receiver<Frame>)>,
    requested_manual_events: bool,
) -> io::Result<()> {
    let Socket { reader, writer } = socket;
    let mut heartbeat = interval(Duration::from_secs(25));
    heartbeat.tick().await;
    let mut awaiting_pong = false;
    let mut history_timer = interval(Duration::from_secs(300));
    history_timer.tick().await;
    let first_history = if requested_manual_events { SERVICE_EVENTS + 1 } else { 3 };
    let start = request_history(writer, first_history).await?;
    let mut history = (first_history, start);
    let mut id = first_history + 1;
    let mut restoring = None;
    let mut zone_tick = interval(Duration::from_millis(100));
    zone_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let packet = tokio::select! {
            packet = reader.message() => packet?,
            Some(request) = incoming.recv() => {
                let command = match request {
                    Command::LevelCommand(request) => level_command(&latest.borrow(), id, &request),
                    Command::StopHeater if restore_at.is_none() && latest.borrow().heater.heating() => {
                        *restore_at = Some(Instant::now() + HEATER_CYCLE);
                        Some(heater_command(id, "turn_off"))
                    }
                    Command::StopHeater => None,
                };
                if let Some(command) = command {
                    if let Some((lighting, _)) = &mut auto {
                        lighting.manual_command(&command, &latest.borrow(), Instant::now());
                    }
                    send_json(writer, &command).await?;
                    id += 1;
                }
                continue;
            }
            _ = zone_tick.tick(), if auto.is_some() => {
                let (lighting, radar) = auto.as_mut().expect("lighting tick is enabled");
                let actions = lighting.actions(&latest.borrow(), &radar.borrow(), Instant::now(), id);
                for action in actions {
                    send_json(writer, &action).await?;
                    id += 1;
                }
                continue;
            }
            () = sleep_until(restore_at.unwrap_or_else(Instant::now)), if restore_at.is_some() => {
                let command = heater_command(id, "turn_on");
                send_json(writer, &command).await?;
                restoring = Some(id);
                *restore_at = Some(Instant::now() + TIMEOUT);
                id += 1;
                continue;
            }
            _ = heartbeat.tick() => {
                if awaiting_pong {
                    return Err(io::Error::from(io::ErrorKind::TimedOut));
                }
                timeout(TIMEOUT, writer.frame(9, b"lares")).await??;
                awaiting_pong = true;
                continue;
            }
            _ = history_timer.tick() => {
                history = (id, request_history(writer, id).await?);
                id += 1;
                continue;
            }
        };
        match packet {
            Message::Text(text) => {
                let message: Value = serde_json::from_str(&text)?;
                if let Some((lighting, _)) = &mut auto {
                    lighting.message(&message, &latest.borrow(), Instant::now());
                }
                if message["type"] == "result" && restoring.is_some() && message["id"].as_u64() == restoring {
                    if message["success"] == true {
                        *restore_at = None;
                    } else {
                        warn!("Home Assistant could not restore power to the desk heater; retrying");
                        *restore_at = Some(Instant::now() + Duration::from_secs(2));
                    }
                    restoring = None;
                }
                if message["type"] == "result" && message["id"] == history.0 {
                    let rows = &message["result"];
                    let samples = power_buckets(&rows[POWER_ENTITY], history.1);
                    let particles =
                        Purifier::ALL.map(|fan| history_samples(&rows[fan.pm_entity()], history.1, pm_reading));
                    let bedroom = AirMetric::ALL.map(|metric| {
                        history_samples(&rows[metric.entity()], history.1, |value| air_reading(metric, value))
                    });
                    latest.send_modify(|state| {
                        state.power_history = Some(samples);
                        for (reading, history) in state.particulates.iter_mut().zip(particles) {
                            reading.history = Some(history);
                        }
                        for (reading, history) in state.bedroom_air.iter_mut().zip(bedroom) {
                            reading.history = Some(history);
                        }
                    });
                    continue;
                }
                if message["type"] == "result" && message["success"] == false {
                    warn!(id = message["id"].as_u64(), "Home Assistant rejected a service call");
                }
                latest.send_if_modified(|state| update(&message, state, &mut heater_since));
            }
            Message::Ping(data) => timeout(TIMEOUT, writer.frame(10, &data)).await??,
            Message::Pong => awaiting_pong = false,
            Message::Close(data) => {
                timeout(TIMEOUT, writer.frame(8, &data)).await??;
                return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
            }
        }
    }
}

async fn request_history(writer: &mut Writer, id: u64) -> io::Result<i64> {
    let end = Timestamp::now().as_second();
    let start = end - HISTORY_WINDOW;
    let timestamp = Timestamp::from_second(start).map_err(io::Error::other)?;
    let end = Timestamp::from_second(end).map_err(io::Error::other)?;
    let request = json!({
        "id": id, "type": "history/history_during_period", "entity_ids": HISTORY_ENTITIES,
        "start_time": timestamp.to_string(), "end_time": end.to_string(),
        "minimal_response": true, "no_attributes": true, "significant_changes_only": false
    });
    send_json(writer, &request).await?;
    Ok(start)
}

fn level_command(state: &Snapshot, id: u64, request: &LevelCommand) -> Option<Value> {
    let fan = Purifier::from_entity(&request.group);
    let (domain, entity, adjustable) = if let Some(fan) = fan {
        state.adjustable(fan.entity()).then_some(("fan", fan.entity(), true))?
    } else {
        ("light", state.entity(&request.group), state.light(&request.group)?.dimmable)
    };
    let fan_on = fan.is_some_and(|fan| {
        let slot = fan as usize;
        state.purifier_auto[slot] || state.purifiers[slot].is_some_and(|level| level > 0.0)
    });
    let (service, data) = match (fan.is_some(), request.action) {
        (true, LevelAction::Toggle) if fan_on => ("turn_off", None),
        (true, LevelAction::Toggle | LevelAction::Auto) => {
            (if fan_on { "set_preset_mode" } else { "turn_on" }, Some(json!({"preset_mode": "auto"})))
        }
        (false, LevelAction::Toggle) => ("toggle", None),
        (is_fan, LevelAction::Set(level)) if adjustable && (0.0..=1.0).contains(&level) => {
            let level = if is_fan { Purifier::snap(level) } else { level };
            if level == 0.0 {
                ("turn_off", None)
            } else if is_fan {
                ("set_percentage", Some(json!({"percentage": (level * 100.0).round() as u8})))
            } else {
                ("turn_on", Some(json!({"brightness": (level * 255.0).round().max(1.0) as u8})))
            }
        }
        _ => return None,
    };
    Some(service_command(id, domain, entity, service, data))
}

fn service_command(id: u64, domain: &str, entity: &str, service: &str, data: Option<Value>) -> Value {
    let mut command = json!({
        "id": id, "type": "call_service", "domain": domain, "service": service,
        "target": {"entity_id": entity}
    });
    if let Some(data) = data {
        command["service_data"] = data;
    }
    command
}

fn heater_command(id: u64, service: &str) -> Value {
    service_command(id, "switch", HEATER_SWITCH, service, None)
}

async fn receive(socket: &mut Socket) -> io::Result<Value> {
    timeout(TIMEOUT, socket.json()).await?
}

async fn send(socket: &mut Socket, value: Value) -> io::Result<()> {
    send_json(&mut socket.writer, &value).await
}

#[cfg(test)]
mod tests;
