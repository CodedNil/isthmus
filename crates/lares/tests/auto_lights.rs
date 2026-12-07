#![cfg(feature = "server")]

#[expect(dead_code, reason = "the fixtures only use the server side of the WebSocket transport")]
#[path = "../src/net/websocket.rs"]
mod websocket;

use serde_json::{Value, json};
use std::{
    array,
    process::{Child, Command},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::mpsc::{self, Receiver},
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use websocket::{Message, Socket, Writer};

const KITCHEN: &str = "light.kitchen_downlights";
const SAMPLE: Duration = Duration::from_millis(450);

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

async fn bind() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

async fn accept(listener: &TcpListener, path: &str) -> Socket {
    let (stream, _) = listener.accept().await.unwrap();
    Socket::accept_at(stream, path, None).await.unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManualFeed {
    Disabled,
    Available,
    Denied,
}

struct Ha {
    writer: Writer,
    requests: Receiver<Value>,
    reader: JoinHandle<()>,
    state_events: u64,
    service_events: Option<u64>,
    level: Option<u64>,
}

impl Drop for Ha {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Ha {
    async fn connect(listener: &TcpListener, feed: ManualFeed) -> Self {
        let mut peer = accept(listener, "/api/websocket").await;
        peer.writer.json(&json!({"type": "auth_required"})).await.unwrap();
        assert_eq!(peer.json::<Value>().await.unwrap()["access_token"], "fake-home-assistant");
        peer.writer.json(&json!({"type": "auth_ok"})).await.unwrap();
        let Socket { mut reader, writer } = peer;
        let (send, requests) = mpsc::channel(16);
        let reader = tokio::spawn(async move {
            while let Ok(Message::Text(text)) = reader.message().await {
                let request = serde_json::from_str(&text).unwrap();
                if send.send(request).await.is_err() {
                    break;
                }
            }
        });
        let mut this = Self { writer, requests, reader, state_events: 0, service_events: None, level: None };
        let mut history_seen = false;
        let mut last_request = 0;
        while !history_seen || this.state_events == 0 || feed != ManualFeed::Disabled && this.service_events.is_none() {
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
                    assert!(feed != ManualFeed::Disabled, "Auto lighting is opt-in");
                    this.service_events = Some(id);
                    if feed == ManualFeed::Denied {
                        this.writer
                            .json(&json!({
                                "id": id, "type": "result", "success": false,
                                "error": {"code": "unauthorized", "message": "Admin privileges required"}
                            }))
                            .await
                            .unwrap();
                        continue;
                    }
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

    async fn result(&mut self, id: u64, result: Value) {
        self.writer
            .json(&json!({
                "type": "result", "id": id, "success": true, "result": result
            }))
            .await
            .unwrap();
    }

    async fn event(&mut self, subscription: u64, kind: &str, data: Value, context: Value) {
        self.writer
            .json(&json!({
                "type": "event", "id": subscription,
                "event": {"event_type": kind, "data": data, "origin": "LOCAL", "context": context}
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

    async fn service_event(&mut self, service: &str, context: &str, user: Option<&str>, level: Option<u64>) {
        let Some(subscription) = self.service_events else { return };
        let mut data = json!({"entity_id": [KITCHEN]});
        if let Some(level) = level {
            data["brightness"] = json!(level);
        }
        self.event(
            subscription,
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
            let brightness = request["service_data"]["brightness_pct"]
                .as_u64()
                .map(|level| (level * 255 + 50) / 100)
                .or_else(|| request["service_data"]["brightness"].as_u64());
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
        let mut peer = accept(&listener, "/rpc").await;
        assert_eq!(peer.json::<Value>().await.unwrap()["method"], "Presence.LiveTrack");
        peer.writer.json(&json!({"id": 1, "result": null})).await.unwrap();
        peer
    }
    let [kitchen, lounge, bedroom] = listeners;
    let (kitchen, lounge, bedroom) = tokio::join!(radar(kitchen), radar(lounge), radar(bedroom));
    [kitchen, lounge, bedroom]
}

async fn publish(radar: &mut Socket, point: Option<(f32, f32)>) {
    let event = match point {
        Some((x, y)) => json!({
            "component": "presence", "event": "track",
            "object": [{"id": 7, "x": x, "y": y, "minz": 0.7, "maxz": 1.7}]
        }),
        None => json!({"component": "presence", "event": "no_track"}),
    };
    radar.writer.json(&json!({"method": "NotifyEvent", "params": {"events": [event]}})).await.unwrap();
}

async fn kitchen_track(radar: &mut Socket) {
    // Known calibration anchor at the centre of the authored kitchen polygon.
    let anchor = Some((-1.55, 1.03));
    publish(radar, anchor).await;
    sleep(SAMPLE).await;
    publish(radar, anchor).await;
}

async fn setup(feed: ManualFeed) -> (Server, Ha, [Socket; 3]) {
    let upstream = bind().await;
    let sensors = [bind().await, bind().await, bind().await];
    let addresses: [_; 3] = array::from_fn(|i| sensors[i].local_addr().unwrap().to_string());
    let server = Server(
        Command::new(env!("CARGO_BIN_EXE_lares"))
            .arg("--server")
            .env("LARES_LISTEN_ADDR", "127.0.0.1:0")
            .env("LARES_ENV_FILE", "/dev/null")
            .env_remove("LARES_ACCESS_TOKEN")
            .env_remove("LARES_ACCESS_TOKEN_FILE")
            .env_remove("HA_ACCESS_TOKEN_FILE")
            .env_remove("LARES_LIGHT_MAP")
            .env("HA_ACCESS_TOKEN", "fake-home-assistant")
            .env("HA_WS_URL", format!("ws://{}/api/websocket", upstream.local_addr().unwrap()))
            .env("LARES_AUTO_LIGHTS", if feed == ManualFeed::Disabled { "" } else { "1" })
            .envs(
                ["LARES_RADAR_KITCHEN_ADDR", "LARES_RADAR_LOUNGE_ADDR", "LARES_RADAR_BEDROOM_ADDR"]
                    .into_iter()
                    .zip(addresses),
            )
            .spawn()
            .unwrap(),
    );
    let (ha, mut peers) = tokio::join!(Ha::connect(&upstream, feed), receive_radars(sensors));
    for peer in &mut peers {
        publish(peer, None).await;
    }
    (server, ha, peers)
}

#[tokio::test]
async fn map_room_controls_lights_until_a_remote_takes_over() {
    timeout(Duration::from_secs(27), async {
        let (_server, mut ha, [mut kitchen, _lounge, _bedroom]) = setup(ManualFeed::Available).await;
        kitchen_track(&mut kitchen).await;
        ha.automatic("turn_on", "auto-arrival-1").await;
        let departure = Instant::now();
        // From the same radar and track ID, move the point out of the kitchen
        // polygon and into the lounge, rather than simulating global vacancy.
        let desk = Some((1.49, 5.19));
        publish(&mut kitchen, desk).await;
        ha.no_service(Duration::from_secs(2)).await;
        publish(&mut kitchen, desk).await;
        let first_off = ha.light_request("turn_off").await;
        let attempted = Instant::now();
        assert!(departure.elapsed() >= Duration::from_secs(4), "departure must wait for the vacancy grace period");
        // HA acknowledged the call but the group never reported off. Lares retries
        // after a short delay if the room is still vacant and the light is on.
        ha.service_event("turn_off", "auto-departure-1", Some("lares"), None).await;
        ha.result(first_off["id"].as_u64().unwrap(), json!({"context": {"id": "auto-departure-1"}})).await;
        ha.automatic("turn_off", "auto-departure-retry").await;
        assert!(attempted.elapsed() >= Duration::from_millis(400), "off retry must wait for state feedback");

        kitchen_track(&mut kitchen).await;
        ha.automatic("turn_on", "auto-arrival-2").await;
        ha.service_event("turn_off", "remote-off", None, None).await;
        ha.state(None, "remote-off", None).await;
        // A normal short departure and re-entry cannot cancel Manual Off.
        publish(&mut kitchen, None).await;
        ha.no_service(Duration::from_millis(5700)).await;
        kitchen_track(&mut kitchen).await;
        ha.no_service(Duration::from_millis(700)).await;

        ha.service_event("turn_on", "remote-on", None, Some(77)).await;
        ha.state(Some(77), "remote-on", None).await;
        publish(&mut kitchen, None).await;
        ha.no_service(Duration::from_millis(5700)).await;
    })
    .await
    .expect("offline lighting scenario did not finish");
}

#[tokio::test]
async fn auto_lights_are_disabled_unless_enabled() {
    timeout(Duration::from_secs(10), async {
        let (_server, mut ha, [mut kitchen, _lounge, _bedroom]) = setup(ManualFeed::Disabled).await;
        kitchen_track(&mut kitchen).await;
        ha.no_service(Duration::from_millis(800)).await;
    })
    .await
    .expect("offline disabled scenario did not finish");
}

#[tokio::test]
async fn a_disconnected_radar_is_not_a_departure() {
    timeout(Duration::from_secs(12), async {
        let (_server, mut ha, [mut kitchen, _lounge, _bedroom]) = setup(ManualFeed::Available).await;
        kitchen_track(&mut kitchen).await;
        ha.automatic("turn_on", "arrival-before-disconnect").await;
        // A real TCP disconnect is different to a radar reporting no person.
        drop(kitchen);
        ha.no_service(Duration::from_millis(5700)).await;
    })
    .await
    .expect("offline disconnect scenario did not finish");
}

#[tokio::test]
async fn unavailable_manual_event_feed_keeps_the_bridge_online_without_automating() {
    timeout(Duration::from_secs(10), async {
        let (_server, mut ha, [mut kitchen, _lounge, _bedroom]) = setup(ManualFeed::Denied).await;
        kitchen_track(&mut kitchen).await;
        ha.no_service(Duration::from_millis(800)).await;
    })
    .await
    .expect("offline rejected-subscription scenario did not finish");
}

#[tokio::test]
async fn a_remote_off_is_remembered_even_if_the_light_was_already_off() {
    timeout(Duration::from_secs(10), async {
        let (_server, mut ha, [mut kitchen, _lounge, _bedroom]) = setup(ManualFeed::Available).await;
        // HA does not emit state_changed for a light already off. The remote
        // still intended manual off, so the next entrance is suppressed.
        ha.service_event("turn_off", "remote-off-when-already-dark", None, None).await;
        kitchen_track(&mut kitchen).await;
        ha.no_service(Duration::from_millis(800)).await;
    })
    .await
    .expect("offline no-state-change remote scenario did not finish");
}
