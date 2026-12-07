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

const DESKTOP: Vec2 = Vec2::new(1600.0, 900.0);
const TABLET: Vec2 = Vec2::new(1100.0, 700.0);
const PANEL: Vec2 = Vec2::new(1000.0, 600.0);
const LIGHT_VIEW: Vec2 = Vec2::new(1200.0, 800.0);
const SUNLIT: f64 = 1_782_043_200.0;

fn scene(rooms: &[Room], time: f64) -> Scene {
    Scene::new_at(rooms, time, SunSettings::default())
}

fn full_plan() -> App {
    App::from_scene(scene(&home::rooms(), 0.0))
}

fn light_room(positions: &[(f32, f32)]) -> Room {
    Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).downlights("light.room", positions)
}

fn bulbs(positions: &[(f32, f32)], time: f64) -> Scene {
    scene(&[light_room(positions)], time)
}

fn click(app: &mut App, now: Instant) {
    app.begin_press(now);
    app.finish_press(now + Duration::from_millis(60), true);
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
    app.scene.heater_state = Some(Heater { powered: true, watts: Some(861.0) });
    let heater = app.scene.objects[app.scene.heater.unwrap()];
    let (center, _) = app.camera.perspective(TABLET).project(heater.pos.truncate());
    app.pointer_moved(center + TABLET * 0.5 - Vec2::Y * 5.0, TABLET);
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
        let mut snapshot = Snapshot { connected: true, purifiers: [Some(0.2); 2], ..Snapshot::default() };
        app.scene.sync_home(&snapshot);
        let index = app.scene.purifiers[fan as usize].unwrap();
        let (origin, _) = app.scene.control_marker(app.camera.perspective(TABLET), index);
        let origin = origin + TABLET * 0.5;
        let now = Instant::now();
        let dimmer = hold(&mut app, origin, TABLET, now);
        assert!(dimmer.active() && dimmer.fan() && (dimmer.radius - 16.0).abs() < 0.001);
        app.pointer_moved(origin - Vec2::Y * (dimmer.track.y - dimmer.track.x) * 0.46, TABLET);
        app.finish_press(now + LIGHT_HOLD, true);
        assert_eq!(light_request(&app).group, fan.entity());
        assert_eq!(light_request(&app).action, LevelAction::Set(0.7));
        assert!((app.scene.airflow()[1 + fan as usize] - 0.2).abs() < 0.001);

        app.commands.clear();
        let dimmer = hold(&mut app, origin, TABLET, now);
        let left = origin - Vec2::X * dimmer.auto_left;
        app.pointer_moved(left, TABLET);
        assert!(!app.globals(TABLET).dimmer.auto);
        app.pointer_moved(Vec2::new(left.x, dimmer.track.y), TABLET);
        assert!(app.globals(TABLET).dimmer.auto);
        app.finish_press(now + LIGHT_HOLD, true);
        assert_eq!(light_request(&app).action, LevelAction::Auto);

        app.commands.clear();
        snapshot.purifier_auto[fan as usize] = true;
        app.scene.sync_home(&snapshot);
        let dimmer = hold(&mut app, origin, TABLET, now);
        assert!(dimmer.auto && dimmer.handle.x < dimmer.rail_x);
        app.finish_press(now + LIGHT_HOLD, true);
        assert!(app.commands.is_empty());
    }
}

#[test]
fn power_hover() {
    let mut app = full_plan();
    let (projected, scale) = app.camera.perspective(TABLET).project(app.scene.power_meter.unwrap().0);
    app.scene.energy.watts = Some(389.0);
    app.pointer_moved(projected + TABLET * 0.5 + Vec2::new(0.52, 0.34) * scale, TABLET);
    app.advance_hover(0.06, TABLET);
    let opening = app.globals(TABLET).power_hover;
    assert!((0.0..1.0).contains(&opening));
    let meter = app.scene.power_meter.unwrap().1;
    assert!(app.scene.room_regions[meter].glow > 0.0);
    let plot = app.power_graph(TABLET).unwrap().plot;
    app.pointer_moved(plot.center(), TABLET);
    app.advance_hover(0.02, TABLET);
    assert!((app.globals(TABLET).power_probe - 0.5).abs() < 0.01);
    app.pointer_moved(projected + TABLET * 0.5 + Vec2::Y * (0.35 * scale), TABLET);
    app.advance_hover(0.06, TABLET);
    assert!(app.globals(TABLET).power_hover > opening);
    app.pointer_left();
    app.advance_hover(0.1, TABLET);
    app.advance_hover(0.1, TABLET);
    assert!(app.globals(TABLET).power_hover <= f32::EPSILON);
    assert!(app.scene.room_regions[meter].glow <= f32::EPSILON);
}

