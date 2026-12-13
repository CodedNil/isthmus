use super::*;
use crate::{
    protocol::tracks::Sensor,
    server::radar::{Coverage, TrackedPresence},
};
use std::collections::BTreeMap;

#[expect(clippy::unnecessary_wraps, reason = "stands in for the entry scene callback")]
fn action() -> Option<Action> {
    Some(Action::On { brightness: 80, color: Color::Kelvin(3000) })
}

#[test]
fn map_rooms_and_lounge_halves() {
    let cases = [
        ([-4.3, 1.7], Some(LightGroup::Kitchen)),
        ([-0.45, 2.0], Some(LightGroup::Hall)),
        ([0.5, 0.5], Some(LightGroup::Hall)),
        ([-2.0, -0.8], Some(LightGroup::LoungeLeft)),
        ([-4.0, -0.8], Some(LightGroup::LoungeRight)),
        ([4.65, -1.40], None), // Bed is not a night-light presence trigger.
        ([3.2, -1.4], Some(LightGroup::Bedroom)),
        ([1.4, -2.4], Some(LightGroup::Bedroom)), // Ensuite.
        ([1.4, 2.7], None),                       // Main bathroom, not the hall's L-shaped footprint.
        ([4.2, 2.1], Some(LightGroup::Spare)),
        ([f32::NAN, 0.0], None),
    ];
    for (point, expected) in cases {
        assert_eq!(LightGroup::locate(point.into()), expected, "wrong map zone at {point:?}");
    }
}

#[test]
fn every_mapped_group_has_presence_and_an_override() {
    use crate::server::{home::Home, home_assistant::event::Call};
    let mut home = Home::new(&BTreeMap::new());
    home.snapshot.connected = true;
    let mut lighting = controller::Lighting::new(&BTreeMap::new()).unwrap();
    let now = Instant::now();
    let dark = Environment { sun_below: true, ..Environment::default() };
    for group in LightGroup::ALL {
        assert!(RoomId::ALL.iter().any(|room| room.lights().iter().any(|&(g, _)| g == group)));
        assert!(dark.turn_on(group, 20 * 60).is_some());
        let call = Call::new("light", group.entity(), "turn_off", None);
        lighting.manual(&call, group as u64, &home, now);
        assert!(lighting.publish_overrides(&mut home.snapshot, now));
        assert!(home.snapshot.light_overrides[group as usize].is_some());
    }
}

#[test]
fn bedroom_lighting_uses_observed_presence_outside_the_bed() {
    let origin = RoomId::plan_origin();
    let start = Instant::now();
    let plan = |point| (point - origin) * vec2(1.0, -1.0);
    let detection = |point| Detection { sensor: Sensor::Bedroom, position: plan(point) };
    let zone = LightGroup::Bedroom;
    let dark = Environment { sun_below: true, ..Environment::default() };
    let night_scene = || dark.turn_on(zone, 23 * 60);
    let mut visit = Visit::default();
    let observe = |now, point: Vec2| {
        let detection = detection(point);
        let frame = Frame {
            people: vec![TrackedPresence { seen: now, detection, previous: None, estimate: None }],
            ..Frame::default()
        };
        readings(&frame, origin, start, now)[zone as usize].0
    };
    assert_eq!(visit.desired(observe(start, vec2(4.65, -1.40)), start, night_scene), None);
    let point_off_bed = vec2(3.2, -1.40);
    let out_of_bed = start + Duration::from_secs(1);
    assert_eq!(visit.desired(observe(out_of_bed, point_off_bed), out_of_bed, night_scene), None);
    let later = out_of_bed + ARRIVAL;
    assert_eq!(
        visit.desired(observe(later, point_off_bed), later, night_scene),
        Some(Action::On { brightness: 3, color: Color::Kelvin(2202) }),
    );
}

#[test]
fn a_current_estimate_can_move_a_confirmed_person_across_zones() {
    let origin = RoomId::plan_origin();
    let seen = Instant::now();
    let plan = |point| (point - origin) * vec2(1.0, -1.0);
    let hall = plan(vec2(0.5, 0.5));
    let kitchen = plan(vec2(-4.2, 1.5));
    let zone = LightGroup::Kitchen as usize;
    let mut frame = Frame {
        people: vec![TrackedPresence {
            seen,
            detection: Detection { sensor: Sensor::Kitchen, position: hall },
            previous: Some(hall),
            estimate: Some((kitchen, 0.2)),
        }],
        ..Frame::default()
    };
    let now = seen + Duration::from_millis(200);
    assert_eq!(
        readings(&frame, origin, seen, now)[zone],
        (Reading::Confirmed(seen), Some(Detection { sensor: Sensor::Kitchen, position: kitchen }),)
    );
    assert_eq!(readings(&frame, origin, seen, seen + QUERY_AGE + Duration::from_millis(1))[zone].0, Reading::Unknown);
    frame.people[0].estimate = Some((kitchen, 2.0));
    assert_eq!(readings(&frame, origin, seen, now)[zone].0, Reading::Unknown);
    frame.people[0].estimate = Some((kitchen, 0.2));
    frame.people[0].previous = None;
    assert_eq!(readings(&frame, origin, seen, now)[zone].0, Reading::Occupied(seen));
}

