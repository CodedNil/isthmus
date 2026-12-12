use super::*;
use crate::{
    floor_plan::model::{self, Kind, Object, Room},
    protocol::{DeviceId, Door, Heater, Light, LightGroup, Purifier, Snapshot},
    render::{
        overlay::{equipment, history, power},
        pipeline::prepare_font,
    },
};

const VIEW: Vec2 = Vec2::new(1100.0, 700.0);
const SUNLIT: f64 = 1_782_043_200.0;

fn room() -> Room {
    let [a, b, c, d] = [(-2.0, -2.0), (2.0, -2.0), (2.0, 2.0), (-2.0, 2.0)].map(Vec2::from);
    Room::new(Vec2::ZERO, &[a, b, c, d], Kind::Floorboards)
}

fn app(rooms: &[Room]) -> App {
    prepare_font();
    App::new(Scene::new(rooms, SUNLIT), VIEW)
}

/// A room with two bulbs on one dimmable group and one that is not controlled.
fn lit_room(level: impl Into<Option<f32>>) -> (App, [usize; 2]) {
    let room = room().downlights(LightGroup::Hall, &[(0.0, 0.0), (0.5, 0.0)]).downlights(None, &[(-0.5, 0.0)]);
    let mut app = app(&[room]);
    if let Some(level) = level.into() {
        sync_room(&mut app, level);
    }
    point_at(&mut app, 0);
    (app, [0, 1])
}

fn light(level: impl Into<Option<f32>>, dimmable: bool) -> Snapshot {
    let level = level.into();
    let light = Light { level, awaiting_brightness: level.is_none(), kelvin: None, rgb: None, dimmable };
    let mut snapshot = Snapshot { connected: true, ..Snapshot::default() };
    snapshot.lights[LightGroup::Hall as usize] = Some(light);
    snapshot
}

fn sync_room(app: &mut App, level: f32) {
    app.scene.sync_home(&light(level, true));
    app.scene.advance_lights(1.0);
}

fn point_at(app: &mut App, index: usize) -> Vec2 {
    let (center, _) = app.scene.marker(app.view, index);
    app.pointer_moved(center);
    center
}

fn dimmer(app: &mut App, now: Instant) -> LightDimmer {
    app.advance(now, 0.0);
    app.overlays.dimmer
}

fn level_action(app: &App) -> (DeviceId, LevelAction) {
    let [Command::Level(device, action)] = app.commands[..] else { panic!("expected one command") };
    (device, action)
}

#[track_caller]
fn assert_near(value: f32, expected: f32) {
    assert!((value - expected).abs() < 0.001, "{value} is not {expected}");
}

#[test]
fn heater_button() {
    let mut app = app(&model::rooms());
    app.scene.home.heater = Heater { powered: true, watts: Some(861.0) };
    let heater = app.scene.device(DeviceId::Heater).unwrap();
    let cap = point_at(&mut app, heater);
    app.pointer_moved(cap - Vec2::Y * 5.0);
    let now = Instant::now();
    for commit in [false, true] {
        app.press(now, false);
        app.release(now, commit);
        assert_eq!(app.commands.len(), usize::from(commit));
    }
    assert!(matches!(app.commands[0], Command::StopHeater));
    app.scene.home.heater.watts = Some(0.6);
    assert!(!app.hovering_control());
}

#[test]
fn purifier_slider() {
    for fan in Purifier::ALL {
        let mut app = app(&model::rooms());
        app.scene.home.fans[fan as usize].level = Some(0.2);
        let index = app.scene.device(DeviceId::Purifier(fan)).unwrap();
        let now = Instant::now();
        let held = now + LIGHT_HOLD;
        let hold = |app: &mut App| {
            app.commands.clear();
            let origin = point_at(app, index);
            app.press(now, false);
            (origin, dimmer(app, held))
        };
        let (origin, slider) = hold(&mut app);
        assert!(slider.active() && slider.fan());
        assert_near(slider.radius, 16.0);
        app.pointer_moved(origin - Vec2::Y * (slider.track.y - slider.track.x) * 0.46);
        app.release(held, true);
        assert_eq!(level_action(&app), (DeviceId::Purifier(fan), LevelAction::Set(0.7)));
        assert_near(app.scene.airflow()[1 + fan as usize], 0.2);

        let (origin, slider) = hold(&mut app);
        let left = origin.x - slider.auto_left;
        app.pointer_moved(vec2(left, origin.y));
        assert!(!dimmer(&mut app, held).auto);
        app.pointer_moved(vec2(left, slider.track.y));
        assert!(dimmer(&mut app, held).auto);
        app.release(held, true);
        assert_eq!(level_action(&app).1, LevelAction::Auto);

        app.scene.home.fans[fan as usize].auto = true;
        let (_, slider) = hold(&mut app);
        assert!(slider.auto && slider.handle.x < slider.rail_x);
        app.release(held, true);
        assert_eq!(app.commands, []);
    }
}

