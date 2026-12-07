use super::*;
use crate::net::{
    AirMetric, AirMonitor, EnergyReadings, Fan, Heater, HistorySample, POWER_BUCKETS, Purifier, SensorReading,
    lighting::ha::SERVICE_EVENTS,
};
use glam::vec2;
use tokio::sync::oneshot;

const LOUNGE_PM: &str = "sensor.lounge_starkvind_purifier_table_pm2_5";
const TEMPERATURE: &str = "sensor.vindstyrka_air_sensor_bedroom_temperature";
const KITCHEN_TEMPERATURE: &str = "sensor.vindstyrka_air_sensor_kitchen_temperature";
const LOUNGE_CO2: &str = "sensor.alpstuga_air_quality_monitor_carbon_dioxide";

async fn send(peer: &mut Socket, value: impl Serialize + Sync) {
    peer.json(&value).await.unwrap();
}

async fn receive(peer: &mut Socket) -> Value {
    peer.receive().await.unwrap()
}

async fn snapshot(client: &mut Socket, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    loop {
        if let Update::Snapshot(state) = client.receive::<Update>().await.unwrap()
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

async fn command(client: &mut Socket, group: &str, action: LevelAction) {
    send(client, Command::Level(LevelCommand { group: group.into(), action })).await;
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
    timeout(Duration::from_secs(5), async {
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
                    {"entity_id": LOUNGE_PM, "state": "0"},
                    {"entity_id": TEMPERATURE, "state": "20"},
                    {"entity_id": KITCHEN_TEMPERATURE, "state": "21.5"},
                    {"entity_id": LOUNGE_CO2, "state": "750"},
                    {"entity_id": TOWER_FAN, "state": "off", "attributes": {"percentage": 77, "preset_mode": "normal"}},
                    {"entity_id": "sensor.vindstyrka_air_sensor_bedroom_voc_index", "state": "82"},
                    {"entity_id": "binary_sensor.lounge_starkvind_purifier_table_replace_filter", "state": "on"},
                    {"entity_id": Purifier::Bedroom.entity(), "state": "off", "attributes": {"percentage": 20}},
                    {"entity_id": "sensor.smart_meter_electricity_power", "state": "389"},
                    {"entity_id": "sensor.smart_meter_electricity_import_today", "state": "23.2"},
                    {"entity_id": "sensor.smart_meter_electricity_cost_today", "state": "7.71"},
                    {"entity_id": "sensor.recycling_bin_days", "state": "2"},
                    {"entity_id": "sensor.black_bin_days", "state": "9"},
                    {"entity_id": HEATER_METER, "state": "0.6"},
                    {"entity_id": HEATER_SWITCH, "state": "on"}
                ]),
                true,
            )
            .await;

            let history = receive(&mut peer).await;
            assert_eq!(history["type"], "history/history_during_period");
            let entities = history["entity_ids"].as_array().unwrap();
            assert_eq!(entities.len(), 15);
            assert!(entities.contains(&json!(KITCHEN_TEMPERATURE)));
            assert!(entities.contains(&json!(LOUNGE_CO2)));
            let start = history["start_time"].as_str().unwrap().parse::<Timestamp>().unwrap().as_second();
            result(
                &mut peer,
                4,
                json!({(POWER_ENTITY): [
                    {"s": "120", "lu": start}, {"s": "300", "lu": start + 300},
                    {"s": "unavailable", "lu": start + 600}
                ], (LOUNGE_PM): [
                    {"s": "0", "lu": start}, {"s": "unavailable", "lu": start + HISTORY_WINDOW / 2}
                ], (TEMPERATURE): [
                    {"s": "20", "lu": start}, {"s": "21", "lu": start + HISTORY_WINDOW / 2}
                ], (KITCHEN_TEMPERATURE): [{"s": "21.5", "lu": start}],
                   (LOUNGE_CO2): [{"s": "750", "lu": start}]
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
            event(&mut peer, HEATER_METER, json!("861")).await;
            event(&mut peer, "sensor.recycling_bin_days", json!("0")).await;
            event(&mut peer, "sensor.black_bin_days", json!("unavailable")).await;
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
            assert_eq!(off, heater_command(off["id"].as_u64().unwrap(), "turn_off"));
            event(&mut peer, HEATER_SWITCH, json!("off")).await;
            event(&mut peer, HEATER_METER, json!("861")).await;
            let on = receive(&mut peer).await;
            assert!(started.elapsed() >= HEATER_CYCLE.saturating_sub(Duration::from_millis(50)));
            assert_eq!(on, heater_command(on["id"].as_u64().unwrap(), "turn_on"));
            result(&mut peer, on["id"].as_u64().unwrap(), Value::Null).await;
            event(&mut peer, HEATER_SWITCH, json!({"state": "on", "last_changed":"2026-12-06T12:00:01Z"})).await;
            event(&mut peer, HEATER_METER, json!({"state": "861", "last_changed":"2026-12-06T12:00:00Z"})).await;
            event(&mut peer, POWER_ENTITY, json!("410")).await;
            stale_seen.await.unwrap();
            event(&mut peer, HEATER_METER, json!({"state": "0.6", "last_changed":"2026-12-06T12:00:04Z"})).await;
            for (service, data, attributes) in [
                ("turn_on", json!({"preset_mode": "auto"}), json!({"percentage": 20, "preset_mode": "auto"})),
                ("set_percentage", json!({"percentage": 70}), json!({"percentage": 70})),
                ("set_preset_mode", json!({"preset_mode": "auto"}), json!({"percentage": 70, "preset_mode": "auto"})),
            ] {
                fan_service(&mut peer, Purifier::Bedroom.entity(), service, data).await;
                event(&mut peer, Purifier::Bedroom.entity(), json!({"state": "on", "attributes": attributes})).await;
            }
            fan_service(&mut peer, TOWER_FAN, "turn_on", Value::Null).await;
            event(&mut peer, TOWER_FAN, json!({"state": "on", "attributes": {"percentage": 77}})).await;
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
            fan_service(&mut peer, TOWER_FAN, "turn_on", json!({"preset_mode": "normal", "percentage": 55})).await;
            event(&mut peer, TOWER_FAN, json!({"state": "on", "attributes": {"percentage": 55}})).await;
            fan_service(&mut peer, TOWER_FAN, "turn_off", Value::Null).await;
            event(&mut peer, TOWER_FAN, json!("off")).await;
            restored_seen.await.unwrap();
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_address = listener.local_addr().unwrap();
        let (_sender, tracks) = watch::channel(Frame {
            tracks: vec![Track { id: 7, position: vec2(1.0, 3.0), height: Some(vec2(0.0, 1.75)) }],
            ..Frame::default()
        });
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
        let url = format!("ws://{bridge_address}/");
        for token in [None, Some("wrong-token")] {
            assert_eq!(Socket::connect(&url, token).await.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
        }
        let mut client = Socket::connect(&url, Some("test-lares-token")).await.unwrap();
        let Update::Snapshot(initial) = client.receive::<Update>().await.unwrap() else {
            panic!("expected snapshot");
        };
        let Update::Presence(tracks) = client.receive::<Update>().await.unwrap() else {
            panic!("expected presence");
        };
        assert_eq!(tracks[0].id, 7);
        assert_eq!(tracks[0].height, Some(vec2(0.0, 1.75)));
        let initial = if initial.power_history.is_some() {
            initial
        } else {
            snapshot(&mut client, |state| state.power_history.is_some()).await
        };
        assert_eq!(initial.lights["light.kitchen"].level, Some(0.0));
        let energy = EnergyReadings { watts: Some(389.0), today_kwh: Some(23.2), today_gbp: Some(7.71) };
        assert_eq!(initial.energy, energy);
        assert_eq!(initial.heater, Heater { powered: true, watts: Some(0.6) });
        assert_eq!(initial.bin_days, [Some(2), Some(9)]);
        let lounge = Fan { level: Some(0.6), auto: true, replace_filter: true };
        assert_eq!(initial.fans, [lounge, Fan { level: Some(0.0), ..Fan::default() }]);
        let sample = |time, value| HistorySample { time, value };
        for (sensor, current, history) in [
            (AirSensor::Purifier(Purifier::Lounge), 0.0, vec![sample(0.0, Some(0.0)), sample(0.5, None)]),
            (
                AirSensor::Monitor(AirMonitor::Bedroom, AirMetric::Temperature),
                20.0,
                vec![sample(0.0, Some(20.0)), sample(0.5, Some(21.0))],
            ),
            (AirSensor::Monitor(AirMonitor::Bedroom, AirMetric::Voc), 82.0, vec![]),
            (AirSensor::Monitor(AirMonitor::Kitchen, AirMetric::Temperature), 21.5, vec![sample(0.0, Some(21.5))]),
            (AirSensor::Monitor(AirMonitor::Lounge, AirMetric::CarbonDioxide), 750.0, vec![sample(0.0, Some(750.0))]),
        ] {
            let expected = SensorReading { current: Some(current), history: Some(history) };
            assert_eq!(*initial.air_reading(sensor), expected);
        }
        let history = initial.power_history.unwrap();
        assert_eq!(history.len(), POWER_BUCKETS);
        assert_eq!(history[..2], [Some(210.0), None]);
        command(&mut client, "light.local_kitchen", LevelAction::Set(0.5)).await;
        let pending = snapshot(&mut client, |state| state.lights["light.kitchen"].awaiting_brightness).await;
        assert!(pending.lights["light.kitchen"].level.is_none());
        received_pending.send(()).unwrap();
        let changed = snapshot(&mut client, |state| state.lights["light.kitchen"].kelvin == Some(2801)).await;
        assert_eq!(changed.lights["light.kitchen"].level, Some(128.0 / 255.0));
        assert_eq!(changed.energy.watts, Some(409.0));
        assert_eq!(changed.heater.watts, Some(861.0));
        assert_eq!(changed.bin_days, [Some(0), None]);
        command(&mut client, "light.local_kitchen", LevelAction::Toggle).await;
        send(&mut client, Command::StopHeater).await;
        send(&mut client, Command::StopHeater).await;
        let stale = snapshot(&mut client, |state| state.energy.watts == Some(410.0)).await;
        assert!(stale.heater.powered && stale.heater.watts.is_none());
        received_stale.send(()).unwrap();
        snapshot(&mut client, |state| state.heater.powered && state.heater.watts == Some(0.6)).await;
        command(&mut client, Purifier::Bedroom.entity(), LevelAction::Toggle).await;
        snapshot(&mut client, |state| state.fans[1].auto).await;
        command(&mut client, Purifier::Bedroom.entity(), LevelAction::Set(0.66)).await;
        snapshot(&mut client, |state| state.fans[1].level == Some(0.7)).await;
        command(&mut client, Purifier::Bedroom.entity(), LevelAction::Auto).await;
        snapshot(&mut client, |state| state.fans[1].auto).await;
        command(&mut client, TOWER_FAN, LevelAction::Toggle).await;
        snapshot(&mut client, |state| state.tower_fan.level == Some(0.77)).await;
        command(&mut client, TOWER_FAN, LevelAction::Auto).await;
        let auto = snapshot(&mut client, |state| state.tower_fan.auto).await;
        assert_eq!(auto.tower_oscillation(), Some(false));
        send(&mut client, Command::SetTowerOscillation(true)).await;
        let oscillating = snapshot(&mut client, |state| state.tower_oscillation() == Some(true)).await;
        assert!(oscillating.tower_fan.auto);
        command(&mut client, TOWER_FAN, LevelAction::Set(5.0 / 9.0)).await;
        snapshot(&mut client, |state| state.tower_fan.level == Some(0.55)).await;
        command(&mut client, TOWER_FAN, LevelAction::Toggle).await;
        snapshot(&mut client, |state| state.tower_fan.level == Some(0.0)).await;
        received_restored.send(()).unwrap();
        home_assistant.await.unwrap();
        bridge.abort();
    })
    .await
    .unwrap();
}
