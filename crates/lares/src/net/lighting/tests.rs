use super::*;
use crate::net::{radar::Coverage, tracks::Track};

#[expect(clippy::unnecessary_wraps, reason = "stands in for the entry scene callback")]
fn action() -> Option<Action> {
    Some(Action::On { brightness: 80, color: Color::Kelvin(3000) })
}

#[test]
fn map_rooms_and_lounge_halves() {
    let cases = [
        ([-4.3, 1.7], Some(Zone::Kitchen)),
        ([-0.45, 2.0], Some(Zone::Hall)),
        ([0.5, 0.5], Some(Zone::Hall)),
        ([-2.0, -0.8], Some(Zone::LoungeLeft)),
        ([-4.0, -0.8], Some(Zone::LoungeRight)),
        ([4.65, -1.40], None), // Bed is not a night-light presence trigger.
        ([3.2, -1.4], Some(Zone::Bedroom)),
        ([1.4, -2.4], Some(Zone::Bedroom)), // Ensuite.
        ([1.4, 2.7], None),                 // Main bathroom, not the hall's L-shaped footprint.
        ([4.2, 2.1], None),                 // Spare room remains manual.
        ([f32::NAN, 0.0], None),
    ];
    for (point, expected) in cases {
        assert_eq!(Zone::locate(point.into()), expected, "wrong map zone at {point:?}");
    }
}

#[test]
fn position_and_health_are_independent() {
    use crate::net::tracks::Sensor;
    use Reading::{Empty, Occupied, Unknown};
    let origin = RoomId::plan_origin();
    let now = Instant::now();
    let track = |id, x, y| Track { id, position: vec2(x - origin.x, origin.y - y), height: None };
    let frame = Frame {
        tracks: vec![track(1, -4.2, 1.5), track(2, -2.5, -0.8)],
        seen: vec![(now, Detection { sensor: Sensor::Kitchen, position: Vec2::ZERO }); 2],
        coverage: [Coverage::Tracking(now), Coverage::Empty(now + Duration::from_secs(30)), Coverage::Unknown],
    };
    assert_eq!(readings(&frame, origin, now, now).map(|(reading, _)| reading), [
        Unknown,
        Occupied(now),
        Occupied(now),
        Empty,
        Unknown
    ]);
    assert_eq!(readings(&frame, origin, now, now + STALE).map(|(reading, _)| reading), [Unknown; 5]);
}

#[test]
fn an_entry_needs_new_samples_and_exit_needs_confirmed_vacancy() {
    let start = Instant::now();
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
    assert_eq!(rain.turn_on(Zone::Hall, 7 * 60), Some(Action::On { brightness: 10, color: Color::RainBlue }));
    assert_eq!(rain.turn_on(Zone::Hall, 9 * 60), Some(Action::On { brightness: 57, color: Color::Kelvin(3000) }));
    assert_eq!(rain.turn_on(Zone::Hall, 10 * 60), action());
    assert_eq!(rain.turn_on(Zone::Hall, 19 * 60), action());
    assert_eq!(rain.turn_on(Zone::Kitchen, 22 * 60), Some(Action::On { brightness: 40, color: Color::Kelvin(3000) }));
    assert_eq!(rain.turn_on(Zone::Bedroom, 23 * 60), None);
    let dark = Environment { sun_below: true, ..Environment::default() };
    assert_eq!(dark.turn_on(Zone::Bedroom, 22 * 60), Some(Action::On { brightness: 3, color: Color::Kelvin(2202) }));
    assert_eq!(dark.turn_on(Zone::Bedroom, 7 * 60), Some(Action::On { brightness: 25, color: Color::Kelvin(2700) }));
}
