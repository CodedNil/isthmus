use super::{
    App,
    controls::{DIMMER_CLOSE, DIMMER_OPEN, LIGHT_HOLD},
};
use crate::{
    home::{self, Material, Object, Room},
    net::{Command, Heater, LevelAction, LevelCommand, Light, Purifier, Snapshot},
    render::{LightDimmer, Scene, SunSettings},
};
use isthmus::glam::Vec2;
use std::time::{Duration, Instant};

fn test_scene(rooms: &[Room]) -> Scene {
    Scene::new_at(rooms, 0.0, SunSettings::default())
}

fn full_plan() -> App {
    App::from_scene(test_scene(&home::rooms()))
}

fn light_room(positions: &[(f32, f32)]) -> Room {
    Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).downlights("light.room", positions)
}

fn hold(app: &mut App, origin: Vec2, size: Vec2, now: Instant) -> LightDimmer {
    app.pointer_moved(origin, size);
    app.begin_press(now);
    app.advance_light_press(now + LIGHT_HOLD);
    app.globals_at(size, now + LIGHT_HOLD).dimmer
}

fn light_request(app: &App) -> &LevelCommand {
    let Command::LevelCommand(request) = &app.commands[0] else { panic!("expected light command") };
    request
}

#[test]
fn heater_button() {
    let mut app = full_plan();
    let size = Vec2::new(1100.0, 700.0);
    app.scene.heater_state = Some(Heater { powered: true, watts: Some(861.0) });
    let heater = app.scene.objects[app.scene.heater.unwrap()];
    let (center, _) = app.camera.perspective(size).project(heater.pos.truncate());
    app.pointer_moved(center + size * 0.5 - Vec2::Y * 5.0, size);
    app.pointer_pressed();
    app.pointer_cancelled();
    assert!(app.commands.is_empty());
    app.pointer_pressed();
    app.pointer_released();
    assert!(matches!(&app.commands[..], [Command::StopHeater]));
    app.scene.heater_state = Some(Heater { powered: true, watts: Some(0.6) });
    assert!(!app.over_heater_button());
}

#[test]
fn purifier_slider() {
    for fan in Purifier::ALL {
        let mut app = full_plan();
        let viewport = Vec2::new(1100.0, 700.0);
        app.scene.sync_home(&Snapshot { connected: true, purifiers: [Some(0.2), Some(0.2)], ..Snapshot::default() });
        let index = app.scene.purifiers[fan as usize].unwrap();
        let (origin, _) = app.scene.control_marker(app.camera.perspective(viewport), index);
        let origin = origin + viewport * 0.5;
        let now = Instant::now();
        let dimmer = hold(&mut app, origin, viewport, now);
        assert!(dimmer.active() && dimmer.fan() && (dimmer.radius - 16.0).abs() < 0.001);
        app.pointer_moved(origin - Vec2::Y * (dimmer.track.y - dimmer.track.x) * 0.46, viewport);
        app.finish_press(now + LIGHT_HOLD, true);
        assert_eq!(light_request(&app).group, fan.entity());
        assert_eq!(light_request(&app).action, LevelAction::Set(0.7));
        assert!((app.scene.airflow()[1 + fan as usize] - 0.2).abs() < 0.001);

        app.commands.clear();
        let dimmer = hold(&mut app, origin, viewport, now);
        let left = origin - Vec2::X * dimmer.auto_left;
        app.pointer_moved(left, viewport);
        assert!(!app.globals(viewport).dimmer.auto);
        app.pointer_moved(Vec2::new(left.x, dimmer.track.y), viewport);
        assert!(app.globals(viewport).dimmer.auto);
        app.finish_press(now + LIGHT_HOLD, true);
        assert_eq!(light_request(&app).action, LevelAction::Auto);

        app.commands.clear();
        let mut auto = [false; 2];
        auto[fan as usize] = true;
        app.scene.sync_home(&Snapshot {
            connected: true,
            purifiers: [Some(0.2), Some(0.2)],
            purifier_auto: auto,
            ..Snapshot::default()
        });
        let dimmer = hold(&mut app, origin, viewport, now);
        assert!(dimmer.auto && dimmer.handle.x < dimmer.rail_x);
        app.finish_press(now + LIGHT_HOLD, true);
        assert!(app.commands.is_empty());
    }
}