#[test]
fn room_crossfade() {
    let rooms = [
        Room::new(Vec2::new(-2.0, 0.0), Vec2::splat(2.0), Material::Paint),
        Room::new(Vec2::new(2.0, 0.0), Vec2::splat(2.0), Material::Paint),
    ];
    let mut app = App::from_scene(scene(&rooms, 0.0));
    let camera = app.camera.perspective(PANEL);
    app.pointer_moved(PANEL * 0.5 + camera.project(rooms[0].position).0, PANEL);
    app.advance_hover(0.1, PANEL);
    let old_glow = app.scene.room_regions[0].glow;
    app.pointer_moved(PANEL * 0.5 + camera.project(rooms[1].position).0, PANEL);
    app.advance_hover(0.05, PANEL);
    assert!((0.0..old_glow).contains(&app.scene.room_regions[0].glow));
    assert!(app.scene.room_regions[1].glow > 0.0);
}

#[test]
fn graph_scrub() {
    let mut app = full_plan();
    let (offset, scale) = app.camera.perspective(PANEL).project(app.scene.power_meter.unwrap().0);
    app.scene.energy.watts = Some(510.0);
    let readout = PANEL * 0.5 + offset - Vec2::Y * (0.18 * scale);
    app.pointer_moved(readout, PANEL);
    app.pointer_left();
    app.pointer_pressed();
    app.pointer_released();
    for _ in 0..3 {
        app.advance_hover(0.1, PANEL);
    }
    let plot = app.power_graph(PANEL).unwrap().plot;
    app.pointer_moved(plot.min + plot.size() * Vec2::new(0.75, 0.5), PANEL);
    app.pointer_left();
    app.pointer_pressed();
    app.pointer_released();
    app.advance_hover(0.1, PANEL);
    assert!(!app.is_dragging());
    assert!((app.globals(PANEL).power_probe - 0.75).abs() < 0.01);
}

fn point_at_bulb(app: &mut App) -> usize {
    let index = app.scene.light_entity_list()[0].1 as usize;
    let (center, _) = app.scene.control_marker(app.camera.perspective(LIGHT_VIEW), index);
    app.pointer_moved(center + LIGHT_VIEW * 0.5, LIGHT_VIEW);
    index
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
    let mut app = App::from_scene(bulbs(&[(0.0, 0.0)], 0.0));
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
    let mut scene = bulbs(&[(0.0, 0.0)], 0.0);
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
    let mut scene = bulbs(&[(0.0, 0.0)], 0.0);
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
    let mut app = App::from_scene(scene(&[room], SUNLIT));
    let first = point_at_bulb(&mut app);
    let second = app.scene.light_entity_list()[1].1 as usize;
    assert_eq!(app.scene.light_entity_list().len(), 2);
    assert_eq!(app.scene.light_sources().count(), 2);

    let now = Instant::now();
    click(&mut app, now);
    assert!(app.commands.is_empty(), "controls are disabled before a snapshot");
    sync_room(&mut app, 0.5);
    click(&mut app, now);
    assert_eq!(app.commands.len(), 1);
    assert_eq!(light_request(&app).group, "light.room");
    assert_eq!(light_request(&app).action, LevelAction::Toggle);
    assert!((app.scene.objects[first].emission - 0.5).abs() < 0.001);
    assert!((app.scene.objects[second].emission - 0.5).abs() < 0.001);
    assert!(app.scene.objects[second + 1].emission.abs() < 0.001);

    app.scene.sync_home(&Snapshot::default());
    assert!(app.scene.objects[first].emission.abs() < 0.001);
    click(&mut app, now);
    assert_eq!(app.commands.len(), 1, "controls are disabled after disconnect");
}

#[test]
fn non_dimmable_lights_still_toggle_after_a_hold() {
    let mut app = App::from_scene(bulbs(&[(0.0, 0.0)], 0.0));
    let mut snapshot = room_lights(0.0);
    snapshot.lights.get_mut("light.room").unwrap().dimmable = false;
    app.scene.sync_home(&snapshot);
    point_at_bulb(&mut app);
    let now = Instant::now();
    let released = now + LIGHT_HOLD * 2;

    app.begin_press(now);
    app.advance_light_press(released);
    assert!(!app.globals_at(LIGHT_VIEW, released).dimmer.active());
    app.finish_press(released, true);
    assert_eq!(light_request(&app).action, LevelAction::Toggle);
}

