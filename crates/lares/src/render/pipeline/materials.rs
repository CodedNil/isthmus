//! Bake the small, procedural furniture details once for the mobile plan.
use crate::{
    floor_plan::model::Kind,
    render::surface::{Layer, Mark, granite, object_color, plants::is_plant},
};
use isthmus_2d::prelude::*;

pub(super) fn bake(marks: &mut [(Mark, Option<f32>)], bounds: Rect) -> Image {
    const WIDTH: usize = 1024;
    let span = bounds.size().max_element().max(0.01);
    let pixel = span / super::MOBILE_PLAN_SIZE;
    let mut pixels = Vec::new();
    let (mut left, mut top, mut bottom) = (0, 0, 0);
    for (mark, _) in &mut *marks {
        if matches!(mark.layer, Layer::Floor | Layer::Wall)
            || matches!(mark.kind, Kind::Lamp | Kind::Downlight | Kind::GlassPane)
        {
            continue;
        }
        let q = mark.quad;
        let size = if is_plant(mark.kind) { Vec2::splat(q.size.min_element() * 1.1) } else { q.size };
        let pixel = pixel.max(size.max_element() / (WIDTH - 9) as f32);
        // Pad each rectangle for filtered samples at antialiased and fringed edges.
        let [w, h] = (size / pixel).ceil().as_uvec2().to_array().map(|n| n as usize + 8);
        if left + w > WIDTH {
            left = 0;
            top = bottom;
        }
        bottom = bottom.max(top + h);
        pixels.resize(WIDTH * bottom * 4, 0);
        let center = vec2(w as f32, h as f32) * 0.5;
        let lean = (q.center - bounds.center()) / (span * 1.7);
        for y in 0..h {
            for x in 0..w {
                let point = q.point((vec2(x as f32, y as f32) + 0.5 - center) * pixel);
                let distance = mark.distance(point);
                let rgba = if matches!(mark.kind, Kind::Counter | Kind::KitchenSink) {
                    let (stone, _, sheen) = granite::sample(*mark, point, distance, lean, pixel);
                    (stone + sheen * 0.57).extend(1.0)
                } else {
                    object_color(*mark, point, distance, lean, pixel).0
                };
                let index = ((top + y) * WIDTH + left + x) * 4;
                pixels[index..index + 4].copy_from_slice(&(rgba * 255.0).round().to_array().map(|v| v as u8));
            }
        }
        mark.material_uv = (vec2(left as f32, top as f32) + center).extend(pixel.recip()).extend(pixel.recip());
        left += w;
    }
    if bottom == 0 {
        return Image::raw_rgba8([1, 1], vec![0; 4]);
    }
    let size = vec2(WIDTH as f32, bottom as f32);
    for (mark, _) in marks {
        mark.material_uv /= size.xyxy();
    }
    Image::raw_rgba8([WIDTH as u32, bottom as u32], pixels)
}
