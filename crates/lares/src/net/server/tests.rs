use super::*;
use crate::net::{BinDays, EnergyReadings, Heater, HistorySample, POWER_BUCKETS};
use tokio::sync::oneshot;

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
    send_json(peer, &json!({"id": 1, "type": "event", "event": {"data": {"entity_id": id, "new_state": state}}}))
        .await
        .unwrap();
}

async fn result(peer: &mut Socket, id: u64, value: Value) {
    let mut response = json!({"type": "result", "id": id, "success": true});
    if !value.is_null() {
        response["result"] = value;
    }
    send_json(peer, &response).await.unwrap();
}

async fn fan_service(peer: &mut Socket, service: &str, data: Value) {
    let command = receive(peer).await.unwrap();
    assert_eq!(command["domain"], "fan");
    assert_eq!(command["target"]["entity_id"], Purifier::Bedroom.entity());
    assert_eq!(command["service"], service);
    assert_eq!(command["service_data"], data);
}

async fn command(client: &mut Socket, group: &str, action: LevelAction) {
    send_json(client, &Command::LevelCommand(LevelCommand { group: group.into(), action })).await.unwrap();
}

/// Accepts the bridge and answers everything up to its state snapshot and service event subscription.
async fn handshake(upstream: TcpListener, states: Value, service_events: bool) -> Socket {
    let (stream, _) = upstream.accept().await.unwrap();
    let mut peer = Socket::accept_at(stream, "/api/websocket", None).await.unwrap();
    send_json(&mut peer, &json!({"type": "auth_required"})).await.unwrap();
    assert_eq!(receive(&mut peer).await.unwrap()["access_token"], "test-token");
    send_json(&mut peer, &json!({"type": "auth_ok"})).await.unwrap();
    assert_eq!(receive(&mut peer).await.unwrap(), subscribe_events(1, "state_changed"));
    result(&mut peer, 1, Value::Null).await;
    assert_eq!(receive(&mut peer).await.unwrap()["type"], "get_states");
    result(&mut peer, 2, states).await;
    assert_eq!(receive(&mut peer).await.unwrap(), subscribe_events(SERVICE_EVENTS, "call_service"));
    send_json(&mut peer, &json!({"type": "result", "id": SERVICE_EVENTS, "success": service_events})).await.unwrap();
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
    let (opened, _peer) = tokio::join!(open(&config, &mut lighting), handshake(upstream, json!([]), false));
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
                    {"entity_id": Purifier::Lounge.pm_entity(), "state": "0"},
                    {"entity_id": AirMetric::Temperature.entity(), "state": "20"},
                    {"entity_id": AirMetric::Voc.entity(), "state": "82"},
                    {"entity_id": Purifier::Lounge.filter_entity(), "state": "on"},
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

            let history = receive(&mut peer).await.unwrap();
            assert_eq!(history["type"], "history/history_during_period");
            assert_eq!(history["entity_ids"], json!(HISTORY_ENTITIES));
            let start = history["start_time"].as_str().unwrap().parse::<Timestamp>().unwrap().as_second();
            result(
                &mut peer,
                4,
                json!({(POWER_ENTITY): [
                    {"s": "120", "lu": start}, {"s": "300", "lu": start + 300},
                    {"s": "unavailable", "lu": start + 600}
                ], (Purifier::Lounge.pm_entity()): [
                    {"s": "0", "lu": start}, {"s": "unavailable", "lu": start + HISTORY_WINDOW / 2}
                ], (AirMetric::Temperature.entity()): [
                    {"s": "20", "lu": start}, {"s": "21", "lu": start + HISTORY_WINDOW / 2}
                ]}),
            )
            .await;
            let command = receive(&mut peer).await.unwrap();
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
            let command = receive(&mut peer).await.unwrap();
            assert_eq!(command["service"], "toggle");
            assert_eq!(command["target"]["entity_id"], "light.kitchen");
            assert!(command.get("service_data").is_none());
            let off = receive(&mut peer).await.unwrap();
            let started = Instant::now();
            assert_eq!(off, heater_command(off["id"].as_u64().unwrap(), "turn_off"));
            event(&mut peer, HEATER_SWITCH, json!("off")).await;
            event(&mut peer, HEATER_METER, json!("861")).await;
            let on = receive(&mut peer).await.unwrap();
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
                fan_service(&mut peer, service, data).await;
                event(&mut peer, Purifier::Bedroom.entity(), json!({"state": "on", "attributes": attributes})).await;
            }
            restored_seen.await.unwrap();
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_address = listener.local_addr().unwrap();
        let (_sender, tracks) = watch::channel(Frame {
            tracks: vec![Track { id: 7, position: [1.0, 3.0], height: Some([0.0, 1.75]) }],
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
        let authority = bridge_address.to_string();
        for token in [None, Some("wrong-token")] {
            assert!(matches!(
                Socket::connect_at(&authority, "/", token).await,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied
            ));
        }
        let mut client = Socket::connect_at(&authority, "/", Some("test-lares-token")).await.unwrap();
        let Update::Snapshot(initial) = client.receive::<Update>().await.unwrap() else {
            panic!("expected snapshot");
        };
        let Update::Presence { tracks } = client.receive::<Update>().await.unwrap() else {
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
        assert_eq!(initial.energy, EnergyReadings {
            watts: Some(389.0),
            today_kwh: Some(23.2),
            today_gbp: Some(7.71)
        });
        assert_eq!(initial.heater, Heater { powered: true, watts: Some(0.6) });
        assert_eq!(initial.bin_days, BinDays { blue: Some(2), black: Some(9) });
        assert_eq!(initial.purifiers, [Some(0.6), Some(0.0)]);
        assert!(initial.purifier_auto[0]);
        assert_eq!(initial.particulates[0].current, Some(0.0));
        assert!(initial.particulates[0].replace_filter);
        let temperature = &initial.bedroom_air[AirMetric::Temperature as usize];
        assert_eq!(temperature.current, Some(20.0));
        assert_eq!(temperature.history.as_ref().unwrap()[1].value, Some(21.0));
        assert_eq!(initial.bedroom_air[AirMetric::Voc as usize].current, Some(82.0));
        assert_eq!(initial.particulates[0].history.as_deref(), Some([
            HistorySample { time: 0.0, value: Some(0.0) },
            HistorySample { time: 0.5, value: None },
        ].as_slice()));
        let history = initial.power_history.unwrap();
        assert_eq!(history.len(), POWER_BUCKETS);
        assert_eq!(history[0].map(f32::to_bits), Some(210.0f32.to_bits()));
        assert!(history[1].is_none());
        command(&mut client, "light.local_kitchen", LevelAction::Set(0.5)).await;
        let pending = snapshot(&mut client, |state| state.lights["light.kitchen"].awaiting_brightness).await;
        assert!(pending.lights["light.kitchen"].level.is_none());
        received_pending.send(()).unwrap();
        let changed = snapshot(&mut client, |state| state.lights["light.kitchen"].kelvin == Some(2801)).await;
        assert_eq!(changed.lights["light.kitchen"].level.map(f32::to_bits), Some((128.0f32 / 255.0).to_bits()));
        assert_eq!(changed.energy.watts.map(f32::to_bits), Some(409.0f32.to_bits()));
        assert_eq!(changed.heater.watts.map(f32::to_bits), Some(861.0f32.to_bits()));
        assert_eq!(changed.bin_days.blue, Some(0));
        assert_eq!(changed.bin_days.black, None);
        command(&mut client, "light.local_kitchen", LevelAction::Toggle).await;
        send_json(&mut client, &Command::StopHeater).await.unwrap();
        send_json(&mut client, &Command::StopHeater).await.unwrap();
        let stale = snapshot(&mut client, |state| state.energy.watts == Some(410.0)).await;
        assert!(stale.heater.powered && stale.heater.watts.is_none());
        received_stale.send(()).unwrap();
        snapshot(&mut client, |state| state.heater.powered && state.heater.watts == Some(0.6)).await;
        command(&mut client, Purifier::Bedroom.entity(), LevelAction::Toggle).await;
        snapshot(&mut client, |state| state.purifier_auto[1]).await;
        command(&mut client, Purifier::Bedroom.entity(), LevelAction::Set(0.66)).await;
        snapshot(&mut client, |state| state.purifiers[Purifier::Bedroom as usize] == Some(0.7)).await;
        command(&mut client, Purifier::Bedroom.entity(), LevelAction::Auto).await;
        snapshot(&mut client, |state| state.purifier_auto[1]).await;
        received_restored.send(()).unwrap();
        home_assistant.await.unwrap();
        bridge.abort();
    })
    .await
    .unwrap();
}