#[test]
fn tower_fan_slider() {
    let mut app = app(&model::rooms());
    let fan = app.scene.device(DeviceId::TowerFan).unwrap();
    point_at(&mut app, fan);
    assert!(app.scene.control_at(app.view, app.pointer).is_none());

    app.scene.home.tower_fan.level = Some(0.0);
    let now = Instant::now();
    app.press(now, false);
    app.release(now, true);
    assert_eq!(level_action(&app), (DeviceId::TowerFan, LevelAction::Toggle));

    app.commands.clear();
    app.scene.home.tower_fan.level = Some(0.77);
    app.press(now, false);
    let held = now + LIGHT_HOLD;
    let slider = dimmer(&mut app, held);
    let travel = slider.track.y - slider.track.x;
    assert!(slider.active() && slider.fan());
    assert_near((slider.track.y - slider.handle.y) / travel, 7.0 / 9.0);
    app.pointer_moved(app.pointer + Vec2::Y * travel * (2.0 / 9.0));
    app.release(held, true);
    assert_eq!(level_action(&app), (DeviceId::TowerFan, LevelAction::Set(5.0 / 9.0)));
}

#[test]
fn tower_fan_oscillation_control_tracks_confirmed_state() {
    let mut app = app(&model::rooms());
    let tower = app.scene.device(DeviceId::TowerFan).unwrap();
    app.scene.home.tower_fan.auto = true;
    app.scene.home.tower_fan_oscillating = Some(false);
    assert!(app.scene.airflow().w > 0.0);
    let (center, radius) = app.scene.marker(app.view, tower);
    let control = center - Vec2::X * (radius.max(13.0) + 20.0);
    app.pointer_moved(control);
    let now = Instant::now();
    assert!(app.hovering_control());
    app.press(now, false);
    app.release(now, true);
    assert!(matches!(app.commands.as_slice(), [Command::SetTowerOscillation(true)]));
    assert_eq!(app.scene.home.tower_oscillation(), Some(false));
}

/// Opens the meter graph by hovering or tapping the cupboard, then inspects a point on it.
#[test]
fn power_graph() {
    for (touch, viewport) in [(false, VIEW), (true, vec2(390.0, 844.0))] {
        let mut app = app(&model::rooms());
        app.resize(viewport);
        app.scene.home.energy.watts = Some(389.0);
        let now = Instant::now();
        let room = app.scene.meter_room().unwrap().bounds;
        let point = |app: &mut App, point| {
            app.pointer_moved(point);
            if touch {
                app.pointer_left();
                app.press(now, true);
                app.release(now, true);
            }
        };
        let meter = app.view.project(room.center(), 0.0).0;
        point(&mut app, meter);
        app.advance(now, 0.06);
        let opening = app.overlays.readout.opacity();
        assert!(opening > 0.0 && opening < 1.0);
        app.advance(now, 0.1);
        app.advance(now, 0.1);
        let plot = power::graph(&app.scene, app.view, app.overlays.readout).unwrap().plot;
        point(&mut app, plot.point(vec2(0.75, 0.5)));
        app.advance(now, 0.1);
        assert!(!app.is_pressing());
        let time = history::probe(plot, app.pointer);
        assert_near(app.overlays.readout.probe.unwrap(), time);
        assert_near(app.overlays.readout.opacity(), 1.0);
        if !touch {
            app.pointer_left();
            for _ in 0..3 {
                app.advance(now, 0.1);
            }
            assert_near(app.overlays.readout.opacity(), 0.0);
            assert!(app.overlays.room_glow.iter().sum::<f32>() < 1.0);
        }
    }
}

