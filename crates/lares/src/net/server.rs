//! Home Assistant owns device state. Publish light snapshots and relay commands to local clients.
use super::{
    Light, LightAction, LightCommand, POWER_BUCKETS, Packet, Snapshot, radar,
    tracks::Track,
    websocket::{Message, Socket, Writer, invalid},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, fs, io, path::PathBuf, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::{interval, sleep, timeout},
};
use tracing::{debug, info, warn};

const HA_URL: &str = "ws://192.168.0.235:5020/api/websocket";
const TIMEOUT: Duration = Duration::from_secs(10);
const POWER_ENTITY: &str = "sensor.smart_meter_electricity_power";
const POWER_WINDOW: i64 = 24 * 60 * 60;

struct Config {
    url: String,
    token: String,
    aliases: BTreeMap<String, String>,
}

impl Config {
    fn load() -> Option<Self> {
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
        Some(Self {
            url: value("HA_WS_URL").unwrap_or_else(|| HA_URL.to_owned()),
            token: value("HA_ACCESS_TOKEN")?,
            aliases: value("LARES_LIGHT_MAP").map_or_else(BTreeMap::new, |raw| {
                serde_json::from_str(&raw).unwrap_or_else(|_| {
                    warn!("LARES_LIGHT_MAP must be a JSON object mapping Lares groups to Home Assistant light IDs");
                    BTreeMap::new()
                })
            }),
        })
    }
}

pub async fn serve(listener: TcpListener) -> io::Result<()> {
    if !listener.local_addr()?.ip().is_loopback() {
        return Err(invalid("the Lares light server must bind to a loopback address"));
    }
    serve_with(listener, Config::load(), radar::subscribe()).await
}

async fn serve_with(
    listener: TcpListener,
    config: Option<Config>,
    radar: watch::Receiver<Vec<Track>>,
) -> io::Result<()> {
    let (latest, subscription) = watch::channel(Snapshot::default());
    let (commands, incoming) = mpsc::channel(32);
    if let Some(config) = config {
        tokio::spawn(follow_home_assistant(config, latest.clone(), incoming));
    } else {
        debug!("Home Assistant bridge is waiting for an access token at startup");
    }
    loop {
        let (stream, _) = listener.accept().await?;
        let state = subscription.clone();
        let tracks = radar.clone();
        let commands = commands.clone();
        tokio::spawn(async move {
            if let Err(error) = publish(stream, state, tracks, commands).await {
                debug!(%error, "Lares subscriber disconnected");
            }
        });
    }
}

async fn publish(
    stream: TcpStream,
    mut state: watch::Receiver<Snapshot>,
    mut tracks: watch::Receiver<Vec<Track>>,
    commands: mpsc::Sender<LightCommand>,
) -> io::Result<()> {
    let io = timeout(TIMEOUT, Socket::accept(stream)).await??;
    let Socket { mut reader, mut writer } = io;
    let first = state.borrow_and_update().clone();
    let current = tracks.borrow_and_update().clone();
    write_packet(&mut writer, &Packet::Lights(first)).await?;
    write_packet(&mut writer, &Packet::Presence { tracks: current }).await?;
    loop {
        // Keep partially read frames alive while the server pushes state.
        let read = reader.message();
        tokio::pin!(read);
        let packet = loop {
            tokio::select! {
                update = state.changed() => {
                    if update.is_err() {
                        return Ok(());
                    }
                    let snapshot = state.borrow_and_update().clone();
                    write_packet(&mut writer, &Packet::Lights(snapshot)).await?;
                }
                update = tracks.changed() => {
                    if update.is_err() {
                        return Ok(());
                    }
                    let current = tracks.borrow_and_update().clone();
                    write_packet(&mut writer, &Packet::Presence { tracks: current }).await?;
                }
                packet = &mut read => break packet?,
            }
        };
        match packet {
            Message::Ping(payload) => writer.frame(10, &payload).await?,
            Message::Pong => {}
            Message::Close(payload) => return writer.frame(8, &payload).await,
            Message::Text(text) => {
                let Ok(Packet::LightCommand(command)) = serde_json::from_str(&text) else {
                    return writer.frame(8, &1008u16.to_be_bytes()).await;
                };
                if state.borrow().connected {
                    commands.try_send(command).map_err(io::Error::other)?;
                }
            }
        }
    }
}

