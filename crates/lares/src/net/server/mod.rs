//! Publish Home Assistant snapshots and relay client commands.
use super::{
    AirMetric, Command, LevelAction, LevelCommand, Purifier, Snapshot, Update, access_token,
    lighting::ha::{Conditions, Lighting, SERVICE_EVENTS},
    radar::{self, Frame},
    secret, service_command,
    tracks::Track,
    websocket::{Message, Socket, invalid},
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
        let path = env::var_os("LARES_ENV_FILE").map(PathBuf::from).unwrap_or_else(|| {
            let local = PathBuf::from("crates/lares/.env");
            if local.is_file() { local } else { PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".env") }
        });
        let contents = fs::read_to_string(path).unwrap_or_default();
        let value = |name: &str| {
            env::var(name)
                .ok()
                .or_else(|| {
                    contents.lines().find_map(|line| {
                        let (key, value) = line.trim().split_once('=')?;
                        (key.trim() == name).then(|| value.trim().trim_matches(['"', '\'']).to_owned())
                    })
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
    let mut socket = timeout(TIMEOUT, Socket::accept_at(stream, "/", token)).await??;
    let snapshot = |state: &mut watch::Receiver<_>| {
        serde_json::to_string(&Update::<_, Vec<Track>>::Snapshot(&*state.borrow_and_update()))
    };
    let presence = |tracks: &mut watch::Receiver<Frame>| {
        serde_json::to_string(&Update::<Snapshot, _>::Presence { tracks: &tracks.borrow_and_update().tracks })
    };
    timeout(TIMEOUT, socket.text(snapshot(&mut state)?)).await??;
    timeout(TIMEOUT, socket.text(presence(&mut tracks)?)).await??;
    loop {
        let packet = tokio::select! {
            update = state.changed() => {
                if update.is_err() { break; }
                timeout(TIMEOUT, socket.text(snapshot(&mut state)?)).await??;
                continue;
            }
            update = tracks.changed() => {
                if update.is_err() { break; }
                timeout(TIMEOUT, socket.text(presence(&mut tracks)?)).await??;
                continue;
            }
            packet = socket.message() => packet?,
        };
        match packet {
            Message::Ping => socket.flush().await?,
            Message::Pong => {}
            Message::Close => return socket.flush().await,
            Message::Text(text) => {
                let Ok(command) = serde_json::from_str(&text) else {
                    return socket.reject().await;
                };
                if state.borrow().connected {
                    commands.try_send(command).map_err(io::Error::other)?;
                }
            }
        }
    }
    Ok(())
}

async fn send_json(socket: &mut Socket, value: &(impl Serialize + Sync)) -> io::Result<()> {
    timeout(TIMEOUT, socket.json(value)).await?
}

async fn follow_home_assistant(
    config: Config,
    latest: watch::Sender<Snapshot>,
    mut incoming: mpsc::Receiver<Command>,
    radar: watch::Receiver<Frame>,
) {
    let mut delay = 1;
    let mut restore_at = None;
    let mut lighting = config
        .auto_lights
        .then(|| Lighting::new(&config.aliases))
        .and_then(|result| result.inspect_err(|error| warn!(%error, "Lares auto lights disabled")).ok());
    let requested_manual_events = lighting.is_some();
    while !incoming.is_closed() {
        match open(&config, requested_manual_events).await {
            Ok(Opened { mut socket, state, heater_since, manual_events, conditions, buffered }) => {
                info!(lights = state.lights.len(), "Connected to Home Assistant");
                while incoming.try_recv().is_ok() {}
                if restore_at.is_some() {
                    restore_at = Some(Instant::now());
                }
                let mut auto = lighting.as_mut().filter(|_| manual_events);
                if let Some(lighting) = &mut auto {
                    lighting.reconnect(conditions, &state, Instant::now());
                    for event in buffered {
                        lighting.message(&event, &state, Instant::now());
                    }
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
                    if requested_manual_events { SERVICE_EVENTS + 1 } else { 3 },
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
    send_json(&mut socket, &json!({"type": "auth", "access_token": config.token})).await?;
    if receive(&mut socket).await?["type"] != "auth_ok" {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Home Assistant rejected authentication"));
    }
    send_json(&mut socket, &subscribe_events(1, "state_changed")).await?;
    let subscribed = receive(&mut socket).await?;
    if subscribed["id"] != 1 || subscribed["success"] != true {
        return Err(invalid("Home Assistant rejected the state subscription"));
    }
    send_json(&mut socket, &json!({"id": 2, "type": "get_states"})).await?;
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
    let manual_events = auto_lights && {
        send_json(&mut socket, &subscribe_events(SERVICE_EVENTS, "call_service")).await?;
        handshake_result(&mut socket, SERVICE_EVENTS, &mut buffered).await?["success"] == true
    };
    if auto_lights && !manual_events {
        warn!("Lares auto lights disabled: Home Assistant rejected the manual service event subscription");
    }
    for event in &buffered {
        update(event, &mut state, &mut heater_since);
    }
    Ok(Opened { socket, state, heater_since, manual_events, conditions, buffered })
}

fn subscribe_events(id: u64, event: &str) -> Value {
    json!({"id": id, "type": "subscribe_events", "event_type": event})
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
    first_history: u64,
) -> io::Result<()> {
    let mut heartbeat = interval(Duration::from_secs(25));
    heartbeat.tick().await;
    let mut awaiting_pong = false;
    let mut history_timer = interval(Duration::from_secs(300));
    history_timer.tick().await;
    let start = request_history(socket, first_history).await?;
    let mut history = (first_history, start);
    let mut id = first_history + 1;
    let mut restoring = None;
    let mut zone_tick = interval(Duration::from_millis(100));
    zone_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let packet = tokio::select! {
            packet = socket.message() => packet?,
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
                    send_json(socket, &command).await?;
                    id += 1;
                }
                continue;
            }
            _ = zone_tick.tick(), if auto.is_some() => {
                let (lighting, radar) = auto.as_mut().expect("lighting tick is enabled");
                let actions = lighting.actions(&latest.borrow(), &radar.borrow(), Instant::now(), id);
                for action in actions {
                    send_json(socket, &action).await?;
                    id += 1;
                }
                continue;
            }
            () = sleep_until(restore_at.unwrap_or_else(Instant::now)), if restore_at.is_some() => {
                let command = heater_command(id, "turn_on");
                send_json(socket, &command).await?;
                restoring = Some(id);
                *restore_at = Some(Instant::now() + TIMEOUT);
                id += 1;
                continue;
            }
            _ = heartbeat.tick() => {
                if awaiting_pong {
                    return Err(io::Error::from(io::ErrorKind::TimedOut));
                }
                timeout(TIMEOUT, socket.ping(b"lares")).await??;
                awaiting_pong = true;
                continue;
            }
            _ = history_timer.tick() => {
                history = (id, request_history(socket, id).await?);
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
                    latest.send_modify(|state| apply_history(state, &message["result"], history.1));
                    continue;
                }
                if message["type"] == "result" && message["success"] == false {
                    warn!(id = message["id"].as_u64(), "Home Assistant rejected a service call");
                }
                latest.send_if_modified(|state| update(&message, state, &mut heater_since));
            }
            Message::Ping => timeout(TIMEOUT, socket.flush()).await??,
            Message::Pong => awaiting_pong = false,
            Message::Close => {
                timeout(TIMEOUT, socket.flush()).await??;
                return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
            }
        }
    }
}

async fn request_history(socket: &mut Socket, id: u64) -> io::Result<i64> {
    let end = Timestamp::now().as_second();
    let start = end - HISTORY_WINDOW;
    let timestamp = Timestamp::from_second(start).map_err(io::Error::other)?;
    let end = Timestamp::from_second(end).map_err(io::Error::other)?;
    let request = json!({
        "id": id, "type": "history/history_during_period", "entity_ids": HISTORY_ENTITIES,
        "start_time": timestamp.to_string(), "end_time": end.to_string(),
        "minimal_response": true, "no_attributes": true, "significant_changes_only": false
    });
    send_json(socket, &request).await?;
    Ok(start)
}

fn level_command(state: &Snapshot, id: u64, request: &LevelCommand) -> Option<Value> {
    let group = &request.group;
    let fan = Purifier::from_entity(group);
    let (domain, entity, dimmable) = match fan {
        Some(fan) => state.adjustable(group).then_some(("fan", fan.entity(), true))?,
        None => ("light", state.entity(group), state.light(group)?.dimmable),
    };
    let fan_on = fan.is_some_and(|fan| {
        let slot = fan as usize;
        state.purifier_auto[slot] || state.purifiers[slot].is_some_and(|level| level > 0.0)
    });
    let (service, data) = match (fan, request.action) {
        (Some(_), LevelAction::Toggle) if fan_on => ("turn_off", None),
        (Some(_), LevelAction::Toggle | LevelAction::Auto) => {
            (if fan_on { "set_preset_mode" } else { "turn_on" }, Some(json!({"preset_mode": "auto"})))
        }
        (None, LevelAction::Toggle) => ("toggle", None),
        (fan, LevelAction::Set(level)) if dimmable && (0.0..=1.0).contains(&level) => match fan {
            Some(_) => match (Purifier::snap(level) * 100.0).round() as u8 {
                0 => ("turn_off", None),
                level => ("set_percentage", Some(json!({"percentage": level}))),
            },
            None if level == 0.0 => ("turn_off", None),
            None => ("turn_on", Some(json!({"brightness": (level * 255.0).round().max(1.0) as u8}))),
        },
        _ => return None,
    };
    Some(service_command(id, domain, entity, service, data))
}

fn heater_command(id: u64, service: &str) -> Value {
    service_command(id, "switch", HEATER_SWITCH, service, None)
}

async fn receive(socket: &mut Socket) -> io::Result<Value> {
    timeout(TIMEOUT, socket.receive()).await?
}

#[cfg(test)]
mod tests;
