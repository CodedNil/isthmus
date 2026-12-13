//! Light output at the fixture and the recent switch history for its group.
use super::{Frame, history};
use crate::{
    protocol::{LIGHT_HISTORY_LIMIT, LightEvent, LightGroup, LightTrigger, tracks::Sensor},
    render::{geometry::camera::Perspective, scene::Scene, surface::coverage},
};
use isthmus_2d::prelude::*;
use jiff::{Timestamp, tz::TimeZone};

pub fn draw_lenses(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    for (index, bulb) in scene.lit_bulbs() {
        let (position, size) = scene.marker(camera, index);
        let center: Vec2 = position;
        let radius: f32 = size;
        let output: f32 = bulb.emission.sqrt();
        let tint: Vec3 = bulb.emission_color / bulb.emission_color.max_element().max(0.001);
        let seed: f32 = index as f32 * 2.399_963;
        let bounds = Rect::from_center_size(center, Vec2::splat(radius * 2.0 + 2.0));
        frame.shader("lit bulb lens").with((center, radius, output, tint, seed)).bounds(bounds).paint(
            |frame, surface| {
                let time = frame.globals.weather_time * 1.9 + seed;
                let local = (surface.pixel - center) / radius;
                let edge = local.length();
                let feather = radius.recip();
                let glass = coverage(edge - 0.80, feather);
                let ring = coverage((edge - 0.65).abs() - 0.06, feather);
                let sway = vec2(time.sin(), (time * 1.3).cos()) * 0.12;
                let glint = (1.0 - (local - sway).length() / 0.73).max(0.0);
                let color = tint.lerp(Vec3::ONE, 0.28 + glint * 0.60);
                let alpha = (0.36 + 0.52 * output + glint * 0.16) * glass + ring * output * 0.22;
                color.extend(alpha.min(1.0))
            },
        );
    }
}

const fn sensor_name(sensor: Sensor) -> &'static str {
    match sensor {
        Sensor::Kitchen => "Kitchen radar",
        Sensor::Lounge => "Lounge radar",
        Sensor::Bedroom => "Bedroom radar",
    }
}

const ROW: f32 = 61.0;
const HEADER: f32 = 51.0;

fn entries(scene: &Scene, group: LightGroup, viewport: Vec2) -> &[LightEvent] {
    let entries = &scene.home.light_history[group as usize];
    let capacity = ((viewport.y - HEADER - 16.0) / ROW).floor().max(1.0) as usize;
    &entries[..entries.len().min(LIGHT_HISTORY_LIMIT).min(capacity)]
}

pub fn card(scene: &Scene, camera: Perspective, fixture: usize) -> Option<(Vec2, Rect)> {
    let size = camera.viewport;
    if size.x < 180.0 || size.y < 120.0 {
        return None;
    }
    let count = entries(scene, scene.bulb_group(fixture)?, size).len();
    let (anchor, radius) = scene.marker(camera, fixture);
    let height = if count == 0 { 74.0 } else { HEADER + ROW * count as f32 };
    let extent = vec2((size.x - 16.0).min(366.0), height.min(size.y - 16.0));
    let panel = if scene.touch_scale > 0.0 {
        // Leave the rail and the finger over it clear, even at the ends of a drag.
        let gap = (32.0 * scene.touch_scale).max(radius + 10.0);
        let right = size.x - anchor.x - gap - 8.0;
        let left = anchor.x - gap - 8.0;
        let width = extent.x.min(left.max(right));
        if width < 80.0 {
            return None;
        }
        let x = if right >= width { anchor.x + gap } else { anchor.x - gap - width };
        let y = (anchor.y - 22.0).clamp(8.0, size.y - extent.y - 8.0);
        let min = vec2(x, y);
        Rect::new(min, min + vec2(width, extent.y))
    } else {
        history::beside(anchor, extent, size, radius + 10.0)
    };
    Some((anchor, panel))
}

pub fn draw_history(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, fixture: usize) {
    let (Some(group), Some((_, panel))) = (scene.bulb_group(fixture), card(scene, camera, fixture)) else {
        return;
    };
    let entries = entries(scene, group, camera.viewport);
    history::panel(frame, panel, 1.0);
    let title = group.label();
    let area = panel.expanded(-14.0);
    history::heading(frame, panel, title, "", 1.0);
    if entries.is_empty() {
        history::body(frame, area, panel.min.y + 48.0, "No recorded switches", "", 1.0);
        return;
    }
    history::labels(frame, area, panel.min.y + 42.0, "Switch history", "UTC", 1.0);
    for (index, event) in entries.iter().enumerate() {
        let age = Timestamp::from_second(event.time).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned_datetime(TimeZone::UTC);
        let time = age.strftime("%d %b · %H:%M:%S").to_string();
        let state = if event.on { "On" } else { "Off" };
        let reason = match event.trigger {
            LightTrigger::Auto { .. } if event.on => "Auto arrival",
            LightTrigger::Auto { .. } => "Auto vacancy",
            LightTrigger::Remote => "Remote / automation",
            LightTrigger::HomeAssistant => "Home Assistant",
            LightTrigger::Lares => "Lares control",
            LightTrigger::Unknown => "Source unknown",
        };
        let y = panel.min.y + HEADER + 12.0 + ROW * index as f32;
        history::body(frame, area, y, &format!("{state} · {reason}"), "", 1.0);
        history::labels(frame, area, y + 19.0, &time, "", 1.0);
        if let LightTrigger::Auto { detection: Some(detection) } = event.trigger {
            let meter = detection.position;
            let place = format!("{} · {:+.1}, {:+.1} m", sensor_name(detection.sensor), meter.x, meter.y);
            history::labels(frame, area, y + 37.0, &place, "", 1.0);
        }
    }
}