async fn write_packet(writer: &mut Writer, packet: &Packet) -> io::Result<()> {
    timeout(TIMEOUT, writer.frame(1, &serde_json::to_vec(packet)?)).await?
}

async fn follow_home_assistant(
    config: Config,
    latest: watch::Sender<Snapshot>,
    mut incoming: mpsc::Receiver<LightCommand>,
) {
    let mut delay = 1;
    while !incoming.is_closed() {
        match open(&config).await {
            Ok((mut socket, state)) => {
                info!(lights = state.lights.len(), "Connected to Home Assistant");
                while incoming.try_recv().is_ok() {}
                latest.send_replace(state);
                delay = 1;
                if let Err(error) = follow(&mut socket, &latest, &mut incoming).await {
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

async fn open(config: &Config) -> io::Result<(Socket, Snapshot)> {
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
    let reply = timeout(TIMEOUT, async {
        loop {
            let message = receive(&mut socket).await?;
            if message["type"] == "result" && message["id"] == 2 {
                break Ok::<_, io::Error>(message);
            }
            if message["type"] == "event" && message["id"] == 1 {
                buffered.push(message);
            }
        }
    })
    .await??;
    if reply["success"] != true {
        return Err(invalid("Home Assistant rejected the state snapshot"));
    }
    let mut state = Snapshot { connected: true, aliases: config.aliases.clone(), ..Snapshot::default() };
    for item in reply["result"].as_array().ok_or_else(|| invalid("invalid Home Assistant state snapshot"))? {
        if let Some(entity) = item["entity_id"].as_str() {
            apply_state(&mut state, entity, item);
        }
    }
    for event in buffered {
        update(&event, &mut state);
    }
    Ok((socket, state))
}

async fn follow(
    socket: &mut Socket,
    latest: &watch::Sender<Snapshot>,
    incoming: &mut mpsc::Receiver<LightCommand>,
) -> io::Result<()> {
    let Socket { reader, writer } = socket;
    let mut heartbeat = interval(Duration::from_secs(25));
    heartbeat.tick().await;
    let mut awaiting_pong = false;
    let mut history_timer = interval(Duration::from_secs(300));
    history_timer.tick().await;
    let start = request_power_history(writer, 3).await?;
    let mut history = (3, start);
    let mut id = 4u64;
    loop {
        let message = reader.message();
        tokio::pin!(message);
        let packet = loop {
            tokio::select! {
                packet = &mut message => break packet?,
                Some(request) = incoming.recv() => {
                    let command = light_command(&latest.borrow(), id, &request);
                    if let Some(command) = command {
                        timeout(TIMEOUT, writer.frame(1, &serde_json::to_vec(&command)?)).await??;
                        id += 1;
                    }
                }
                _ = heartbeat.tick() => {
                    if awaiting_pong {
                        return Err(io::Error::from(io::ErrorKind::TimedOut));
                    }
                    timeout(TIMEOUT, writer.frame(9, b"lares")).await??;
                    awaiting_pong = true;
                }
                _ = history_timer.tick() => {
                    history = (id, request_power_history(writer, id).await?);
                    id += 1;
                }
            }
        };
        match packet {
            Message::Text(text) => {
                let message: Value = serde_json::from_str(&text)?;
                if message["type"] == "result" && message["id"] == history.0 {
                    let samples = power_buckets(&message["result"][POWER_ENTITY], history.1);
                    latest.send_modify(|state| state.power_history = Some(samples));
                    continue;
                }
                if message["type"] == "result" && message["success"] == false {
                    warn!(id = message["id"].as_u64(), "Home Assistant rejected a light command");
                }
                latest.send_if_modified(|state| update(&message, state));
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

async fn request_power_history(writer: &mut Writer, id: u64) -> io::Result<i64> {
    let end = jiff::Timestamp::now().as_second();
    let start = end - POWER_WINDOW;
    let timestamp = jiff::Timestamp::from_second(start).map_err(io::Error::other)?;
    let end = jiff::Timestamp::from_second(end).map_err(io::Error::other)?;
    let request = json!({
        "id": id, "type": "history/history_during_period", "entity_ids": [POWER_ENTITY],
        "start_time": timestamp.to_string(), "end_time": end.to_string(),
        "minimal_response": true, "no_attributes": true, "significant_changes_only": false
    });
    timeout(TIMEOUT, writer.frame(1, &serde_json::to_vec(&request)?)).await??;
    Ok(start)
}

fn power_buckets(rows: &Value, start: i64) -> Vec<Option<f32>> {
    let Some(rows) = rows.as_array() else { return Vec::new() };
    let step = POWER_WINDOW as f64 / POWER_BUCKETS as f64;
    let start = start as f64;
    let mut bins = [(0.0, 0.0); POWER_BUCKETS];
    let mut rows = rows
        .iter()
        .filter_map(|row| {
            let timestamp = row["lu"].as_f64().or_else(|| row["lc"].as_f64())?;
            let watts = row["s"].as_str()?.parse::<f64>().ok().filter(|watts| watts.is_finite());
            Some(((timestamp - start).clamp(0.0, POWER_WINDOW as f64), watts))
        })
        .peekable();
    while let Some((from, watts)) = rows.next() {
        let Some(watts) = watts else { continue };
        let to = rows.peek().map_or(POWER_WINDOW as f64, |next| next.0);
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

fn light_command(state: &Snapshot, id: u64, request: &LightCommand) -> Option<Value> {
    let light = state.light(&request.group)?;
    let (service, brightness) = match request.action {
        LightAction::Toggle => ("toggle", None),
        LightAction::Brightness(level) if light.dimmable && (0.0..=1.0).contains(&level) => {
            if level == 0.0 {
                ("turn_off", None)
            } else {
                ("turn_on", Some((level * 255.0).round().max(1.0) as u8))
            }
        }
        LightAction::Brightness(_) => return None,
    };
    let mut command = json!({
        "id": id, "type": "call_service", "domain": "light", "service": service,
        "target": {"entity_id": state.entity(&request.group)}
    });
    if let Some(brightness) = brightness {
        command["service_data"] = json!({"brightness": brightness});
    }
    Some(command)
}

async fn receive(socket: &mut Socket) -> io::Result<Value> {
    let response = timeout(TIMEOUT, socket.text()).await??;
    Ok(serde_json::from_str(&response)?)
}

async fn send(socket: &mut Socket, value: Value) -> io::Result<()> {
    timeout(TIMEOUT, socket.writer.frame(1, &serde_json::to_vec(&value)?)).await?
}

fn light(state: &Value) -> Light {
    let attributes = &state["attributes"];
    let dimmable = attributes["supported_color_modes"].as_array().is_none_or(|modes| {
        modes.iter().any(|mode| mode.as_str().is_some_and(|mode| mode != "onoff" && mode != "unknown"))
    });
    let power = state["state"].as_str();
    let level = match power {
        Some("on") if dimmable => attributes["brightness"].as_u64().map(|value| value.min(255) as f32 / 255.0),
        Some("on") => Some(1.0),
        Some("off") => Some(0.0),
        _ => None,
    };
    let kelvin = match attributes["color_mode"].as_str() {
        None | Some("color_temp") => {
            attributes["color_temp_kelvin"].as_u64().and_then(|value| u16::try_from(value).ok())
        }
        _ => None,
    };
    Light {
        name: attributes["friendly_name"].as_str().map(str::to_owned),
        level,
        awaiting_brightness: power == Some("on") && level.is_none(),
        kelvin,
        rgb: serde_json::from_value(attributes["rgb_color"].clone()).ok(),
        dimmable,
    }
}

fn update(message: &Value, state: &mut Snapshot) -> bool {
    if message["type"] != "event" || message["id"] != 1 {
        return false;
    }
    let data = &message["event"]["data"];
    data["entity_id"].as_str().is_some_and(|id| apply_state(state, id, &data["new_state"]))
}

fn apply_state(snapshot: &mut Snapshot, entity: &str, state: &Value) -> bool {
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

    let reading = match entity {
        POWER_ENTITY => &mut snapshot.energy.watts,
        "sensor.smart_meter_electricity_import_today" => &mut snapshot.energy.today_kwh,
        "sensor.smart_meter_electricity_cost_today" => &mut snapshot.energy.today_gbp,
        _ => return false,
    };
    let next = state["state"].as_str().and_then(|value| value.parse::<f32>().ok()).filter(|value| value.is_finite());
    let changed = reading.map(f32::to_bits) != next.map(f32::to_bits);
    *reading = next;
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn bridge_forwards_light_updates_radar_tracks_and_commands() {
        timeout(Duration::from_secs(5), async {
            let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = upstream.local_addr().unwrap();
            let (received_pending, pending_seen) = oneshot::channel();
            let home_assistant = tokio::spawn(async move {
                let (stream, _) = upstream.accept().await.unwrap();
                let mut peer = Socket::accept_at(stream, "/api/websocket").await.unwrap();
                send(&mut peer, json!({"type": "auth_required"})).await.unwrap();
                assert_eq!(receive(&mut peer).await.unwrap()["access_token"], "test-token");
                send(&mut peer, json!({"type": "auth_ok"})).await.unwrap();
                assert_eq!(receive(&mut peer).await.unwrap()["type"], "subscribe_events");
                send(&mut peer, json!({"id": 1, "type": "result", "success": true})).await.unwrap();
                assert_eq!(receive(&mut peer).await.unwrap()["type"], "get_states");
                send(
                    &mut peer,
                    json!({"id": 2, "type": "result", "success": true, "result": [
                        {"entity_id": "light.kitchen", "state": "off", "attributes": {"friendly_name": "Kitchen"}},
                        {"entity_id": "sensor.smart_meter_electricity_power", "state": "389"},
                        {"entity_id": "sensor.smart_meter_electricity_import_today", "state": "23.2"},
                        {"entity_id": "sensor.smart_meter_electricity_cost_today", "state": "7.71"}
                    ]}),
                )
                .await
                .unwrap();

                let history = receive(&mut peer).await.unwrap();
                assert_eq!(history["type"], "history/history_during_period");
                assert_eq!(history["entity_ids"], json!([POWER_ENTITY]));
                let start = history["start_time"].as_str().unwrap().parse::<jiff::Timestamp>().unwrap().as_second();
                send(&mut peer, json!({"id": 3, "type": "result", "success": true, "result": {
                    (POWER_ENTITY): [{"s": "120", "lu": start}, {"s": "300", "lu": start + 300},
                                   {"s": "unavailable", "lu": start + 600}]
                }})).await.unwrap();
                let command = receive(&mut peer).await.unwrap();
                assert_eq!(
                    command,
                    json!({"id": 4, "type": "call_service", "domain": "light", "service": "turn_on",
                        "target": {"entity_id": "light.kitchen"}, "service_data": {"brightness": 128}})
                );
                send(&mut peer, json!({"type": "result", "id": 4, "success": true})).await.unwrap();
                send(&mut peer, json!({"id": 1, "type": "event", "event": {"data": {
                    "entity_id": "light.kitchen", "new_state": {"state": "on", "attributes": {
                        "supported_color_modes": ["color_temp"], "brightness": null
                    }}
                }}})).await.unwrap();
                pending_seen.await.unwrap();
                send(&mut peer, json!({"id": 1, "type": "event", "event": {"data": {
                    "entity_id": "sensor.smart_meter_electricity_power", "new_state": {"state": "409"}
                }}})).await.unwrap();
                send(
                    &mut peer,
                    json!({"id": 1, "type": "event", "event": {"data": {
                        "entity_id": "light.kitchen", "new_state": {"state": "on", "attributes": {
                        "brightness": 128, "color_mode": "color_temp", "color_temp_kelvin": 2801, "rgb_color": [255, 170, 95]
                        }}
                    }}}),
                )
                .await
                .unwrap();
                let command = receive(&mut peer).await.unwrap();
                assert_eq!(command["service"], "toggle");
                assert_eq!(command["target"]["entity_id"], "light.kitchen");
                assert!(command.get("service_data").is_none());
            });

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let bridge_address = listener.local_addr().unwrap();
            let (_sender, tracks) =
                watch::channel(vec![Track { id: 7, x: 1.0, y: 3.0, maxz: Some(1.75), ..Track::default() }]);
            let bridge = tokio::spawn(serve_with(
                listener,
                Some(Config {
                    url: format!("ws://{address}/api/websocket"),
                    token: "test-token".into(),
                    aliases: BTreeMap::from([("light.local_kitchen".into(), "light.kitchen".into())]),
                }),
                tracks,
            ));
            let mut client = Socket::connect(&bridge_address.to_string(), "/lights").await.unwrap();
            let (mut saw_presence, mut connected, mut saw_history) = (false, false, false);
            while !saw_presence || !connected || !saw_history {
                let packet = serde_json::from_str::<Packet>(&client.text().await.unwrap()).unwrap();
                match packet {
                    Packet::Lights(state) if state.connected => {
                        assert_eq!(state.lights["light.kitchen"].level.map(f32::to_bits), Some(0.0f32.to_bits()));
                        assert_eq!(state.energy.watts.map(f32::to_bits), Some(389.0f32.to_bits()));
                        assert_eq!(state.energy.today_kwh.map(f32::to_bits), Some(23.2f32.to_bits()));
                        assert_eq!(state.energy.today_gbp.map(f32::to_bits), Some(7.71f32.to_bits()));
                        if let Some(history) = state.power_history {
                            assert_eq!(history.len(), POWER_BUCKETS);
                            assert_eq!(history[0].map(f32::to_bits), Some(210.0f32.to_bits()));
                            assert!(history[1].is_none());
                            saw_history = true;
                        }
                        connected = true;
                    }
                    Packet::Presence { tracks } => {
                        saw_presence = tracks[0].id == 7 && tracks[0].maxz.map(f32::to_bits) == Some(1.75f32.to_bits());
                    }
                    _ => {}
                }
            }
            let command = Packet::LightCommand(LightCommand {
                group: "light.local_kitchen".into(),
                action: LightAction::Brightness(0.5),
            });
            write_packet(&mut client.writer, &command).await.unwrap();
            loop {
                if let Packet::Lights(state) = serde_json::from_str::<Packet>(&client.text().await.unwrap()).unwrap()
                    && let Some(light) = state.light("light.local_kitchen")
                    && light.awaiting_brightness
                {
                    assert!(light.level.is_none());
                    break;
                }
            }
            received_pending.send(()).unwrap();
            loop {
                if let Packet::Lights(state) = serde_json::from_str::<Packet>(&client.text().await.unwrap()).unwrap()
                    && state.lights["light.kitchen"].level.is_some_and(|level| (level - 128.0 / 255.0).abs() < 0.0001)
                {
                    assert_eq!(state.lights["light.kitchen"].kelvin, Some(2801));
                    assert_eq!(state.energy.watts.map(f32::to_bits), Some(409.0f32.to_bits()));
                    break;
                }
            }
            write_packet(
                &mut client.writer,
                &Packet::LightCommand(LightCommand {
                    group: "light.local_kitchen".into(),
                    action: LightAction::Toggle,
                }),
            )
            .await
            .unwrap();
            home_assistant.await.unwrap();
            bridge.abort();
        })
        .await
        .unwrap();
    }
}
