use super::*;
use crate::{
    protocol::{
        AirMetric, AirMonitor, Door, EnergyReadings, Fan, Heater, HistorySample,
        LightGroup::Kitchen,
        Purifier, Snapshot, Update, decode,
        tracks::{Sensor, Track},
    },
    server::{calibration::Store, serve_with},
};
use glam::vec2;
use serde::Serialize;
use std::sync::Arc;
use tokio::{net::TcpListener, sync::oneshot};

const TEMPERATURE: &str = "sensor.vindstyrka_air_sensor_bedroom_temperature";

async fn send(peer: &mut Socket, value: impl Serialize + Sync) {
    peer.json(&value).await.unwrap();
}

async fn receive(peer: &mut Socket) -> Value {
    peer.receive().await.unwrap()
}

async fn plan(client: &mut Socket) -> Update {
    decode(&client.next().await.unwrap().unwrap()).unwrap()
}

async fn snapshot(client: &mut Socket, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    loop {
        if let Update::Snapshot(state) = plan(client).await
            && state.connected
            && ready(&state)
        {
            return state;
        }
    }
}

async fn event(peer: &mut Socket, id: &str, state: Value) {
    let state = if state.is_string() { json!({"state": state}) } else { state };
    send(peer, json!({"id": 1, "type": "event", "event": {"data": {"entity_id": id, "new_state": state}}})).await;
}

async fn result(peer: &mut Socket, id: u64, value: Value) {
    send(peer, json!({"type": "result", "id": id, "success": true, "result": value})).await;
}

async fn fan_service(peer: &mut Socket, entity: &str, service: &str, data: Value) {
    let command = receive(peer).await;
    assert_eq!(command["domain"], "fan");
    assert_eq!(command["target"]["entity_id"], entity);
    assert_eq!(command["service"], service);
    assert_eq!(command["service_data"], data);
}

async fn command(client: &mut Socket, device: DeviceId, action: LevelAction) {
    client.frame(&Command::Level(device, action)).await.unwrap();
}

/// Accepts the bridge and answers everything up to its state snapshot and service event subscription.
async fn handshake(upstream: TcpListener, states: Value, service_events: bool) -> Socket {
    let (stream, _) = upstream.accept().await.unwrap();
    let mut peer = Socket::accept(stream, "/api/websocket", None).await.unwrap();
    let subscription = |id: u64, event| json!({"id": id, "type": "subscribe_events", "event_type": event});
    send(&mut peer, json!({"type": "auth_required"})).await;
    assert_eq!(receive(&mut peer).await["access_token"], "test-token");
    send(&mut peer, json!({"type": "auth_ok"})).await;
    assert_eq!(receive(&mut peer).await, subscription(1, "state_changed"));
    result(&mut peer, 1, Value::Null).await;
    assert_eq!(receive(&mut peer).await["type"], "get_states");
    result(&mut peer, 2, states).await;
    assert_eq!(receive(&mut peer).await, subscription(SERVICE_EVENTS, "call_service"));
    send(&mut peer, json!({"type": "result", "id": SERVICE_EVENTS, "success": service_events})).await;
    peer
}