#[test]
fn rotating_the_view_keeps_device_controls_aligned() {
    let mut app = app(&model::rooms());
    app.scene.home.tower_fan.level = Some(0.0);
    let tower = app.scene.device(DeviceId::TowerFan).unwrap();
    let before = point_at(&mut app, tower);
    let now = Instant::now();
    app.press(now, false);
    assert!(app.is_pressing());

    app.resize(vec2(390.0, 844.0));
    app.release(now, true);
    assert_eq!(app.commands, []);
    assert!(point_at(&mut app, tower).distance(before) > 20.0);
    app.press(now, false);
    app.release(now, true);
    assert_eq!(level_action(&app), (DeviceId::TowerFan, LevelAction::Toggle));
}

#[test]
fn room_crossfade() {
    let rooms = [-4.0, 4.0].map(|x| Room { position: Vec2::X * x, ..room() });
    let mut app = app(&rooms);
    let now = Instant::now();
    let hover = |app: &mut App, room: usize, dt| {
        app.pointer_moved(app.view.project(rooms[room].position, 0.0).0);
        app.advance(now, dt);
        app.overlays.room_glow
    };
    let before = hover(&mut app, 0, 0.1);
    let after = hover(&mut app, 1, 0.05);
    assert!(after[0] > 0.0 && after[0] < before[0] && after[1] > 0.0);
}

#[test]
fn light_cursor() {
    let (mut app, _) = lit_room(None);
    assert!(!app.hovering_control());
    sync_room(&mut app, 0.0);
    assert!(app.hovering_control());
    app.pointer_left();
    assert!(!app.hovering_control());
    point_at(&mut app, 0);
    app.scene.sync_home(&Snapshot::default());
    assert!(!app.hovering_control());
}

#[test]
fn light_fade() {
    let (mut app, _) = lit_room(0.0);
    let scene = &mut app.scene;
    scene.sync_home(&light(1.0, true));
    assert_near(scene.objects[0].emission, 0.0);
    assert!(scene.advance_lights(0.025));
    let rising = scene.objects[0].emission;
    assert!((0.4..0.6).contains(&rising));
    scene.sync_home(&light(0.0, true));
    assert!(scene.advance_lights(0.025));
    assert!((0.0..rising).contains(&scene.objects[0].emission));
    assert!(!scene.advance_lights(1.0));
    assert_near(scene.objects[0].emission, 0.0);

    // A light that reports its power before its brightness must not flash.
    scene.sync_home(&light(None, true));
    scene.advance_lights(0.056);
    assert_near(scene.objects[0].emission, 0.0);
    let dimmed = 29.0 / 255.0;
    scene.sync_home(&light(dimmed, true));
    let mut previous = 0.0;
    for _ in 0..16 {
        scene.advance_lights(0.016);
        let level = scene.objects[0].emission;
        assert!((previous..=dimmed).contains(&level));
        previous = level;
    }
    assert_near(previous, dimmed);
}

#[test]
fn group_toggle() {
    let (mut app, bulbs) = lit_room(None);
    assert_eq!(app.scene.light_sources().count(), 2);
    let now = Instant::now();
    let click = |app: &mut App| {
        app.press(now, false);
        app.release(now + Duration::from_millis(60), true);
    };
    click(&mut app);
    assert!(app.commands.is_empty(), "controls are disabled before a snapshot");
    sync_room(&mut app, 0.5);
    click(&mut app);
    assert_eq!(level_action(&app), (DeviceId::Light(LightGroup::Hall), LevelAction::Toggle));
    for (index, expected) in bulbs.into_iter().zip([0.5, 0.5]).chain([(2, 0.0)]) {
        assert_near(app.scene.objects[index].emission, expected);
    }
    app.scene.sync_home(&Snapshot::default());
    assert_near(app.scene.objects[0].emission, 0.0);
    click(&mut app);
    assert_eq!(app.commands.len(), 1, "controls are disabled after disconnect");
}

#[test]
fn non_dimmable_lights_still_toggle_after_a_hold() {
    let (mut app, _) = lit_room(None);
    app.scene.sync_home(&light(0.0, false));
    let now = Instant::now();
    let released = now + LIGHT_HOLD * 2;
    app.press(now, false);
    assert!(!dimmer(&mut app, released).active());
    app.release(released, true);
    assert_eq!(level_action(&app).1, LevelAction::Toggle);
}

