use super::*;
use crate::net::{radar::Coverage, tracks::Track};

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
        assert_eq!(Zone::locate(point), expected, "wrong map zone at {point:?}");
    }
}

#[test]
fn position_and_health_are_independent() {
    let origin = RoomId::plan_origin();
    let now = Instant::now();
    let point = |x, y| [x - origin[0], origin[1] - y];
    let frame = Frame {
        tracks: vec![Track { id: 1, position: point(-4.2, 1.5), height: None }, Track {
            id: 2,
            position: point(-2.5, -0.8),
            height: None,
        }],
        seen: vec![now, now],
        coverage: [Coverage::Tracking(now), Coverage::Empty(now + Duration::from_secs(30)), Coverage::Unknown],
    };
    assert_eq!(readings(&frame, origin, now), [
        Reading::Unknown,
        Reading::Occupied(now),
        Reading::Occupied(now),
        Reading::Empty,
        Reading::Unknown,
    ]);
    assert_eq!(readings(&frame, origin, now + STALE), [Reading::Unknown; 5]);
}

#[test]
fn an_entry_needs_new_samples_and_exit_needs_confirmed_vacancy() {
    let start = Instant::now();
    let mut visit = Visit::default();
    assert_eq!(visit.desired(Reading::Occupied(start), start, action), None);
    assert_eq!(visit.desired(Reading::Occupied(start), start + ARRIVAL, action), None);
    let arrived = start + ARRIVAL;
    let on = visit.desired(Reading::Occupied(arrived), arrived, action);
    assert_eq!(visit.drive(on, Some(false), arrived), Some((action().unwrap(), false)));
    assert_eq!(visit.drive(on, Some(true), arrived + RETRY), None);

    let away = arrived + Duration::from_secs(2);
    assert_eq!(visit.desired(Reading::Empty, away, action), None);
    assert_eq!(visit.desired(Reading::Unknown, away + DEPARTURE, action), None);
    let away = away + DEPARTURE * 2;
    assert_eq!(visit.desired(Reading::Empty, away, action), None);
    let off = visit.desired(Reading::Empty, away + DEPARTURE, action);
    let due = away + DEPARTURE;
    assert_eq!(visit.drive(off, Some(true), due), Some((Action::Off, false)));
    assert_eq!(visit.drive(off, None, due + RETRY - Duration::from_millis(1)), None);
    assert_eq!(visit.drive(off, None, due + RETRY), Some((Action::Off, true)));
    assert_eq!(visit.drive(off, Some(true), due + RETRY * 2), None);
    assert_eq!(visit.drive(off, Some(false), due + RETRY * 2), None);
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
