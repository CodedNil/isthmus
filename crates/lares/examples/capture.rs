//! `cargo run -p lares --release --example capture -- [directory [width height [view [utc-hour]]]]`
//! Renders the named views with the live GPU renderer: evening (21:00 UTC, fixtures on) above daytime.
//! Renders go to `assets/renders` by default; that directory is untracked, unlike the photographs in `assets/references`.
//! `LARES_CAPTURE_LIGHTS=on` keeps fixtures on in daytime; `LARES_CAPTURE_MOTION=1` moves every moving object.
use image::{RgbImage, RgbaImage, imageops::overlay};
use isthmus::{TextureFormat, glam::Vec2};
use lares::{
    bake::{Lighting, load_or_bake},
    home,
    render::{
        Globals, Renderer, Scene, SunSettings,
        geometry::grid::{self, Query},
        pipeline::view::{Resources, View},
        sun::utc_now,
    },
    views,
};
use std::{collections::BTreeSet, env, error::Error, fs, path::Path, time::Instant};
use tracing::info;

fn main() -> Result<(), Box<dyn Error>> {
    lares::init_logging();
    let mut args = env::args().skip(1);
    let destination = args.next().unwrap_or_else(|| format!("{}/assets/renders", env!("CARGO_MANIFEST_DIR")));
    let width: u32 = args.next().map_or(Ok(1200), |v| v.parse())?;
    let height: u32 = args.next().map_or(Ok(900), |v| v.parse())?;
    let requested = args.next();
    let utc_hour: f64 = args.next().map_or(Ok(12.0), |hour| hour.parse())?;
    if !(0.0..24.0).contains(&utc_hour) || width == 0 || height == 0 {
        return Err("expected a UTC hour in [0, 24) and a positive size".into());
    }
    let timestamp: f64 = if let Ok(value) = env::var("LARES_TIMESTAMP") {
        value.parse()?
    } else {
        (utc_now() / 86_400.0).floor() * 86_400.0 + utc_hour * 3600.0
    };
    fs::create_dir_all(&destination)?;
    let started = Instant::now();
    let rooms = home::rooms();
    let evening = (timestamp / 86_400.0).floor() * 86_400.0 + 21.0 * 3600.0;
    let mut scene = Scene::new_at(&rooms, evening, SunSettings::default());
    if let Ok(progress) = env::var("LARES_CAPTURE_MOTION") {
        let progress: f32 = progress.parse()?;
        let names: Vec<_> = scene.movers().iter().map(|mover| mover.entity_id).collect();
        for name in names {
            scene.set_motion(name, progress);
        }
    }
    let mut lighting = Lighting::new(load_or_bake(&scene)?, &scene.objects);
    let mut gpu = Renderer::headless(TextureFormat::Rgba8Unorm)?;
    let mut resources = Resources::new(&mut gpu, &scene.objects, &lighting);
    let (min, max) = scene.bounds();
    resources.set_grid(&mut gpu, grid::build(&scene.objects, min, max, Query::Eye));
    let view = View::new(&mut gpu, [width, height]);
    let (output, image) = gpu.add_image([width, height]);
    info!("ready in {:?}", started.elapsed());
    let selected = |name: &str| {
        requested.as_ref().is_none_or(|selection| {
            if selection == "matched" {
                Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("assets/references/{name}-reference.webp")).exists()
            } else {
                selection == "all" || selection.split(',').any(|selected| selected == name)
            }
        })
    };
    let all = views::all(scene.radius);
    let mut evenings = Vec::new();
    for daytime in [false, true] {
        if daytime {
            scene.set_time(timestamp);
            if env::var("LARES_CAPTURE_LIGHTS").as_deref() != Ok("on") {
                let entities: BTreeSet<_> =
                    rooms.iter().flat_map(|room| room.lights.iter().map(|light| light.entity_id)).collect();
                let states: Vec<_> = entities.into_iter().map(|entity| (entity, 0.0)).collect();
                scene.set_light_states(&states);
            }
        }
        lighting.trace_sun(&scene.objects, scene.sun.direction);
        lighting.compose(&scene.objects, scene.sun);
        resources.update_light(&lighting.words);
        resources.update_objects(&scene.objects);
        for (index, &camera) in all.iter().enumerate() {
            if !selected(camera.name) {
                continue;
            }
            let begun = Instant::now();
            let aspect = width as f32 / height as f32;
            let (forward, right, up) = camera.rays(aspect);
            let (exposure, white_balance) = lighting.meter(&scene.objects, camera.eye, forward, right, up);
            let globals = Globals {
                eye: camera.eye,
                forward,
                right,
                up,
                pixel_angle: camera.fov / height as f32,
                exposure,
                white_balance,
                sun: scene.sun,
                normal_samples: 4,
            };
            view.record(&mut gpu, globals, &resources, scene.mirror, &[], output)?;
            let rgba = RgbaImage::from_raw(width, height, gpu.read_image(&image)?).ok_or("bad readback")?;
            let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
            if daytime {
                let mut stacked = RgbImage::new(width, height * 2);
                overlay(&mut stacked, &evenings[index], 0, 0);
                overlay(&mut stacked, &rgb, 0, i64::from(height));
                stacked.save(format!("{destination}/{}.webp", camera.name))?;
                info!("{}: {:?}", camera.name, begun.elapsed());
            } else {
                evenings.resize(index + 1, RgbImage::new(1, 1));
                evenings[index] = rgb;
            }
        }
    }
    let _ = Vec2::ZERO;
    Ok(())
}
