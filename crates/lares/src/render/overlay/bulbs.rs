//! Light output at the fixture and the recent switch history for its group.
use super::{Frame, draw_text, fit_line, history};
use crate::{
    net::{LIGHT_HISTORY_LIMIT, LightTrigger, tracks::Sensor},
    render::{camera::Perspective, scene::Scene, surface::coverage},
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

pub fn draw_history(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, fixture: Option<usize>) {
    let Some((fixture, group)) = fixture.and_then(|fixture| Some((fixture, scene.bulb_group(fixture)?))) else {
        return;
    };
    let size = camera.viewport;
    if size.x < 180.0 || size.y < 120.0 {
        return;
    }
    let entries = scene.home.light_history.get(group).map_or(&[][..], Vec::as_slice);
    let entries = &entries[..entries.len().min(LIGHT_HISTORY_LIMIT)];
    let (anchor, radius) = scene.marker(camera, fixture);
    let row = ((size.y - 71.0) / entries.len().max(1) as f32).min(38.0);
    let extent = vec2((size.x - 20.0).min(336.0), 51.0 + entries.len().max(1) as f32 * row);
    let gap = radius + 10.0;
    let right = anchor.x + gap;
    let left = anchor.x - gap - extent.x;
    let position = if right + extent.x <= size.x - 10.0 {
        vec2(right, anchor.y - 24.0)
    } else if left >= 10.0 {
        vec2(left, anchor.y - 24.0)
    } else {
        let y = if anchor.y < size.y * 0.5 { anchor.y + gap } else { anchor.y - gap - extent.y };
        vec2(anchor.x - extent.x * 0.5, y)
    };
    let min = position.clamp(Vec2::splat(10.0), size - extent - 10.0);
    let panel = Rect::new(min, min + extent);
    history::panel(frame, panel, 1.0);
    let fallback = group.trim_start_matches("light.").replace('_', " ");
    let title = scene.home.light(group).and_then(|light| light.name.as_deref()).unwrap_or(&fallback);
    let ink = vec4(0.88, 0.96, 0.93, 1.0);
    let muted = vec4(0.66, 0.79, 0.76, 1.0);
    let width = extent.x - 24.0;
    let left = min.x + 12.0;
    let right = panel.max.x - 12.0;
    draw_text(frame, fit_line(title, 15.0, 720.0, width).at(vec2(left, min.y + 15.0)), ink);
    let subtitle = Line::new("Switch history · UTC", 11.0, 560.0);
    draw_text(frame, subtitle.at(vec2(left, min.y + 33.0)), muted);
    if entries.is_empty() {
        let message = Line::new("No recorded switches", 12.0, 560.0);
        draw_text(frame, message.at(vec2(left, min.y + 56.0)), muted);
    }
    let font = (row * 0.45).min(12.0);
    let small = (row * 0.40).min(11.0);
    for (index, event) in entries.iter().enumerate() {
        let age = Timestamp::from_second(event.time).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned_datetime(TimeZone::UTC);
        let time = age.strftime("%d %b · %H:%M:%S").to_string();
        let (label, color) = if event.on { ("On", vec4(1.0, 0.82, 0.53, 1.0)) } else { ("Off", muted) };
        let reason = match event.trigger {
            LightTrigger::Auto { .. } if event.on => "Auto · arrival",
            LightTrigger::Auto { .. } => "Auto · vacancy",
            LightTrigger::Remote => "Remote / automation",
            LightTrigger::HomeAssistant => "Home Assistant",
            LightTrigger::Lares => "Lares control",
            LightTrigger::Unknown => "Source unknown",
        };
        let y = min.y + 46.0 + row * index as f32;
        draw_text(frame, Line::new(label, font, 740.0).at(vec2(left, y)), color);
        let time_width = width * 0.37;
        draw_text(frame, fit_line(&time, small, 560.0, time_width).right(vec2(right, y)), muted);
        let reason_width = width - time_width - 37.0;
        draw_text(frame, fit_line(reason, font, 650.0, reason_width).at(vec2(left + 33.0, y)), ink);
        if let LightTrigger::Auto { detection: Some(detection) } = event.trigger {
            let meter = detection.position;
            let place = format!(
                "{}{} · {:+.1}, {:+.1} m",
                if event.on { "" } else { "Last seen by " },
                sensor_name(detection.sensor),
                meter.x,
                meter.y
            );
            draw_text(frame, fit_line(&place, small, 560.0, width - 33.0).at(vec2(left + 33.0, y + row * 0.47)), muted);
        }
    }
}