#[test]
fn power_hover() {
    let mut app = full_plan();
    let size = Vec2::new(1100.0, 700.0);
    let (projected, scale) = app.camera.perspective(size).project(app.scene.power_meter.unwrap().0);
    app.scene.energy.watts = Some(389.0);
    app.pointer_moved(projected + size * 0.5 + Vec2::new(0.52, 0.34) * scale, size);
    app.advance_hover(0.06, size);
    let opening = app.globals(size).power_hover;
    assert!((0.0..1.0).contains(&opening));
    let meter = app.scene.power_meter.unwrap().1;
    assert!(app.scene.room_regions[meter].glow > 0.0);
    let plot = app.power_graph(size).unwrap().plot;
    app.pointer_moved(plot.center(), size);
    app.advance_hover(0.02, size);
    assert!((app.globals(size).power_probe - 0.5).abs() < 0.01);
    app.pointer_moved(projected + size * 0.5 + Vec2::Y * (0.35 * scale), size);
    app.advance_hover(0.06, size);
    assert!(app.globals(size).power_hover > opening);
    app.pointer_left();
    app.advance_hover(0.1, size);
    app.advance_hover(0.1, size);
    assert!(app.globals(size).power_hover <= f32::EPSILON);
    assert!(app.scene.room_regions[meter].glow <= f32::EPSILON);
}

#[test]
fn room_crossfade() {
    let rooms = [
        Room::new(Vec2::new(-2.0, 0.0), Vec2::splat(2.0), Material::Paint),
        Room::new(Vec2::new(2.0, 0.0), Vec2::splat(2.0), Material::Paint),
    ];
    let mut app = App::from_scene(Scene::new_at(&rooms, 0.0, SunSettings::default()));
    let size = Vec2::new(1000.0, 600.0);
    let camera = app.camera.perspective(size);
    app.pointer_moved(size * 0.5 + camera.project(rooms[0].position).0, size);
    app.advance_hover(0.1, size);
    let old_glow = app.scene.room_regions[0].glow;
    app.pointer_moved(size * 0.5 + camera.project(rooms[1].position).0, size);
    app.advance_hover(0.05, size);
    assert!((0.0..old_glow).contains(&app.scene.room_regions[0].glow));
    assert!(app.scene.room_regions[1].glow > 0.0);
}

#[test]
fn graph_scrub() {
    let mut app = full_plan();
    let size = Vec2::new(1000.0, 600.0);
    let (offset, scale) = app.camera.perspective(size).project(app.scene.power_meter.unwrap().0);
    app.scene.energy.watts = Some(510.0);
    let readout = size * 0.5 + offset - Vec2::Y * (0.18 * scale);
    app.pointer_moved(readout, size);
    app.pointer_left();
    app.pointer_pressed();
    app.pointer_released();
    for _ in 0..3 {
        app.advance_hover(0.1, size);
    }
    let plot = app.power_graph(size).unwrap().plot;
    app.pointer_moved(plot.min + plot.size() * Vec2::new(0.75, 0.5), size);
    app.pointer_left();
    app.pointer_pressed();
    app.pointer_released();
    app.advance_hover(0.1, size);
    assert!(!app.is_dragging());
    assert!((app.globals(size).power_probe - 0.75).abs() < 0.01);
}

fn point_at_bulb(app: &mut App) -> (usize, Vec2) {
    let viewport = Vec2::new(1200.0, 800.0);
    let index = app.scene.light_entity_list()[0].1 as usize;
    let (center, _) = app.scene.control_marker(app.camera.perspective(viewport), index);
    app.pointer_moved(center + viewport * 0.5, viewport);
    (index, viewport)
}

fn room_lights(level: f32) -> Snapshot {
    let mut snapshot = Snapshot { connected: true, ..Snapshot::default() };
    snapshot.lights.insert("light.room".into(), Light {
        name: None,
        level: Some(level),
        awaiting_brightness: false,
        kelvin: None,
        rgb: None,
        dimmable: true,
    });
    snapshot
}

fn sync_room(app: &mut App, level: f32) {
    app.scene.sync_home(&room_lights(level));
    app.scene.advance_lights(1.0);
}

#[cfg(not(target_os = "android"))]
#[test]
fn light_cursor() {
    let room = light_room(&[(0.0, 0.0)]);
    let mut app = App::from_scene(test_scene(&[room]));
    point_at_bulb(&mut app);
    assert!(!app.hovering_control());
    sync_room(&mut app, 0.0);
    assert!(app.hovering_control());
    app.pointer_left();
    assert!(!app.hovering_control());
    point_at_bulb(&mut app);
    app.scene.sync_home(&Snapshot::default());
    assert!(!app.hovering_control());
}

#[test]
fn light_fade() {
    let room = light_room(&[(0.0, 0.0)]);
    let mut scene = test_scene(&[room]);
    let index = scene.light_entity_list()[0].1 as usize;
    scene.sync_home(&room_lights(1.0));
    assert!(scene.objects[index].emission < 0.001);
    assert!(scene.advance_lights(0.025));
    let rising = scene.objects[index].emission;
    assert!((0.4..0.6).contains(&rising));
    scene.sync_home(&room_lights(0.0));
    assert!(scene.advance_lights(0.025));
    assert!((0.0..rising).contains(&scene.objects[index].emission));
    assert!(!scene.advance_lights(1.0));
    assert!(scene.objects[index].emission < 0.001);
}