#[test]
fn bulb_history_on_hover_and_touch_hold() {
    let (mut app, _) = lit_room(0.5);
    let now = Instant::now();
    let origin = app.pointer;
    app.advance(now, 0.0);
    assert_eq!(app.overlays.detail, Some(Detail::Light(0)));

    app.press(now, true);
    app.pointer_left();
    let held = now + LIGHT_HOLD;
    app.advance(held, 0.0);
    assert_eq!(app.overlays.detail, Some(Detail::Light(0)));
    assert!(!app.overlays.dimmer.active());
    app.release(held, true);
    assert_eq!(app.commands, []);
    app.advance(held, 0.0);
    assert_eq!(app.overlays.detail, Some(Detail::Light(0)));

    app.press(held, true);
    app.release(held, true);
    app.advance(held, 0.0);
    assert_eq!(app.overlays.detail, None);
    assert_eq!(app.commands, []);

    app.press(held, true);
    app.pointer_moved(origin - Vec2::Y * 40.0);
    app.pointer_left();
    app.advance(held, 0.0);
    assert_eq!(app.overlays.detail, None);
    assert!(app.overlays.dimmer.active());
    app.release(held, true);
    assert!(matches!(level_action(&app), (DeviceId::Light(LightGroup::Hall), LevelAction::Set(level)) if level > 0.5));
}

#[test]
fn dimmer_drag() {
    let (mut app, bulbs) = lit_room(0.5);
    let origin = app.pointer;
    let camera = app.view;
    let now = Instant::now() + Duration::from_secs(1);
    app.press(now, false);
    app.pointer_moved(origin + Vec2::new(10.0, 1.0));
    assert!(!dimmer(&mut app, now).active());
    app.pointer_moved(origin - Vec2::Y * 40.0);
    let slider = dimmer(&mut app, now);
    assert!(slider.active() && app.view == camera);
    for index in bulbs {
        assert_near(app.scene.objects[index].emission, 0.5);
    }
    app.release(now + Duration::from_millis(60), true);
    let level = 0.5 + 40.0 / (slider.track.y - slider.track.x);
    assert!(matches!(level_action(&app).1, LevelAction::Set(value) if (value - level).abs() < 0.001));
}

#[test]
fn dimmer_anchor() {
    let (mut app, _) = lit_room(0.5);
    let origin = app.pointer;
    let now = Instant::now();
    app.press(now, false);
    assert!(!dimmer(&mut app, now).active());
    let slider = dimmer(&mut app, now + LIGHT_HOLD);
    assert!(slider.active() && slider.handle.distance(origin) < 0.001);
    let dragged = origin - Vec2::Y * (slider.track.y - slider.track.x) * 0.25;
    app.pointer_moved(dragged);
    assert!(dimmer(&mut app, now + LIGHT_HOLD).handle.distance(dragged) < 0.001);
    let released = now + LIGHT_HOLD + Duration::from_secs_f32(DIMMER_OPEN);
    app.release(released, true);
    let exiting = dimmer(&mut app, released + Duration::from_secs_f32(DIMMER_CLOSE * 0.5));
    assert!(exiting.active() && exiting.handle.distance(dragged) < 0.001);
    assert_near(exiting.closing, 0.5);
    assert!(!dimmer(&mut app, released + Duration::from_secs_f32(DIMMER_CLOSE + 0.01)).active());
    assert_near(app.scene.objects[0].emission, 0.5);
    assert!(matches!(level_action(&app).1, LevelAction::Set(value) if (value - 0.75).abs() < 0.001));

    point_at(&mut app, 0);
    app.press(now, false);
    dimmer(&mut app, now + LIGHT_HOLD);
    app.pointer_moved(origin + Vec2::Y * 300.0);
    sync_room(&mut app, 0.42);
    app.release(now + LIGHT_HOLD, false);
    assert_eq!(app.commands.len(), 1, "a cancelled drag sends nothing");
    assert_near(app.scene.objects[0].emission, 0.42);
}