#[test]
fn dimmer_drag() {
    let mut app = App::from_scene(bulbs(&[(0.0, 0.0), (0.5, 0.0)], SUNLIT));
    sync_room(&mut app, 0.5);
    let first = point_at_bulb(&mut app);
    let second = app.scene.light_entity_list()[1].1 as usize;
    let origin = app.pointer;
    let camera = app.camera;
    let now = Instant::now() + Duration::from_secs(1);
    app.begin_press(now);
    app.pointer_moved(origin + Vec2::new(10.0, 1.0), LIGHT_VIEW);
    assert!(!app.globals(LIGHT_VIEW).dimmer.active());
    app.pointer_moved(origin - Vec2::Y * 40.0, LIGHT_VIEW);
    let dimmer = app.globals(LIGHT_VIEW).dimmer;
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
    let mut app = App::from_scene(bulbs(&[(0.0, 0.0)], SUNLIT));
    sync_room(&mut app, 0.5);
    let index = point_at_bulb(&mut app);
    let origin = app.pointer;
    let now = Instant::now();
    app.begin_press(now);
    assert!(!app.globals(LIGHT_VIEW).dimmer.active());
    app.advance_light_press(now + LIGHT_HOLD);
    let dimmer = app.globals(LIGHT_VIEW).dimmer;
    assert!(dimmer.active() && dimmer.handle.distance(origin) < 0.001);
    let travel = (dimmer.track.y - dimmer.track.x) * 0.25;
    app.pointer_moved(origin - Vec2::Y * travel, LIGHT_VIEW);
    assert!((app.scene.objects[index].emission - 0.5).abs() < 0.001);
    assert!(app.globals(LIGHT_VIEW).dimmer.handle.distance(origin - Vec2::Y * travel) < 0.001);
    let released = now + LIGHT_HOLD + Duration::from_secs_f32(DIMMER_OPEN);
    app.finish_press(released, true);
    let exiting = app.globals_at(LIGHT_VIEW, released + Duration::from_secs_f32(DIMMER_CLOSE * 0.5)).dimmer;
    assert!(exiting.active() && (exiting.closing - 0.5).abs() < 0.001);
    assert!(exiting.handle.distance(origin - Vec2::Y * travel) < 0.001);
    assert!(!app.globals_at(LIGHT_VIEW, released + Duration::from_secs_f32(DIMMER_CLOSE + 0.01)).dimmer.active());
    assert!((app.scene.objects[index].emission - 0.5).abs() < 0.001);

    assert!(matches!(light_request(&app).action, LevelAction::Set(value) if (value - 0.75).abs() < 0.001));
    sync_room(&mut app, 0.32);
    app.begin_press(now);
    app.advance_light_press(now + LIGHT_HOLD);
    app.pointer_moved(origin + Vec2::Y * 300.0, LIGHT_VIEW);
    sync_room(&mut app, 0.42);
    app.finish_press(now + LIGHT_HOLD, false);
    assert_eq!(app.commands.len(), 1);
    assert!((app.scene.objects[index].emission - 0.42).abs() < 0.001);
}

#[test]
fn door_hover() {
    let room = Room::new(Vec2::ZERO, Vec2::splat(4.0), Material::Floorboards).door(Vec2::new(2.0, 0.0), 90.0);
    let mut app = App::from_scene(scene(&[room], SUNLIT));
    let index = app.scene.movers()[0].index();
    let closed = app.scene.objects[index];
    let hinge = |door: Object| door.pos.truncate() - Vec2::new(door.rotation.y, door.rotation.x) * door.size.x * 0.5;
    app.camera.target = closed.pos.truncate();
    app.pointer_moved(DESKTOP * 0.5, DESKTOP);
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
    let mut app = App::from_scene(scene(&[], SUNLIT));
    let origin = Vec2::new(800.0, 450.0);
    let initial = app.camera;
    app.pointer_moved(origin, DESKTOP);
    app.pointer_pressed();
    for step in 0..1000 {
        app.pointer_moved(origin + Vec2::new(step as f32 * 0.13, 17.0), DESKTOP);
    }
    let endpoint = origin + Vec2::new(129.87, 17.0);
    let mut expected = initial;
    expected.pan(origin, endpoint, DESKTOP);
    assert!(app.camera.target.distance(expected.target) < 0.00001);
    let held = app.camera;
    for _ in 0..100 {
        app.pointer_moved(endpoint, DESKTOP);
    }
    assert!(app.camera == held);
    app.scrolled(-1.0);
    let zoomed = app.camera;
    app.pointer_moved(endpoint, DESKTOP);
    assert!(app.camera == zoomed);
    app.pointer_released();
    app.pointer_moved(origin, DESKTOP);
    assert!(app.camera == zoomed);
}