#[test]
fn an_entry_needs_new_samples_and_exit_needs_confirmed_vacancy() {
    let start = Instant::now();
    let origin = RoomId::plan_origin();
    let mut frame = Frame {
        coverage: [Coverage::Empty(start + Duration::from_secs(1)); 3],
        untrained: [true; 3],
        ..Frame::default()
    };
    let bedroom = LightGroup::Bedroom as usize;
    assert_eq!(readings(&frame, origin, start, start)[bedroom].0, Reading::Unknown);
    frame.untrained[Sensor::Bedroom as usize] = false;
    assert_eq!(readings(&frame, origin, start, start)[bedroom].0, Reading::Empty);

    let mut visit = Visit::default();
    let arrived = start + ARRIVAL;
    for at in [start, arrived] {
        assert_eq!(visit.desired(Reading::Occupied(start), at, action), None, "entry needs another sample");
    }
    let on = visit.desired(Reading::Occupied(arrived), arrived, action).unwrap();
    assert_eq!(visit.drive(on, Some(false), arrived), action());
    assert_eq!(visit.drive(on, Some(true), arrived + RETRY), None);

    let away = arrived + Duration::from_secs(2);
    for (reading, at) in
        [(Reading::Empty, away), (Reading::Unknown, away + DEPARTURE), (Reading::Empty, away + DEPARTURE * 2)]
    {
        assert_eq!(visit.desired(reading, at, action), None, "vacancy evidence must be continuous");
    }
    let due = away + DEPARTURE * 3;
    let off = visit.desired(Reading::Empty, due, action).unwrap();
    for (actual, delay, expected) in [
        (Some(true), Duration::ZERO, Some(off)),
        (None, RETRY.saturating_sub(Duration::from_millis(1)), None),
        (None, RETRY, Some(off)),
        (Some(true), RETRY * 2, None),
        (Some(false), RETRY * 2, None),
    ] {
        assert_eq!(visit.drive(off, actual, due + delay), expected, "off retry at {delay:?}");
    }
    assert_eq!(off, Action::Off);
    assert!(!visit.managed);
}

#[test]
fn manual_off_requires_ten_uninterrupted_minutes_and_on_leaves_room_lit_for_an_hour() {
    let start = Instant::now();
    let mut visit = Visit::default();
    visit.manual(false, start);
    assert_eq!(visit.desired(Reading::Empty, start, action), None);
    let arrived = start + MANUAL_OFF_VACANCY - Duration::from_secs(1);
    visit.desired(Reading::Occupied(arrived), arrived, action);
    assert_eq!(visit.desired(Reading::Occupied(arrived + ARRIVAL), arrived + ARRIVAL, action), None);
    assert_eq!(visit.manual, Manual::Off);
    let away = arrived + Duration::from_secs(60);
    visit.desired(Reading::Empty, away, action);
    visit.desired(Reading::Empty, away + MANUAL_OFF_VACANCY, action);
    assert_eq!(visit.manual, Manual::Auto);

    visit.manual(true, away);
    assert_eq!(visit.desired(Reading::Empty, away + MANUAL_ON - Duration::from_secs(1), action), None);
    assert_eq!(visit.desired(Reading::Empty, away + MANUAL_ON, action), Some(Action::Off));

    visit.manual(true, away);
    assert_eq!(visit.desired(Reading::Unknown, away + MANUAL_ON, action), None);
}

#[test]
fn schedules_match_the_prototype_at_boundaries() {
    let rain = Environment { rain: Some(70.0), ..Environment::default() };
    assert_eq!(rain.turn_on(LightGroup::Hall, 7 * 60), Some(Action::On { brightness: 10, color: Color::RainBlue }));
    assert_eq!(rain.turn_on(LightGroup::Hall, 9 * 60), Some(Action::On { brightness: 57, color: Color::Kelvin(3000) }));
    assert_eq!(rain.turn_on(LightGroup::Hall, 10 * 60), action());
    assert_eq!(rain.turn_on(LightGroup::Hall, 19 * 60), action());
    assert_eq!(
        rain.turn_on(LightGroup::Kitchen, 22 * 60),
        Some(Action::On { brightness: 40, color: Color::Kelvin(3000) })
    );
    assert_eq!(rain.turn_on(LightGroup::Bedroom, 23 * 60), None);
    let dark = Environment { sun_below: true, ..Environment::default() };
    assert_eq!(
        dark.turn_on(LightGroup::Bedroom, 22 * 60),
        Some(Action::On { brightness: 3, color: Color::Kelvin(2202) })
    );
    assert_eq!(
        dark.turn_on(LightGroup::Bedroom, 7 * 60),
        Some(Action::On { brightness: 25, color: Color::Kelvin(2700) })
    );
}

#[test]
fn override_snapshot_follows_policy_across_disconnect_and_expiration() {
    use crate::{
        protocol::LightOverride,
        server::{home::Home, home_assistant::event::Call},
    };
    let mut lighting = controller::Lighting::new(&BTreeMap::new()).unwrap();
    let start = Instant::now();
    let mut home = Home::new(&BTreeMap::new());
    home.snapshot.connected = true;
    let kitchen = LightGroup::Kitchen as usize;
    let command = |zone: LightGroup, service| Call::new("light", zone.devices().target, service, None);
    lighting.manual(&command(LightGroup::Kitchen, "turn_on"), 4, &home, start);
    assert!(lighting.publish_overrides(&mut home.snapshot, start));
    assert_eq!(home.snapshot.light_overrides[kitchen], Some(LightOverride::On));

    home.snapshot.connected = false;
    assert!(lighting.publish_overrides(&mut home.snapshot, start));
    assert_eq!(home.snapshot.light_overrides, [None; _]);
    home.snapshot.connected = true;
    lighting.reconnect(controller::Conditions::default(), &home, start);
    assert!(lighting.publish_overrides(&mut home.snapshot, start));
    assert_eq!(home.snapshot.light_overrides[kitchen], Some(LightOverride::On));
    assert!(lighting.publish_overrides(&mut home.snapshot, start + MANUAL_ON));
    assert_eq!(home.snapshot.light_overrides, [None; _]);
}