#[test]
fn missing_brightness() {
    let room = light_room(&[(0.0, 0.0)]);
    let mut scene = test_scene(&[room]);
    let index = scene.light_entity_list()[0].1 as usize;
    let mut pending = room_lights(0.0);
    let light = pending.lights.get_mut("light.room").unwrap();
    light.level = None;
    light.awaiting_brightness = true;

    scene.sync_home(&room_lights(0.0));
    scene.sync_home(&pending);
    scene.advance_lights(0.056);
    assert!(scene.objects[index].emission < 0.001);

    let dimmed = 29.0 / 255.0;
    scene.sync_home(&room_lights(dimmed));
    let mut previous = 0.0;
    for _ in 0..16 {
        scene.advance_lights(0.016);
        let level = scene.objects[index].emission;
        assert!((previous..=dimmed).contains(&level));
        previous = level;
    }
    assert!((scene.objects[index].emission - dimmed).abs() < 0.001);
}

#[test]
fn group_toggle() {
    let room = light_room(&[(0.0, 0.0), (0.5, 0.0)]).downlights(None, &[(-0.5, 0.0)]);
    let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
    let (first, _) = point_at_bulb(&mut app);
    let second = app.scene.light_entity_list()[1].1 as usize;
    assert_eq!(app.scene.light_entity_list().len(), 2);
    assert_eq!(app.scene.light_sources().count(), 2);

    let now = Instant::now();
    app.begin_press(now);
    app.finish_press(now + Duration::from_millis(60), true);
    assert!(app.commands.is_empty(), "controls are disabled before a snapshot");
    sync_room(&mut app, 0.5);
    app.begin_press(now);
    app.finish_press(now + Duration::from_millis(60), true);
    assert_eq!(app.commands.len(), 1);
    assert_eq!(light_request(&app).group, "light.room");
    assert_eq!(light_request(&app).action, LevelAction::Toggle);
    assert!((app.scene.objects[first].emission - 0.5).abs() < 0.001);
    assert!((app.scene.objects[second].emission - 0.5).abs() < 0.001);
    assert!(app.scene.objects[second + 1].emission.abs() < 0.001);

    app.scene.sync_home(&Snapshot::default());
    assert!(app.scene.objects[first].emission.abs() < 0.001);
    app.begin_press(now);
    app.finish_press(now + Duration::from_millis(60), true);
    assert_eq!(app.commands.len(), 1, "controls are disabled after disconnect");
}

#[test]
fn non_dimmable_lights_still_toggle_after_a_hold() {
    let mut app = App::from_scene(test_scene(&[light_room(&[(0.0, 0.0)])]));
    let mut snapshot = room_lights(0.0);
    snapshot.lights.get_mut("light.room").unwrap().dimmable = false;
    app.scene.sync_home(&snapshot);
    let (_, viewport) = point_at_bulb(&mut app);
    let now = Instant::now();
    let released = now + LIGHT_HOLD * 2;

    app.begin_press(now);
    app.advance_light_press(released);
    assert!(!app.globals_at(viewport, released).dimmer.active());
    app.finish_press(released, true);
    assert_eq!(light_request(&app).action, LevelAction::Toggle);
}

#[test]
fn dimmer_drag() {
    let room = light_room(&[(0.0, 0.0), (0.5, 0.0)]);
    let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
    sync_room(&mut app, 0.5);
    let (first, viewport) = point_at_bulb(&mut app);
    let second = app.scene.light_entity_list()[1].1 as usize;
    let origin = app.pointer;
    let camera = app.camera;
    let now = Instant::now() + Duration::from_secs(1);
    app.begin_press(now);
    app.pointer_moved(origin + Vec2::new(10.0, 1.0), viewport);
    assert!(!app.globals(viewport).dimmer.active());
    app.pointer_moved(origin - Vec2::Y * 40.0, viewport);
    let dimmer = app.globals(viewport).dimmer;
    assert!(dimmer.active() && app.camera == camera);
    let level = 0.5 + 40.0 / (dimmer.track.y - dimmer.track.x);
    assert!((app.scene.objects[first].emission - 0.5).abs() < 0.001);
    assert!((app.scene.objects[second].emission - 0.5).abs() < 0.001);
    app.finish_press(now + Duration::from_millis(60), true);
    assert!(matches!(light_request(&app).action, LevelAction::Set(value) if (value - level).abs() < 0.001));
    sync_room(&mut app, level);
    assert!((app.scene.objects[first].emission - level).abs() < 0.001);
}