#[tokio::test]
async fn a_token_without_service_events_is_rejected() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        url: format!("ws://{}/api/websocket", upstream.local_addr().unwrap()),
        token: "test-token".into(),
        aliases: BTreeMap::new(),
    };
    let mut lighting = Lighting::new(&config.aliases).unwrap();
    let (opened, _peer) = tokio::join!(Bridge::open(&config, &mut lighting), handshake(upstream, json!([]), false));
    assert_eq!(opened.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn home_bridge() {
    Box::pin(timeout(Duration::from_secs(5), async {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = upstream.local_addr().unwrap();
        let (received_pending, pending_seen) = oneshot::channel();
        let (received_restored, restored_seen) = oneshot::channel();
        let (received_stale, stale_seen) = oneshot::channel();
        let home_assistant = tokio::spawn(async move {
            let mut peer = handshake(
                upstream,
                json!([
                    {"entity_id": "light.kitchen", "state": "off", "attributes": {"friendly_name": "Kitchen"}},
                    {"entity_id": Purifier::Lounge.entity(), "state": "on", "attributes": {"percentage": 60, "preset_mode": "auto"}},
                    {"entity_id": TEMPERATURE, "state": "20"},
                    {"entity_id": TOWER_FAN, "state": "on", "attributes": {"percentage": 77, "preset_mode": "normal"}},
                    {"entity_id": Purifier::Bedroom.entity(), "state": "off", "attributes": {"percentage": 20}},
                    {"entity_id": "sensor.smart_meter_electricity_power", "state": "389"},
                    {"entity_id": "sensor.smart_meter_electricity_import_today", "state": "23.2"},
                    {"entity_id": "sensor.smart_meter_electricity_cost_today", "state": "7.71"},
                    {"entity_id": Door::Entrance.entity(), "state": "off"},
                    {"entity_id": Door::Bedroom.entity(), "state": "on"},
                    {"entity_id": Door::Bathroom.entity(), "state": "off"},
                    {"entity_id": Door::Ensuite.entity(), "state": "unavailable"},
                    {"entity_id": HEATER_METER, "state": "0.6"},
                    {"entity_id": HEATER_SWITCH, "state": "on"}
                ]),
                true,
            )
            .await;

            let history = receive(&mut peer).await;
            assert_eq!(history["type"], "history/history_during_period");
            let entities = history["entity_ids"].as_array().unwrap();
            assert_eq!(entities.len(), AirSensor::ENTITIES.len() + 1 + Device::ALL.len());
            for device in Device::SMALL_APPLIANCES {
                assert!(entities.contains(&json!(device.power_entity())));
            }
            let start = history["start_time"].as_str().unwrap().parse::<Timestamp>().unwrap().as_second();
            result(
                &mut peer,
                4,
                json!({
                    (POWER_ENTITY): [{"s": "120", "lu": start}, {"s": "300", "lu": start + 300}],
                    (TEMPERATURE): [{"s": "20", "lu": start}, {"s": "21", "lu": start + HISTORY_WINDOW / 2}]
                }),
            )
            .await;
            let command = receive(&mut peer).await;
            assert_eq!(
                command,
                json!({"id": 5, "type": "call_service", "domain": "light", "service": "turn_on",
                    "target": {"entity_id": "light.kitchen"}, "service_data": {"brightness": 128}})
            );
            result(&mut peer, 5, Value::Null).await;
            event(&mut peer, "light.kitchen", json!("on")).await;
            pending_seen.await.unwrap();
            event(&mut peer, Door::Entrance.entity(), json!("on")).await;
            event(&mut peer, Door::Bedroom.entity(), json!("off")).await;
            event(&mut peer, Door::Bathroom.entity(), json!("unavailable")).await;
            event(&mut peer, Door::Ensuite.entity(), json!("on")).await;
            event(&mut peer, HEATER_METER, json!("861")).await;
            event(&mut peer, POWER_ENTITY, json!("409")).await;
            event(
                &mut peer,
                "light.kitchen",
                json!({"state": "on", "attributes": {
                    "brightness": 128, "color_mode": "color_temp", "color_temp_kelvin": 2801
                }}),
            )
            .await;
            let command = receive(&mut peer).await;
            assert_eq!(command["service"], "toggle");
            assert_eq!(command["target"]["entity_id"], "light.kitchen");
            assert!(command.get("service_data").is_none());
            let off = receive(&mut peer).await;
            let started = Instant::now();
            assert_eq!(off, heater_command("turn_off").request(off["id"].as_u64().unwrap()));
            event(&mut peer, HEATER_SWITCH, json!("off")).await;
            event(&mut peer, HEATER_METER, json!("861")).await;
            let on = receive(&mut peer).await;
            assert!(started.elapsed() >= HEATER_CYCLE.saturating_sub(Duration::from_millis(50)));
            assert_eq!(on, heater_command("turn_on").request(on["id"].as_u64().unwrap()));
            result(&mut peer, on["id"].as_u64().unwrap(), Value::Null).await;
            event(&mut peer, HEATER_SWITCH, json!({"state": "on", "last_changed":"2026-12-06T12:00:01Z"})).await;
            event(&mut peer, HEATER_METER, json!({"state": "861", "last_changed":"2026-12-06T12:00:00Z"})).await;
            event(&mut peer, POWER_ENTITY, json!("410")).await;
            stale_seen.await.unwrap();
            event(&mut peer, HEATER_METER, json!({"state": "0.6", "last_changed":"2026-12-06T12:00:04Z"})).await;
            let purifier = Purifier::Bedroom.entity();
            fan_service(&mut peer, purifier, "turn_on", json!({"preset_mode": "auto"})).await;
            event(&mut peer, purifier, json!({"state": "on", "attributes": {"preset_mode": "auto"}})).await;
            fan_service(&mut peer, TOWER_FAN, "set_preset_mode", json!({"preset_mode": "auto"})).await;
            event(
                &mut peer,
                TOWER_FAN,
                json!({"state": "on", "attributes": {"preset_mode": "auto", "oscillating": false}}),
            )
            .await;
            fan_service(&mut peer, TOWER_FAN, "oscillate", json!({"oscillating": true})).await;
            event(
                &mut peer,
                TOWER_FAN,
                json!({"state": "on", "attributes": {"preset_mode": "auto", "oscillating": true}}),
            )
            .await;
            restored_seen.await.unwrap();
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_address = listener.local_addr().unwrap();
        let (_sender, tracks) = watch::channel(Frame {
            tracks: vec![Track {
                id: 7,
                position: vec2(1.0, 3.0),
                height: Some(vec2(0.0, 1.75)),
                posture: None,
                facing: None,
                provisional: false,
                uncertainty: 0.2,
            }],
            timed_report: Some((Sensor::Kitchen, Instant::now())),
            ..Frame::default()
        });
        let (store, calibration) = Store::open(None).unwrap();
        let (calibration, _) = watch::channel(calibration);
        let bridge = tokio::spawn(serve_with(
            listener,
            Some(Config {
                url: format!("ws://{address}/api/websocket"),
                token: "test-token".into(),
                aliases: BTreeMap::from([(Kitchen.entity().into(), "light.kitchen".into())]),
            }),
            tracks,
            Some(Arc::from("test-lares-token")),
            None,
            (Arc::new(store), calibration),
        ));
        let url = format!("ws://{bridge_address}/");
        for token in [None, Some("wrong-token")] {
            assert_eq!(Socket::connect(&url, token).await.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
        }
        let mut client = Socket::connect(&url, Some("test-lares-token")).await.unwrap();
        let Update::Snapshot(_) = plan(&mut client).await else { panic!("expected snapshot") };
        let Update::History(_) = plan(&mut client).await else { panic!("expected history") };
        let Update::Presence(tracks, _, Some(timing)) = plan(&mut client).await else { panic!("expected timed presence") };
        assert_eq!(timing.sensor, Sensor::Kitchen);
        assert_eq!(tracks[0].id, 7);
        assert_eq!(tracks[0].height, Some(vec2(0.0, 1.75)));
        let initial = snapshot(&mut client, |state| state.light(Kitchen).is_some()).await;
        let graphs = loop {
            if let Update::History(graphs) = plan(&mut client).await
                && graphs.power.is_some()
            {
                break graphs;
            }
        };
        assert_eq!(initial.light(Kitchen).unwrap().level, Some(0.0));
        let energy = EnergyReadings { watts: Some(389.0), today_kwh: Some(23.2), today_gbp: Some(7.71) };
        assert_eq!(initial.energy, energy);
        assert_eq!(initial.heater, Heater { powered: true, watts: Some(0.6) });
        assert_eq!(initial.doors_open, [Some(false), Some(true), Some(false), None]);
        let lounge = Fan { level: Some(0.6), auto: true, replace_filter: false };
        assert_eq!(initial.fans, [lounge, Fan { level: Some(0.0), ..Fan::default() }]);
        let temperature = AirSensor::Monitor(AirMonitor::Bedroom, AirMetric::Temperature);
        assert_eq!(initial.air(temperature), Some(20.0));
        assert_eq!(graphs.air[temperature.index()], Some(vec![
            HistorySample { time: 0.0, value: Some(20.0) },
            HistorySample { time: 0.5, value: Some(21.0) },
        ]));
        assert_eq!(graphs.power.unwrap()[..2], [Some(120.0), Some(300.0)]);

        let kitchen = DeviceId::Light(Kitchen);
        command(&mut client, kitchen, LevelAction::Set(0.5)).await;
        let pending = snapshot(&mut client, |state| state.light(Kitchen).unwrap().awaiting_brightness).await;
        assert!(pending.light(Kitchen).unwrap().level.is_none());
        received_pending.send(()).unwrap();
        let changed = snapshot(&mut client, |state| state.light(Kitchen).unwrap().kelvin == Some(2801)).await;
        assert_eq!(changed.light(Kitchen).unwrap().level, Some(128.0 / 255.0));
        assert_eq!(changed.energy.watts, Some(409.0));
        assert_eq!(changed.heater.watts, Some(861.0));
        assert_eq!(changed.doors_open, [Some(true), Some(false), None, Some(true)]);
        command(&mut client, kitchen, LevelAction::Toggle).await;
        client.frame(&Command::StopHeater).await.unwrap();
        client.frame(&Command::StopHeater).await.unwrap();
        let stale = snapshot(&mut client, |state| state.energy.watts == Some(410.0)).await;
        assert!(stale.heater.powered && stale.heater.watts.is_none());
        received_stale.send(()).unwrap();
        snapshot(&mut client, |state| state.heater.powered && state.heater.watts == Some(0.6)).await;
        command(&mut client, DeviceId::Purifier(Purifier::Bedroom), LevelAction::Toggle).await;
        snapshot(&mut client, |state| state.fans[1].auto).await;
        command(&mut client, DeviceId::TowerFan, LevelAction::Auto).await;
        let auto = snapshot(&mut client, |state| state.tower_fan.auto).await;
        assert_eq!(auto.tower_oscillation(), Some(false));
        client.frame(&Command::SetTowerOscillation(true)).await.unwrap();
        let oscillating = snapshot(&mut client, |state| state.tower_oscillation() == Some(true)).await;
        assert!(oscillating.tower_fan.auto);
        received_restored.send(()).unwrap();
        home_assistant.await.unwrap();
        bridge.abort();
    }))
    .await
    .unwrap();
}
