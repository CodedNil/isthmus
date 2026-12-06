//! Two map-anchored forecast rows above the entry.
use super::{
    Frame, Globals, Scene,
    style::WALL_TOP,
    weather::{self, WeatherCondition},
};
use crate::net::outdoor::{ForecastSlot, WEEK_SLOTS};
use isthmus::prelude::*;
use isthmus_2d::{Line, Rect, Shape, Text};
use std::array;

pub fn draw(frame: &mut Frame<'_>, globals: Globals, scene: &Scene, viewport: Vec2) {
    let (Some(entry), Some(forecast)) = (scene.entrance, &scene.forecast) else { return };
    let anchor = viewport * 0.5 + globals.camera.project_at(vec2(entry.x, scene.bounds.0.y), WALL_TOP).0;
    if !(0.0..=viewport.x).contains(&anchor.x) || !(80.0..=viewport.y).contains(&anchor.y) || viewport.x < 270.0 {
        return;
    }

    let width = (viewport.x - 24.0).min(384.0);
    let x = anchor.x.clamp(12.0 + width * 0.5, viewport.x - 12.0 - width * 0.5);
    let height = ((anchor.y - 22.0) * 0.5).min(50.0);
    let bottom = anchor.y - 10.0;
    for (row, slots) in [&forecast.today[..], &forecast.week[..]].into_iter().enumerate() {
        let y = bottom - height * 0.5 - row as f32 * (height + 6.0);
        draw_row(frame, Rect::from_center_size(vec2(x, y), vec2(width, height)), slots);
    }
}

fn draw_row(frame: &mut Frame<'_>, pill: Rect, slots: &[ForecastSlot]) {
    let count: u32 = slots.len() as u32;
    let conditions: [WeatherCondition; WEEK_SLOTS] = array::from_fn(|i| slots[i.min(slots.len() - 1)].weather);
    let daylight: [f32; WEEK_SLOTS] = array::from_fn(|i| slots[i.min(slots.len() - 1)].daylight);
    frame.shader("entry forecast glass").with((pill, count, conditions, daylight)).shape(|_| Shape::pill(pill)).paint(
        |_, surface| {
            let uv = pill.uv(surface.pixel);
            let position = (uv.x * count as f32 - 0.5).clamp(0.0, count as f32 - 1.0);
            let i = position.floor() as usize;
            let next = (i + 1).min(count as usize - 1);
            let blend = position.fract().smoothstep(0.0, 1.0);
            let condition = weather::mix(conditions[i], conditions[next], blend);
            let light = daylight[i].lerp(daylight[next], blend);
            let sky = weather::forecast_sky(vec2(uv.x * count as f32, uv.y), light, condition);
            let edge = 1.0 - (-surface.distance).smoothstep(0.0, 3.0);
            let sheen = (1.0 - uv.y).powf(4.0) * 0.055;
            let color = vec3(0.025, 0.037, 0.057) + sky * 0.39 + Vec3::splat(edge * 0.11 + sheen);
            color.extend(0.96)
        },
    );

    let size = pill.size();
    let step = size.x / count as f32;
    for (index, slot) in slots.iter().enumerate() {
        let x = pill.min.x + (index as f32 + 0.5) * step;
        for (label, y, font_size, weight, color) in [
            (&slot.label, 0.30, (size.y * 0.42).min(20.0), 720.0, vec4(0.99, 0.99, 1.0, 1.0)),
            (&slot.temperature, 0.72, (size.y * 0.38).min(18.0), 640.0, vec4(0.91, 0.95, 0.99, 1.0)),
        ] {
            let mut line = Line::new(label, font_size, weight);
            if line.text.width > step * 0.86 {
                line = Line::new(label, font_size * step * 0.86 / line.text.width, weight);
            }
            let text: Text = line.at(Vec2::ZERO).centered(vec2(x, pill.min.y + size.y * y));
            let shadow: Text = line.at(Vec2::ZERO).centered(vec2(x, pill.min.y + size.y * y + 1.0));
            frame
                .shader("forecast text shadow")
                .with((shadow,))
                .shape(|_| shadow)
                .paint(|_, _| vec4(0.0, 0.0, 0.0, 0.75));
            let color: Vec4 = color;
            frame.shader("forecast text").with((text, color)).shape(|_| text).paint(|_, _| color);
        }
    }
}