#[test]
fn dimmer_anchor() {
    let room = light_room(&[(0.0, 0.0)]);
    let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
    sync_room(&mut app, 0.5);
    let (index, viewport) = point_at_bulb(&mut app);
    let origin = app.pointer;
    let now = Instant::now();
    app.begin_press(now);
    assert!(!app.globals(viewport).dimmer.active());
    app.advance_light_press(now + LIGHT_HOLD);
    let dimmer = app.globals(viewport).dimmer;
    assert!(dimmer.active() && dimmer.handle.distance(origin) < 0.001);
    let travel = (dimmer.track.y - dimmer.track.x) * 0.25;
    app.pointer_moved(origin - Vec2::Y * travel, viewport);
    assert!((app.scene.objects[index].emission - 0.5).abs() < 0.001);
    assert!(app.globals(viewport).dimmer.handle.distance(origin - Vec2::Y * travel) < 0.001);
    let released = now + LIGHT_HOLD + Duration::from_secs_f32(DIMMER_OPEN);
    app.finish_press(released, true);
    let exiting = app.globals_at(viewport, released + Duration::from_secs_f32(DIMMER_CLOSE * 0.5)).dimmer;
    assert!(exiting.active() && (exiting.closing - 0.5).abs() < 0.001);
    assert!(exiting.handle.distance(origin - Vec2::Y * travel) < 0.001);
    assert!(!app.globals_at(viewport, released + Duration::from_secs_f32(DIMMER_CLOSE + 0.01)).dimmer.active());
    assert!((app.scene.objects[index].emission - 0.5).abs() < 0.001);

    assert!(matches!(light_request(&app).action, LevelAction::Set(value) if (value - 0.75).abs() < 0.001));
    sync_room(&mut app, 0.32);
    app.begin_press(now);
    app.advance_light_press(now + LIGHT_HOLD);
    app.pointer_moved(origin + Vec2::Y * 300.0, viewport);
    sync_room(&mut app, 0.42);
    app.finish_press(now + LIGHT_HOLD, false);
    assert_eq!(app.commands.len(), 1);
    assert!((app.scene.objects[index].emission - 0.42).abs() < 0.001);
}

#[test]
fn door_hover() {
    let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).door(Vec2::new(2.0, 0.0), 90.0);
    let mut app = App::from_scene(Scene::new_at(&[room], 1_782_043_200.0, SunSettings::default()));
    let index = app.scene.movers()[0].index();
    let closed = app.scene.objects[index];
    let hinge = |door: Object| door.pos.truncate() - Vec2::new(door.rotation.y, door.rotation.x) * door.size.x * 0.5;
    app.camera.target = closed.pos.truncate();
    let viewport = Vec2::new(1600.0, 900.0);
    app.pointer_moved(viewport * 0.5, viewport);
    app.advance_motion(0.10);
    assert_eq!(app.scene.geometry_revision, 1);
    for _ in 0..3 {
        app.advance_motion(0.10);
    }
    let open = app.scene.objects[index];
    assert!(open.pos.distance(closed.pos) > 0.10);
    assert!(hinge(open).distance(hinge(closed)) < 0.0001);
    assert_eq!(app.scene.geometry_revision, 3);
    app.pointer_left();
    for _ in 0..3 {
        app.advance_motion(0.10);
    }
    assert!(app.scene.objects[index].pos.distance(closed.pos) < 0.0001);
    assert_eq!(app.scene.geometry_revision, 6);
    assert_eq!(app.scene.lighting_revision, 0);
}

#[test]
fn drag_anchor() {
    let scene = Scene::new_at(&[], 1_782_043_200.0, SunSettings::default());
    let mut app = App::from_scene(scene);
    let viewport = Vec2::new(1600.0, 900.0);
    let origin = Vec2::new(800.0, 450.0);
    let initial = app.camera;
    app.pointer_moved(origin, viewport);
    app.pointer_pressed();
    for step in 0..1000 {
        app.pointer_moved(origin + Vec2::new(step as f32 * 0.13, 17.0), viewport);
    }
    let endpoint = origin + Vec2::new(129.87, 17.0);
    let mut expected = initial;
    expected.pan(origin, endpoint, viewport);
    assert!(app.camera.target.distance(expected.target) < 0.00001);
    let held = app.camera;
    for _ in 0..100 {
        app.pointer_moved(endpoint, viewport);
    }
    assert!(app.camera == held);
    app.scrolled(-1.0);
    let zoomed = app.camera;
    app.pointer_moved(endpoint, viewport);
    assert!(app.camera == zoomed);
    app.pointer_released();
    app.pointer_moved(origin, viewport);
    assert!(app.camera == zoomed);
}
