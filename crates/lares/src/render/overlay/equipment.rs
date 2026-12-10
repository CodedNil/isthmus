//! Small map labels for HA appliance status, and a detail card shared by touch and mouse.
use super::{Frame, draw_text, fit_line, history, power};
use crate::{
    protocol::{
        DeviceId,
        equipment::{Cycle, Device, RECENT_POWER_MINUTES, SERVER_METRICS},
    },
    render::{geometry::camera::Perspective, scene::Scene, surface::coverage},
};
use isthmus_2d::prelude::*;
const TEXT: Vec4 = vec4(0.85, 0.92, 0.90, 1.0);

pub(super) fn surface(device: Device, scene: &Scene, camera: Perspective) -> Option<Quad> {
    let mut face = scene.furniture_face(camera, scene.device(DeviceId::Equipment(device))?);
    let axis = face.axis;
    if axis.x.abs() >= axis.y.abs() && axis.x < 0.0 || axis.y.abs() > axis.x.abs() && axis.y < 0.0 {
        face.axis = -axis;
    }
    Some(face)
}

pub fn hit(scene: &Scene, camera: Perspective, point: Vec2) -> Option<Device> {
    if !scene.home.connected {
        return None;
    }
    Device::ALL
        .into_iter()
        .filter_map(|device| {
            let face = surface(device, scene, camera)?;
            let local = face.local(point);
            local.abs().cmple(face.size * 0.5 + 5.0).all().then_some((device, local.length_squared()))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(device, _)| device)
}

pub fn card(scene: &Scene, camera: Perspective, device: Device) -> Option<Rect> {
    card_at(surface(device, scene, camera)?, camera.viewport, device)
}

fn card_at(face: Quad, viewport: Vec2, device: Device) -> Option<Rect> {
    let desired = if device == Device::Server {
        vec2(354.0, 277.0)
    } else {
        vec2(306.0, if Device::APPLIANCES.contains(&device) { 202.0 } else { 175.0 })
    };
    let size = desired.min(viewport - 16.0);
    (size.x >= 110.0 && size.y >= 60.0)
        .then(|| history::beside(face.center, size, viewport, Rect::from(face).size().max_element() * 0.5 + 8.0))
}

/// Draw the readout on the furniture face, in its own orientation.
fn face_text(frame: &mut Frame<'_>, face: Quad, label: &str, y: f32, size: f32, color: Vec4) {
    let line = fit_line(label, size, 720.0, face.size.x - 4.0);
    let text: Text = line.centered(vec2(0.0, y));
    frame.shader("equipment surface text").with((text, face, color)).shape(|_| face).paint(|_, pixel| {
        let ink = coverage(text.distance_at(face.local(pixel.pixel)), 1.0);
        color * vec4(1.0, 1.0, 1.0, ink)
    });
}

pub fn draw_badges(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
    if !scene.home.connected {
        return;
    }
    let equipment = &scene.home.equipment;
    for device in Device::ALL.into_iter().filter(|&device| equipment.visible(device)) {
        let Some(face) = surface(device, scene, camera) else { continue };
        if face.size.min_element() < 5.0 {
            continue;
        }
        let watts = equipment.watts[device as usize].map_or_else(|| "—".into(), |watts| format!("{watts:.0} W"));
        let color = match equipment.cycle(device) {
            Some(cycle) if cycle.finished() => vec4(1.0, 0.84, 0.58, 1.0),
            Some(_) => vec4(0.56, 0.95, 0.78, 1.0),
            None => vec4(0.88, 0.94, 0.92, 1.0),
        };
        let health = if device == Device::Server {
            let [cpu, temp, ..] = equipment.server_metrics;
            match (cpu, temp) {
                (Some(cpu), Some(temp)) => Some(format!("CPU {cpu:.0}% · {temp:.0}°")),
                (Some(cpu), None) => Some(format!("CPU {cpu:.0}%")),
                (None, Some(temp)) => Some(format!("{temp:.0}°C")),
                _ => None,
            }
        } else {
            None
        };
        if let Some(health) = health.filter(|_| face.size.y >= 23.0) {
            face_text(frame, face, &watts, -face.size.y * 0.21, (face.size.y * 0.34).min(16.0), color);
            face_text(frame, face, &health, face.size.y * 0.21, (face.size.y * 0.29).min(13.0), TEXT);
        } else if !Device::APPLIANCES.contains(&device) || equipment.cycle(device).is_some() {
            face_text(frame, face, &watts, 0.0, (face.size.y * 0.79).min(16.0), color);
        }
    }
}

pub(super) fn plot(scene: &Scene, device: Device, panel: Rect) -> Option<Rect> {
    let area = panel.expanded(-14.0);
    let top = if scene.home.equipment.cycle(device).is_some() { 62.0 } else { 40.0 };
    let bottom = if device == Device::Server { 117.0 } else { 13.0 };
    let plot = Rect::new(vec2(area.min.x, panel.min.y + top), vec2(area.max.x, area.max.y - bottom));
    (!plot.is_empty()).then_some(plot)
}

pub fn draw_detail(frame: &mut Frame<'_>, scene: &Scene, camera: Perspective, device: Device, probe: Option<f32>) {
    let Some(panel) = card(scene, camera, device) else { return };
    history::panel(frame, panel, 1.0);
    let equipment = &scene.home.equipment;
    let index = device as usize;
    let trace = &scene.equipment_power[index];
    let value = probe.filter(|_| trace.available()).map_or(equipment.watts[index], |time| trace.reading(time));
    let watts = value.map_or_else(|| "— W".into(), |w| format!("{w:.0} W"));
    history::heading(frame, panel, device.label(), &watts, 1.0);
    let area = panel.expanded(-14.0);
    let line = |frame: &mut Frame<'_>, text: &str, y: f32| {
        history::body(frame, area, panel.min.y + y, text, "", 1.0);
    };
    let status = equipment.cycle(device).map(Cycle::detail);
    let server = device == Device::Server;
    let caption = match scene.history.devices[index].as_deref() {
        Some(series) if trace.available() => {
            let recent = Device::SMALL_APPLIANCES.contains(&device) && series.len() == RECENT_POWER_MINUTES;
            let (label, minutes) =
                if recent { ("Last hour · 1 min avg", RECENT_POWER_MINUTES as f32) } else { ("Last 24 h", 1440.0) };
            probe.map_or_else(|| label.into(), |time| history::time_label_for(time, minutes))
        }
        Some(_) => "No readings".into(),
        None => "Loading history…".into(),
    };
    if let Some(plot) = plot(scene, device, panel) {
        power::draw_trace(frame, plot, trace, 1.0, probe.unwrap_or(-1.0));
        history::labels(frame, area, plot.max.y + 12.0, &caption, "", 1.0);
    }
    if server {
        for (i, ((_, label, unit), value)) in SERVER_METRICS.iter().zip(equipment.server_metrics).enumerate() {
            let reading = value.map_or_else(
                || "—".into(),
                |v| {
                    let decimals = if *unit == "MB/s" {
                        3
                    } else if unit.is_empty() {
                        2
                    } else {
                        1
                    };
                    let gap = if matches!(*unit, "" | "%") { "" } else { " " };
                    format!("{v:.decimals$}{gap}{unit}")
                },
            );
            let col = i % 2;
            let width = area.size().x * 0.5 - 7.0;
            let x = if col == 0 { area.min.x } else { area.max.x - width };
            let y = area.max.y - 83.0 + (i / 2) as f32 * 19.0;
            draw_text(frame, fit_line(&format!("{label}  {reading}"), 14.0, 560.0, width).at(vec2(x, y)), TEXT);
        }
        let uptime = equipment.server_boot.map_or_else(
            || "—".into(),
            |boot| {
                let minutes = (jiff::Timestamp::now().as_second() - boot).max(0) / 60;
                format!("{}d {}h {}m", minutes / 1440, minutes / 60 % 24, minutes % 60)
            },
        );
        line(frame, &format!("Uptime  {uptime}"), area.max.y - panel.min.y - 7.0);
    }
    if let Some(status) = status {
        line(frame, &status, 44.0);
    }
}
