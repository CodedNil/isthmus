//! Publish Home Assistant snapshots and relay client commands.
use super::{
    LevelAction, LevelCommand, Light, POWER_BUCKETS, Packet, Purifier, Snapshot, access_token, radar, secret,
    tracks::Track,
    websocket::{Message, Socket, Writer, invalid},
};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, fs, io, mem, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::{Instant, interval, sleep, sleep_until, timeout},
};
use tracing::{debug, info, warn};

const HA_URL: &str = "ws://192.168.0.235:5020/api/websocket";
const TIMEOUT: Duration = Duration::from_secs(10);
const POWER_ENTITY: &str = "sensor.smart_meter_electricity_power";
const HEATER_SWITCH: &str = "switch.desk_heater_switch_2";
const HEATER_METER: &str = "sensor.desk_heater_power_2";
const HEATER_CYCLE: Duration = Duration::from_millis(500);
const POWER_WINDOW: i64 = 24 * 60 * 60;

struct Config {
    url: String,
    token: String,
    aliases: BTreeMap<String, String>,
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
    radar: watch::Receiver<Vec<Track>>,
    token: Option<Arc<str>>,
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
    mut tracks: watch::Receiver<Vec<Track>>,
    commands: mpsc::Sender<Packet>,
    token: Option<&str>,
) -> io::Result<()> {
    let io = timeout(TIMEOUT, Socket::accept_at(stream, "/", token)).await??;
    let Socket { mut reader, mut writer } = io;
    let first = state.borrow_and_update().clone();
    let current = tracks.borrow_and_update().clone();
    write_packet(&mut writer, &Packet::Snapshot(first)).await?;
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
                    write_packet(&mut writer, &Packet::Snapshot(snapshot)).await?;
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
                let Ok(command @ (Packet::LevelCommand(_) | Packet::StopHeater)) = serde_json::from_str(&text) else {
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

async fn follow_home_assistant(config: Config, latest: watch::Sender<Snapshot>, mut incoming: mpsc::Receiver<Packet>) {
    let mut delay = 1;
    let mut restore_at = None;
    while !incoming.is_closed() {
        match open(&config).await {
            Ok((mut socket, state, heater_since)) => {
                info!(lights = state.lights.len(), "Connected to Home Assistant");
                while incoming.try_recv().is_ok() {}
                if restore_at.is_some() {
                    restore_at = Some(Instant::now());
                }
                latest.send_replace(state);
                delay = 1;
                if let Err(error) = follow(&mut socket, &latest, &mut incoming, &mut restore_at, heater_since).await {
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

async fn open(config: &Config) -> io::Result<(Socket, Snapshot, Option<Timestamp>)> {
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
    let items = reply["result"].as_array().ok_or_else(|| invalid("invalid Home Assistant state snapshot"))?;
    let mut heater_since = None;
    if let Some(switch) = items.iter().find(|item| item["entity_id"] == HEATER_SWITCH) {
        apply_state(&mut state, HEATER_SWITCH, switch, &mut heater_since);
    }
    for item in items {
        if let Some(entity) = item["entity_id"].as_str().filter(|&entity| entity != HEATER_SWITCH) {
            apply_state(&mut state, entity, item, &mut heater_since);
        }
    }
    for event in buffered {
        update(&event, &mut state, &mut heater_since);
    }
    Ok((socket, state, heater_since))
}

async fn follow(
    socket: &mut Socket,
    latest: &watch::Sender<Snapshot>,
    incoming: &mut mpsc::Receiver<Packet>,
    restore_at: &mut Option<Instant>,
    mut heater_since: Option<Timestamp>,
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
    let mut restoring = None;
    loop {
        let message = reader.message();
        tokio::pin!(message);
        let packet = loop {
            tokio::select! {
                packet = &mut message => break packet?,
                Some(request) = incoming.recv() => {
                    let command = match request {
                        Packet::LevelCommand(request) => level_command(&latest.borrow(), id, &request),
                        Packet::StopHeater if restore_at.is_none() && latest.borrow().heater.heating() => {
                            *restore_at = Some(Instant::now() + HEATER_CYCLE);
                            Some(heater_command(id, "turn_off"))
                        }
                        Packet::Snapshot(_) | Packet::Presence { .. } | Packet::StopHeater => None,
                    };
                    if let Some(command) = command {
                        timeout(TIMEOUT, writer.frame(1, &serde_json::to_vec(&command)?)).await??;
                        id += 1;
                    }
                }
                () = sleep_until(restore_at.unwrap_or_else(Instant::now)), if restore_at.is_some() => {
                    let command = heater_command(id, "turn_on");
                    timeout(TIMEOUT, writer.frame(1, &serde_json::to_vec(&command)?)).await??;
                    restoring = Some(id);
                    *restore_at = Some(Instant::now() + TIMEOUT);
                    id += 1;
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
                    let samples = power_buckets(&message["result"][POWER_ENTITY], history.1);
                    latest.send_modify(|state| state.power_history = Some(samples));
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

async fn request_power_history(writer: &mut Writer, id: u64) -> io::Result<i64> {
    let end = Timestamp::now().as_second();
    let start = end - POWER_WINDOW;
    let timestamp = Timestamp::from_second(start).map_err(io::Error::other)?;
    let end = Timestamp::from_second(end).map_err(io::Error::other)?;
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
    let (service, data) = match request.action {
        LevelAction::Toggle if fan.is_some() && fan_on => ("turn_off", None),
        LevelAction::Toggle if fan.is_some() => ("turn_on", Some(json!({"preset_mode": "auto"}))),
        LevelAction::Toggle => ("toggle", None),
        LevelAction::Auto if fan.is_some() => {
            let service = if fan_on { "set_preset_mode" } else { "turn_on" };
            (service, Some(json!({"preset_mode": "auto"})))
        }
        LevelAction::Set(level) if adjustable && (0.0..=1.0).contains(&level) => {
            let level = if fan.is_some() { Purifier::snap(level) } else { level };
            if level == 0.0 {
                ("turn_off", None)
            } else if fan.is_some() {
                ("set_percentage", Some(json!({"percentage": (level * 100.0).round() as u8})))
            } else {
                ("turn_on", Some(json!({"brightness": (level * 255.0).round().max(1.0) as u8})))
            }
        }
        LevelAction::Set(_) | LevelAction::Auto => return None,
    };
    let mut command = json!({
        "id": id, "type": "call_service", "domain": domain, "service": service,
        "target": {"entity_id": entity}
    });
    if let Some(data) = data {
        command["service_data"] = data;
    }
    Some(command)
}

fn heater_command(id: u64, service: &str) -> Value {
    json!({"id": id, "type": "call_service", "domain": "switch", "service": service, "target": {"entity_id": HEATER_SWITCH}})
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

fn update(message: &Value, state: &mut Snapshot, heater_since: &mut Option<Timestamp>) -> bool {
    if message["type"] != "event" || message["id"] != 1 {
        return false;
    }
    let data = &message["event"]["data"];
    data["entity_id"].as_str().is_some_and(|id| apply_state(state, id, &data["new_state"], heater_since))
}

fn last_changed(state: &Value) -> Option<Timestamp> {
    state["last_changed"].as_str()?.parse().ok()
}

fn apply_state(snapshot: &mut Snapshot, entity: &str, state: &Value, heater_since: &mut Option<Timestamp>) -> bool {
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

    let value = state["state"].as_str();
    if let Some(fan) = Purifier::from_entity(entity) {
        let auto = value == Some("on") && state["attributes"]["preset_mode"] == "auto";
        let level = match value {
            Some("on") => state["attributes"]["percentage"]
                .as_u64()
                .map(|value| value.min(100) as f32 / 100.0)
                .or_else(|| auto.then_some(0.0)),
            Some("off") => Some(0.0),
            _ => None,
        };
        let speed_changed = mem::replace(&mut snapshot.purifiers[fan as usize], level) != level;
        let preset_changed = mem::replace(&mut snapshot.purifier_auto[fan as usize], auto) != auto;
        return speed_changed || preset_changed;
    }
    let bin = match entity {
        "sensor.recycling_bin_days" => Some(&mut snapshot.bin_days.blue),
        "sensor.black_bin_days" => Some(&mut snapshot.bin_days.black),
        _ => None,
    };
    if let Some(days) = bin {
        let next = value.and_then(|value| value.parse::<u16>().ok());
        return mem::replace(days, next) != next;
    }
    if entity == HEATER_SWITCH {
        let powered = value == Some("on");
        let changed = mem::replace(&mut snapshot.heater.powered, powered) != powered;
        if changed {
            *heater_since = if powered { last_changed(state) } else { None };
            snapshot.heater.watts = None;
        }
        return changed;
    }
    let reading = match entity {
        HEATER_METER
            if snapshot.heater.powered
                && last_changed(state).zip(*heater_since).is_none_or(|(reading, on)| reading >= on) =>
        {
            &mut snapshot.heater.watts
        }
        POWER_ENTITY => &mut snapshot.energy.watts,
        "sensor.smart_meter_electricity_import_today" => &mut snapshot.energy.today_kwh,
        "sensor.smart_meter_electricity_cost_today" => &mut snapshot.energy.today_gbp,
        _ => return false,
    };
    let next = value.and_then(|value| value.parse::<f32>().ok()).filter(|value| value.is_finite());
    let changed = reading.map(f32::to_bits) != next.map(f32::to_bits);
    *reading = next;
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    async fn snapshot(client: &mut Socket, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
        loop {
            if let Packet::Snapshot(state) = serde_json::from_str(&client.text().await.unwrap()).unwrap()
                && state.connected
                && ready(&state)
            {
                return state;
            }
        }
    }

    async fn event(peer: &mut Socket, id: &str, state: Value) {
        send(
            peer,
            json!({"id": 1, "type": "event", "event": {"data": {
                "entity_id": id, "new_state": state
            }}}),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn home_bridge() {
        timeout(Duration::from_secs(5), async {
            let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = upstream.local_addr().unwrap();
            let (received_pending, pending_seen) = oneshot::channel();
            let (received_restored, restored_seen) = oneshot::channel();
            let (received_stale, stale_seen) = oneshot::channel();
            let home_assistant = tokio::spawn(async move {
                let (stream, _) = upstream.accept().await.unwrap();
                let mut peer = Socket::accept_at(stream, "/api/websocket", None).await.unwrap();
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
                        {"entity_id": Purifier::Lounge.entity(), "state": "on", "attributes": {"percentage": 20}},
                        {"entity_id": Purifier::Bedroom.entity(), "state": "off", "attributes": {"percentage": 20}},
                        {"entity_id": "sensor.smart_meter_electricity_power", "state": "389"},
                        {"entity_id": "sensor.smart_meter_electricity_import_today", "state": "23.2"},
                        {"entity_id": "sensor.smart_meter_electricity_cost_today", "state": "7.71"},
                        {"entity_id": "sensor.recycling_bin_days", "state": "2"},
                        {"entity_id": "sensor.black_bin_days", "state": "9"},
                        {"entity_id": HEATER_METER, "state": "0.6"},
                        {"entity_id": HEATER_SWITCH, "state": "on"}
                    ]}),
                )
                .await
                .unwrap();

                let history = receive(&mut peer).await.unwrap();
                assert_eq!(history["type"], "history/history_during_period");
                assert_eq!(history["entity_ids"], json!([POWER_ENTITY]));
                let start = history["start_time"].as_str().unwrap().parse::<Timestamp>().unwrap().as_second();
                send(
                    &mut peer,
                    json!({"id": 3, "type": "result", "success": true, "result": {
                        (POWER_ENTITY): [{"s": "120", "lu": start}, {"s": "300", "lu": start + 300},
                                       {"s": "unavailable", "lu": start + 600}]
                    }}),
                )
                .await
                .unwrap();
                let command = receive(&mut peer).await.unwrap();
                assert_eq!(
                    command,
                    json!({"id": 4, "type": "call_service", "domain": "light", "service": "turn_on",
                        "target": {"entity_id": "light.kitchen"}, "service_data": {"brightness": 128}})
                );
                send(&mut peer, json!({"type": "result", "id": 4, "success": true})).await.unwrap();
                event(&mut peer, "light.kitchen", json!({"state": "on"})).await;
                pending_seen.await.unwrap();
                event(&mut peer, "sensor.desk_heater_power_2", json!({"state": "861"})).await;
                event(&mut peer, "sensor.recycling_bin_days", json!({"state": "0"})).await;
                event(&mut peer, "sensor.black_bin_days", json!({"state": "unavailable"})).await;
                event(&mut peer, POWER_ENTITY, json!({"state": "409"})).await;
                event(
                    &mut peer,
                    "light.kitchen",
                    json!({"state": "on", "attributes": {
                        "brightness": 128, "color_mode": "color_temp", "color_temp_kelvin": 2801
                    }}),
                )
                .await;
                let command = receive(&mut peer).await.unwrap();
                assert_eq!(command["service"], "toggle");
                assert_eq!(command["target"]["entity_id"], "light.kitchen");
                assert!(command.get("service_data").is_none());
                let off = receive(&mut peer).await.unwrap();
                let started = Instant::now();
                assert_eq!(off, heater_command(off["id"].as_u64().unwrap(), "turn_off"));
                event(&mut peer, HEATER_SWITCH, json!({"state": "off"})).await;
                event(&mut peer, HEATER_METER, json!({"state": "861"})).await;
                let on = receive(&mut peer).await.unwrap();
                assert!(started.elapsed() >= HEATER_CYCLE.saturating_sub(Duration::from_millis(50)));
                assert_eq!(on, heater_command(on["id"].as_u64().unwrap(), "turn_on"));
                send(&mut peer, json!({"type": "result", "id": on["id"], "success": true})).await.unwrap();
                event(&mut peer, HEATER_SWITCH, json!({"state": "on", "last_changed":"2026-12-06T12:00:01Z"})).await;
                event(&mut peer, HEATER_METER, json!({"state": "861", "last_changed":"2026-12-06T12:00:00Z"})).await;
                event(&mut peer, POWER_ENTITY, json!({"state": "410"})).await;
                stale_seen.await.unwrap();
                event(&mut peer, HEATER_METER, json!({"state": "0.6", "last_changed":"2026-12-06T12:00:04Z"})).await;
                let fan = receive(&mut peer).await.unwrap();
                assert_eq!(fan["service"], "turn_on");
                assert_eq!(fan["target"]["entity_id"], Purifier::Bedroom.entity());
                assert_eq!(fan["service_data"]["preset_mode"], "auto");
                event(
                    &mut peer,
                    Purifier::Bedroom.entity(),
                    json!({"state": "on", "attributes": {
                        "percentage": 20, "preset_mode": "auto"
                    }}),
                )
                .await;
                let fan = receive(&mut peer).await.unwrap();
                assert_eq!(fan["domain"], "fan");
                assert_eq!(fan["target"]["entity_id"], Purifier::Bedroom.entity());
                assert_eq!(fan["service"], "set_percentage");
                assert_eq!(fan["service_data"]["percentage"], 70);
                event(&mut peer, Purifier::Bedroom.entity(), json!({"state": "on", "attributes": {"percentage": 70}}))
                    .await;
                let fan = receive(&mut peer).await.unwrap();
                assert_eq!(fan["service"], "set_preset_mode");
                assert_eq!(fan["service_data"]["preset_mode"], "auto");
                event(
                    &mut peer,
                    Purifier::Bedroom.entity(),
                    json!({"state": "on", "attributes": {
                        "percentage": 70, "preset_mode": "auto"
                    }}),
                )
                .await;
                restored_seen.await.unwrap();
            });

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let bridge_address = listener.local_addr().unwrap();
            let (_sender, tracks) =
                watch::channel(vec![Track { id: 7, position: [1.0, 3.0], height: Some([0.0, 1.75]) }]);
            let bridge = tokio::spawn(serve_with(
                listener,
                Some(Config {
                    url: format!("ws://{address}/api/websocket"),
                    token: "test-token".into(),
                    aliases: BTreeMap::from([("light.local_kitchen".into(), "light.kitchen".into())]),
                }),
                tracks,
                Some(Arc::from("test-lares-token")),
            ));
            let authority = bridge_address.to_string();
            for token in [None, Some("wrong-token")] {
                assert!(matches!(
                    Socket::connect_at(&authority, "/", token).await,
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied
                ));
            }
            let mut client = Socket::connect_at(&authority, "/", Some("test-lares-token")).await.unwrap();
            let Packet::Snapshot(initial) = serde_json::from_str(&client.text().await.unwrap()).unwrap() else {
                panic!("expected snapshot");
            };
            let Packet::Presence { tracks } = serde_json::from_str::<Packet>(&client.text().await.unwrap()).unwrap()
            else {
                panic!("expected presence");
            };
            assert_eq!(tracks[0].id, 7);
            assert_eq!(tracks[0].height.unwrap().map(f32::to_bits), [0.0f32, 1.75].map(f32::to_bits));
            let initial = if initial.power_history.is_some() {
                initial
            } else {
                snapshot(&mut client, |state| state.power_history.is_some()).await
            };
            assert_eq!(initial.lights["light.kitchen"].level.map(f32::to_bits), Some(0.0f32.to_bits()));
            assert_eq!(initial.energy.watts.map(f32::to_bits), Some(389.0f32.to_bits()));
            assert_eq!(initial.energy.today_kwh.map(f32::to_bits), Some(23.2f32.to_bits()));
            assert_eq!(initial.energy.today_gbp.map(f32::to_bits), Some(7.71f32.to_bits()));
            assert!(initial.heater.powered);
            assert_eq!(initial.heater.watts.map(f32::to_bits), Some(0.6f32.to_bits()));
            assert_eq!(initial.bin_days.blue, Some(2));
            assert_eq!(initial.bin_days.black, Some(9));
            assert_eq!(initial.purifiers, [Some(0.2), Some(0.0)]);
            let history = initial.power_history.unwrap();
            assert_eq!(history.len(), POWER_BUCKETS);
            assert_eq!(history[0].map(f32::to_bits), Some(210.0f32.to_bits()));
            assert!(history[1].is_none());
            let command = Packet::LevelCommand(LevelCommand {
                group: "light.local_kitchen".into(),
                action: LevelAction::Set(0.5),
            });
            write_packet(&mut client.writer, &command).await.unwrap();
            let pending = snapshot(&mut client, |state| state.lights["light.kitchen"].awaiting_brightness).await;
            assert!(pending.lights["light.kitchen"].level.is_none());
            received_pending.send(()).unwrap();
            let changed = snapshot(&mut client, |state| state.lights["light.kitchen"].kelvin == Some(2801)).await;
            assert_eq!(changed.lights["light.kitchen"].level.map(f32::to_bits), Some((128.0f32 / 255.0).to_bits()));
            assert_eq!(changed.energy.watts.map(f32::to_bits), Some(409.0f32.to_bits()));
            assert_eq!(changed.heater.watts.map(f32::to_bits), Some(861.0f32.to_bits()));
            assert_eq!(changed.bin_days.blue, Some(0));
            assert_eq!(changed.bin_days.black, None);
            write_packet(
                &mut client.writer,
                &Packet::LevelCommand(LevelCommand {
                    group: "light.local_kitchen".into(),
                    action: LevelAction::Toggle,
                }),
            )
            .await
            .unwrap();
            write_packet(&mut client.writer, &Packet::StopHeater).await.unwrap();
            write_packet(&mut client.writer, &Packet::StopHeater).await.unwrap();
            let stale = snapshot(&mut client, |state| state.energy.watts == Some(410.0)).await;
            assert!(stale.heater.powered && stale.heater.watts.is_none());
            received_stale.send(()).unwrap();
            snapshot(&mut client, |state| state.heater.powered && state.heater.watts == Some(0.6)).await;
            let command =
                |action| Packet::LevelCommand(LevelCommand { group: Purifier::Bedroom.entity().into(), action });
            write_packet(&mut client.writer, &command(LevelAction::Toggle)).await.unwrap();
            snapshot(&mut client, |state| state.purifier_auto[1]).await;
            write_packet(&mut client.writer, &command(LevelAction::Set(0.66))).await.unwrap();
            snapshot(&mut client, |state| state.purifiers[Purifier::Bedroom as usize] == Some(0.7)).await;
            write_packet(&mut client.writer, &command(LevelAction::Auto)).await.unwrap();
            snapshot(&mut client, |state| state.purifier_auto[1]).await;
            received_restored.send(()).unwrap();
            home_assistant.await.unwrap();
            bridge.abort();
        })
        .await
        .unwrap();
    }
}
