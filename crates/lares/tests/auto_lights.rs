#![cfg(feature = "server")]
#![expect(
    clippy::missing_assert_message,
    clippy::tests_outside_test_module,
    reason = "the whole file is an integration test"
)]

use futures_util::{SinkExt as _, StreamExt as _};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::{
    array, fs,
    process::{Child, Command},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc::{self, Receiver},
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

const KITCHEN: &str = "light.kitchen_downlights";
const SAMPLE: Duration = Duration::from_millis(450);
const KITCHEN_READING: (f32, f32) = (-1.43, 1.01);
const DESK_READING: (f32, f32) = (1.49, 5.19);

struct Server {
    child: Child,
    _state: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

async fn bind() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

struct Socket(Box<WebSocketStream<TcpStream>>);

impl Socket {
    async fn accept(listener: &TcpListener) -> Self {
        let (stream, _) = listener.accept().await.unwrap();
        Self(Box::new(accept_async(stream).await.unwrap()))
    }

    async fn send(&mut self, value: Value) {
        self.0.send(Message::text(value.to_string())).await.unwrap();
    }

    async fn receive(&mut self) -> Option<Value> {
        let Some(Ok(Message::Text(text))) = self.0.next().await else { return None };
        Some(serde_json::from_str(&text).unwrap())
    }
}

struct Ha {
    replies: mpsc::Sender<Value>,
    requests: Receiver<Value>,
    reader: JoinHandle<()>,
    state_events: u64,
    service_events: u64,
    level: Option<u64>,
}

impl Drop for Ha {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Ha {
    async fn connect(listener: &TcpListener) -> Self {
        let mut peer = Socket::accept(listener).await;
        peer.send(json!({"type": "auth_required"})).await;
        assert_eq!(peer.receive().await.unwrap()["access_token"], "fake-home-assistant");
        peer.send(json!({"type": "auth_ok"})).await;
        let (send, requests) = mpsc::channel(16);
        let (replies, mut incoming) = mpsc::channel::<Value>(16);
        let reader = tokio::spawn(async move {
            loop {
                tokio::select! {
                    request = peer.receive() => {
                        let Some(request) = request else { break };
                        if send.send(request).await.is_err() {
                            break;
                        }
                    }
                    Some(value) = incoming.recv() => peer.send(value).await,
                }
            }
        });
        let mut this = Self { replies, requests, reader, state_events: 0, service_events: 0, level: None };
        let mut history_seen = false;
        let mut last_request = 0;
        while !history_seen || this.state_events == 0 || this.service_events == 0 {
            let request = this.request().await;
            let id = request["id"].as_u64().unwrap();
            assert!(id > last_request, "HA requires strictly increasing request IDs: {request}");
            last_request = id;
            let result = match request["type"].as_str().unwrap() {
                "subscribe_events" if request["event_type"] == "state_changed" => {
                    this.state_events = id;
                    Value::Null
                }
                "subscribe_events" if request["event_type"] == "call_service" => {
                    this.service_events = id;
                    Value::Null
                }
                "get_states" => json!([{
                    "entity_id": KITCHEN, "state": "off", "attributes": {
                        "supported_color_modes": ["color_temp"], "min_color_temp_kelvin": 2200,
                        "max_color_temp_kelvin": 6500
                    }
                }]),
                "history/history_during_period" => {
                    history_seen = true;
                    json!({})
                }
                other => panic!("unexpected setup request: {other}: {request}"),
            };
            this.result(id, result).await;
        }
        this
    }

    async fn request(&mut self) -> Value {
        timeout(Duration::from_secs(8), self.requests.recv())
            .await
            .expect("timed out waiting for a HA request")
            .expect("the bridge disconnected")
    }

    async fn result(&self, id: u64, result: Value) {
        self.replies
            .send(json!({
                "type": "result", "id": id, "success": true, "result": result
            }))
            .await
            .unwrap();
    }

    async fn event(&self, subscription: u64, kind: &str, data: Value, context: Value) {
        self.replies
            .send(json!({
                "type": "event", "id": subscription,
                "event": {"event_type": kind, "data": data, "origin": "LOCAL", "context": context, "time_fired": Timestamp::now().to_string()}
            }))
            .await
            .unwrap();
    }

    async fn state(&mut self, level: Option<u64>, context: &str, user: Option<&str>) {
        let context = json!({"id": context, "parent_id": null, "user_id": user});
        let state = |level: Option<u64>| {
            let mut attributes = json!({"supported_color_modes": ["color_temp"]});
            if let Some(brightness) = level {
                attributes["brightness"] = json!(brightness);
                attributes["color_mode"] = json!("color_temp");
                attributes["color_temp_kelvin"] = json!(3000);
            }
            json!({"entity_id": KITCHEN, "state": if level.is_some() {"on"} else {"off"}, "attributes": attributes})
        };
        let old_state = state(self.level);
        self.level = level;
        let mut new_state = state(level);
        new_state["context"] = context.clone();
        self.event(
            self.state_events,
            "state_changed",
            json!({"entity_id": KITCHEN, "old_state": old_state, "new_state": new_state}),
            context,
        )
        .await;
    }

    async fn service_event(&self, service: &str, context: &str, user: Option<&str>, level: Option<u64>) {
        let mut data = json!({"entity_id": [KITCHEN]});
        if let Some(level) = level {
            data["brightness"] = json!(level);
        }
        self.event(
            self.service_events,
            "call_service",
            json!({"domain": "light", "service": service, "service_data": data}),
            json!({"id": context, "parent_id": user.is_none().then_some("remote-button-event"), "user_id": user}),
        )
        .await;
    }

    async fn light_request(&mut self, service: &str) -> Value {
        let request = self.request().await;
        assert_eq!(request["type"], "call_service");
        assert_eq!(request["domain"], "light");
        assert_eq!(request["target"]["entity_id"], KITCHEN);
        assert_eq!(request["service"], service);
        request
    }

    async fn automatic(&mut self, service: &str, context: &str) {
        let request = self.light_request(service).await;
        let level = if service == "turn_on" {
            let brightness = request["service_data"]["brightness_pct"].as_u64().map(|level| (level * 255 + 50) / 100);
            assert!(brightness.is_some_and(|n| (1..=255).contains(&n)));
            brightness
        } else {
            None
        };
        // HA can send both echoes before it acknowledges the original call.
        self.service_event(service, context, Some("lares"), level).await;
        self.state(level, context, Some("lares")).await;
        self.result(request["id"].as_u64().unwrap(), json!({"context": {"id": context}})).await;
    }

    async fn no_service(&mut self, duration: Duration) {
        match timeout(duration, self.requests.recv()).await {
            Ok(Some(request)) => panic!("unexpected HA request: {request}"),
            Ok(None) => panic!("the bridge disconnected"),
            Err(_) => {}
        }
    }
}

async fn receive_radars(listeners: [TcpListener; 3]) -> [Socket; 3] {
    async fn radar(listener: TcpListener) -> Socket {
        let mut peer = Socket::accept(&listener).await;
        assert_eq!(peer.receive().await.unwrap()["method"], "Presence.LiveTrack");
        peer.send(json!({"id": 1, "result": null})).await;
        peer
    }
    let [kitchen, lounge, bedroom] = listeners;
    tokio::join!(radar(kitchen), radar(lounge), radar(bedroom)).into()
}

fn radar_event(point: Option<(f32, f32)>) -> Value {
    match point {
        Some((x, y)) => json!({
            "component": "presence", "event": "track",
            "object": [{"id": 7, "x": x, "y": y, "z": 0.0, "minz": 0.7, "maxz": 1.7}]
        }),
        None => json!({"component": "presence", "event": "no_track"}),
    }
}

async fn publish(radar: &mut Socket, point: Option<(f32, f32)>) {
    radar.send(json!({"method": "NotifyEvent", "params": {"events": [radar_event(point)]}})).await;
}

async fn track_until<T>(radar: &mut Socket, reading: (f32, f32), check: impl Future<Output = T>) -> T {
    tokio::select! {
        result = check => result,
        () = async {
            for _ in 0..20 {
                publish(radar, Some(reading)).await;
                sleep(SAMPLE).await;
            }
        } => panic!("the lighting check timed out during a continuous radar feed"),
    }
}

async fn setup() -> (Server, Ha, [Socket; 3]) {
    let state = tempfile::tempdir().unwrap();
    let recordings = [(KITCHEN_READING, [-4.2, -1.35]), (DESK_READING, [-0.95, 1.8])].map(|(raw, position)| {
        let observations: Vec<_> = (1..=16)
            .flat_map(|step| {
                ["Kitchen", "Lounge"].into_iter().enumerate().map(move |(index, sensor)| {
                    json!({
                        "elapsed_ms": 500 * step + 120 * index, "delay_ms": 0, "sensor": sensor,
                        "kind": "shelly", "event": radar_event(Some(raw))
                    })
                })
            })
            .collect();
        json!({
            "duration_ms": 9000, "observations": observations,
            "marks": [{"elapsed_ms": 0, "people": [{"slot": 0, "position": position, "posture": "Standing"}]}]
        })
    });
    fs::write(state.path().join("presence-calibration.json"), serde_json::to_vec(&recordings).unwrap()).unwrap();
    let upstream = bind().await;
    let sensors = [bind().await, bind().await, bind().await];
    let addresses: [_; 3] = array::from_fn(|i| sensors[i].local_addr().unwrap().to_string());
    let server = Server {
        child: Command::new(env!("CARGO_BIN_EXE_lares"))
            .arg("--server")
            .env("LARES_STATE_FILE", state.path().join("state.postcard"))
            .env("LARES_LISTEN_ADDR", "127.0.0.1:0")
            .env("LARES_ENV_FILE", "/dev/null")
            .env_remove("LARES_ACCESS_TOKEN")
            .env_remove("LARES_ACCESS_TOKEN_FILE")
            .env_remove("HA_ACCESS_TOKEN_FILE")
            .env_remove("LARES_LIGHT_MAP")
            .env("HA_ACCESS_TOKEN", "fake-home-assistant")
            .env("HA_WS_URL", format!("ws://{}/api/websocket", upstream.local_addr().unwrap()))
            .envs(
                ["LARES_RADAR_KITCHEN_ADDR", "LARES_RADAR_LOUNGE_ADDR", "LARES_RADAR_BEDROOM_ADDR"]
                    .into_iter()
                    .zip(addresses),
            )
            .spawn()
            .unwrap(),
        _state: state,
    };
    let (ha, mut peers) = tokio::join!(Ha::connect(&upstream), receive_radars(sensors));
    for peer in &mut peers {
        publish(peer, None).await;
    }
    (server, ha, peers)
}

async fn scenario(seconds: u64, run: impl Future<Output = ()>) {
    timeout(Duration::from_secs(seconds), run).await.expect("offline Lares scenario timed out");
}

#[tokio::test]
async fn map_room_controls_lights_until_a_remote_takes_over() {
    scenario(21, async {
        let (_server, mut ha, [mut kitchen, _lounge, _bedroom]) = setup().await;
        track_until(&mut kitchen, KITCHEN_READING, ha.automatic("turn_on", "auto-arrival-1")).await;
        let departure = Instant::now();
        // From the same radar and track ID, move the point out of the kitchen
        // polygon and into the lounge, rather than simulating global vacancy.
        let first_off = track_until(&mut kitchen, DESK_READING, ha.light_request("turn_off")).await;
        let attempted = Instant::now();
        assert!(departure.elapsed() >= Duration::from_secs(4), "departure must wait for the vacancy grace period");
        // HA acknowledged the call but the group never reported off. Lares retries
        // after a short delay if the room is still vacant and the light is on.
        ha.service_event("turn_off", "auto-departure-1", Some("lares"), None).await;
        ha.result(first_off["id"].as_u64().unwrap(), json!({"context": {"id": "auto-departure-1"}})).await;
        ha.automatic("turn_off", "auto-departure-retry").await;
        assert!(attempted.elapsed() >= Duration::from_millis(400), "off retry must wait for state feedback");

        track_until(&mut kitchen, KITCHEN_READING, ha.automatic("turn_on", "auto-arrival-2")).await;
        ha.service_event("turn_off", "remote-off", None, None).await;
        ha.state(None, "remote-off", None).await;
        // A normal short departure and re-entry cannot cancel Manual Off.
        publish(&mut kitchen, None).await;
        ha.no_service(Duration::from_millis(5700)).await;
        track_until(&mut kitchen, KITCHEN_READING, ha.no_service(Duration::from_secs(3))).await;
    })
    .await;
}

#[tokio::test]
async fn a_disconnected_radar_is_not_a_departure() {
    scenario(12, async {
        let (_server, mut ha, [mut kitchen, _lounge, _bedroom]) = setup().await;
        track_until(&mut kitchen, KITCHEN_READING, ha.automatic("turn_on", "arrival-before-disconnect")).await;
        // A real TCP disconnect is different to a radar reporting no person.
        drop(kitchen);
        ha.no_service(Duration::from_millis(5700)).await;
    })
    .await;
}