#[test]
fn door_hover() {
    let mut app = app(&[room().door(Vec2::new(2.0, 0.0), 90.0, 0.8, None)]);
    let closed = app.scene.objects[0];
    let hinge = |door: Object| door.pos.truncate() - door.axis * door.size.x * 0.5;
    let now = Instant::now();
    point_at(&mut app, 0);
    app.advance(now, 0.10);
    assert_eq!(app.scene.geometry_revision, 1);
    for _ in 0..3 {
        app.advance(now, 0.10);
    }
    let open = app.scene.objects[0];
    assert!(open.pos.distance(closed.pos) > 0.10);
    assert!(hinge(open).distance(hinge(closed)) < 0.0001);
    assert_eq!(app.scene.geometry_revision, 3);
    app.pointer_left();
    for _ in 0..3 {
        app.advance(now, 0.10);
    }
    assert!(app.scene.objects[0].pos.distance(closed.pos) < 0.0001);
    assert_eq!((app.scene.geometry_revision, app.scene.lighting_revision), (6, 0));
}

#[test]
fn contact_sensors_move_only_their_own_doors() {
    let mut app = app(&model::rooms());
    let now = Instant::now();
    let indices = Door::ALL.map(|door| app.scene.device(DeviceId::Door(door)).unwrap());
    let closed = indices.map(|index| app.scene.objects[index]);
    let mut snapshot = Snapshot { connected: true, doors_open: [Some(false); Door::ALL.len()], ..Snapshot::default() };
    let hinge = |door: Object| door.pos.truncate() - door.axis * door.size.x * 0.5;
    for (slot, index) in indices.into_iter().enumerate() {
        snapshot.doors_open[slot] = Some(true);
        app.scene.sync_home(&snapshot);
        app.advance(now, 0.1);
        let intermediate = app.scene.objects[index].pos.distance(closed[slot].pos);
        for _ in 0..2 {
            app.advance(now, 0.1);
        }
        let open = app.scene.objects[index];
        assert!(intermediate > 0.0 && intermediate < open.pos.distance(closed[slot].pos));
        assert!((open.axis.dot(closed[slot].axis) - 23f32.to_radians().cos()).abs() < 0.0001);
        assert!(hinge(open).distance(hinge(closed[slot])) < 0.0001);
        for (other, index) in indices.into_iter().enumerate().filter(|(other, _)| *other != slot) {
            assert!(app.scene.objects[index].pos.distance(closed[other].pos) < 0.0001);
        }

        snapshot.doors_open[slot] = None;
        app.scene.sync_home(&snapshot);
        app.advance(now, 0.1);
        assert!(app.scene.objects[index] == open);

        snapshot.doors_open[slot] = Some(false);
        app.scene.sync_home(&snapshot);
        point_at(&mut app, index);
        for _ in 0..3 {
            app.advance(now, 0.1);
        }
        assert!(app.scene.objects[index].pos.distance(closed[slot].pos) < 0.0001);
        app.pointer_left();
    }
}

#[test]
fn equipment_details_stay_near_the_device_and_support_hover_and_tap() {
    use crate::protocol::equipment::Device;
    for touch in [true, false] {
        let mut app = app(&model::rooms());
        app.resize(if touch { vec2(412.0, 784.0) } else { VIEW });
        app.scene.home.connected = true;
        app.scene.home.equipment.watts[Device::Kettle as usize] = Some(1200.0);
        let item = app.scene.objects[app.scene.device(DeviceId::Equipment(Device::Kettle)).unwrap()];
        let center = app.view.project(item.pos.truncate(), item.pos.z + item.size.z * 0.5).0;
        let now = Instant::now();
        app.pointer_moved(center);
        let card = equipment::card(&app.scene, app.view, Device::Kettle).unwrap();
        assert!(!card.contains(center));
        assert!(card.min.cmpge(Vec2::ZERO).all());
        assert!(card.max.cmple(app.view.viewport).all());
        if !touch {
            app.advance(now, 0.1);
            assert_eq!(app.overlays.detail, Some(Detail::Equipment(Device::Kettle)));
            app.pointer_left();
            app.advance(now, 0.1);
            assert_eq!(app.overlays.detail, None);
            app.pointer_moved(center);
        }
        app.press(now, touch);
        app.release(now, true);
        app.pointer_left();
        app.advance(now, 0.1);
        assert_eq!(app.overlays.detail, Some(Detail::Equipment(Device::Kettle)));
        app.scene.sync_home(&Snapshot::default());
        app.advance(now, 0.1);
        assert_eq!(app.overlays.detail, None);
    }
}
