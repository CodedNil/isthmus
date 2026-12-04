//! `cargo run -p lares --release --example pathtrace -- [width height [views [evening-paths [day-paths]]]]`
//! Path-traces each view on the GPU, evening (fixtures on) and daytime (fixtures off), and scores the renderer's
//! light against it. References depend only on the scene, so they are kept in `target/lares-reference` and reused
//! until the scene changes; the renderer's side is fresh each run. For each view this writes, beside the captures:
//! `{view}-pt.webp`, the reference, and `{view}-pt-error.webp`, where the renderer is too bright (red) or too dark
//! (blue), a full stop at full colour; both evening above daytime. `LARES_GPU_DUTY` (default 0.6) caps the share of
//! time the GPU is kept busy, so the desktop stays responsive.
use core::array::from_fn;
use image::{Rgb, RgbImage, imageops::overlay};
use isthmus::{TextureFormat, glam::Vec3};
use lares::{
    bake::{Lighting, load_or_bake},
    home,
    lighting::path::display,
    render::{Globals, Renderer, Scene, SunSettings, pipeline::reference::PathTracer, sun::utc_now},
    views,
};
use std::{collections::BTreeSet, env, error::Error, fs, path::PathBuf, time::Instant};

const LUMINANCE: Vec3 = Vec3::new(0.2126, 0.7152, 0.0722);
/// Jittered frames of the renderer's side, so its edges are antialiased as the reference's are.
const CACHED_FRAMES: u32 = 16;
/// Pixels along each side of the blocks errors are compared over.
const BLOCK: u32 = 8;

#[expect(clippy::print_stdout, reason = "The example reports comparison metrics on stdout")]
fn main() -> Result<(), Box<dyn Error>> {
    lares::init_logging();
    let mut args = env::args().skip(1);
    let width: u32 = args.next().map_or(Ok(1200), |v| v.parse())?;
    let height: u32 = args.next().map_or(Ok(900), |v| v.parse())?;
    let requested = args.next().unwrap_or_else(|| "all".to_owned());
    let evening_paths: u32 = args.next().map_or(Ok(256), |v| v.parse())?;
    let day_paths: u32 = args.next().map_or(Ok(1024), |v| v.parse())?;
    let duty: f32 = env::var("LARES_GPU_DUTY").ok().and_then(|v| v.parse().ok()).unwrap_or(0.6);
    let renders =
        env::var("LARES_RENDERS").unwrap_or_else(|_| format!("{}/assets/renders", env!("CARGO_MANIFEST_DIR")));
    let store = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/lares-reference");
    fs::create_dir_all(&renders)?;
    fs::create_dir_all(&store)?;
    let rooms = home::rooms();
    let day = (utc_now() / 86_400.0).floor() * 86_400.0;
    let mut scene = Scene::new_at(&rooms, day + 21.0 * 3600.0, SunSettings::default());
    let mut lighting = Lighting::new(load_or_bake(&scene)?, &scene.objects);
    let mut gpu = Renderer::headless(TextureFormat::Rgba8Unorm)?;
    let mut tracer = PathTracer::new(&mut gpu, &scene.objects, scene.bounds(), &lighting, [width, height]);
    let all = views::all(scene.radius);
    let order: Vec<_> = if requested == "all" {
        all.iter().collect()
    } else {
        requested.split(',').filter_map(|name| all.iter().find(|view| view.name == name)).collect()
    };
    let entities: BTreeSet<_> = rooms.iter().flat_map(|room| room.lights.iter().map(|light| light.entity_id)).collect();
    let mut totals = Vec::new();
    for camera in order {
        let mut shown = RgbImage::new(width, height * 2);
        let mut errors = RgbImage::new(width, height * 2);
        for daytime in [false, true] {
            let started = Instant::now();
            // Evening at 21:00 with every fixture on as the scene sets them; daytime at noon with them off.
            if daytime {
                scene.set_time(day + 12.0 * 3600.0);
                let states: Vec<_> = entities.iter().map(|&entity| (entity, 0.0)).collect();
                scene.set_light_states(&states);
            } else {
                scene = Scene::new_at(&rooms, day + 21.0 * 3600.0, SunSettings::default());
            }
            lighting.trace_sun(&scene.objects, scene.sun.direction);
            lighting.compose(&scene.objects, scene.sun);
            tracer.set_light(&lighting.words);
            let (forward, right, up) = camera.rays(width as f32 / height as f32);
            // The exposure is metered as the captures meter it, from the light cache.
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
            let time = if daytime { "day" } else { "evening" };
            let paths = if daytime { day_paths } else { evening_paths };
            let key =
                store.join(format!("{}-{time}-{width}x{height}-{paths}-{:016x}.f32", camera.name, scene.signature()));
            let reference = match fs::read(&key) {
                Ok(bytes) if bytes.len() == (width * height * 16) as usize => bytes
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(|p| from_fn(|c| f32::from_le_bytes([p[c * 4], p[c * 4 + 1], p[c * 4 + 2], p[c * 4 + 3]])))
                    .collect(),
                _ => {
                    tracer.restart(&mut gpu, &scene.objects);
                    for _ in 0..paths {
                        tracer.accumulate(&mut gpu, globals, duty, false)?;
                    }
                    let pixels = tracer.read(&mut gpu)?;
                    fs::write(
                        &key,
                        pixels.iter().flatten().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>(),
                    )?;
                    pixels
                }
            };
            tracer.restart(&mut gpu, &scene.objects);
            for _ in 0..CACHED_FRAMES {
                tracer.accumulate(&mut gpu, globals, duty, true)?;
            }
            let cached = tracer.read(&mut gpu)?;
            // Errors are compared over blocks of pixels, so the reference's remaining noise averages away while any
            // error spanning more than a few centimetres of surface stays: the mean light of each block's pixels
            // that see a surface, in both, as stops.
            let floor = 1.0e-4;
            let luminance = |p: [f32; 4]| Vec3::new(p[0], p[1], p[2]).dot(LUMINANCE);
            let (columns, rows) = (width.div_ceil(BLOCK), height.div_ceil(BLOCK));
            let mut blocks = vec![(0.0f32, 0.0f32, 0u32); (columns * rows) as usize];
            for (index, (&r, &c)) in reference.iter().zip(&cached).enumerate() {
                if r[3] > 0.5 {
                    let (x, y) = (index as u32 % width / BLOCK, index as u32 / width / BLOCK);
                    let block = &mut blocks[(y * columns + x) as usize];
                    *block = (block.0 + luminance(r), block.1 + luminance(c), block.2 + 1);
                }
            }
            let error = |&(r, c, n): &(f32, f32, u32)| {
                (n * 2 >= BLOCK * BLOCK && r > floor * n as f32).then(|| ((c + floor) / (r + floor)).log2())
            };
            let lit: Vec<f32> = blocks.iter().filter_map(error).collect();
            let mean = lit.iter().map(|e| e.abs()).sum::<f32>() / lit.len().max(1) as f32;
            let off = lit.iter().filter(|e| e.abs() > 0.5).count() as f32 / lit.len().max(1) as f32;
            totals.push(mean);
            println!(
                "{:<16} {time:<8} renderer vs path traced: mean error {mean:.3} stops, {:.1}% of pixels of blocks over half a stop off ({:.1?})",
                camera.name,
                off * 100.0,
                started.elapsed()
            );
            let row = if daytime { i64::from(height) } else { 0 };
            let picture: Vec<u8> = reference
                .iter()
                .flat_map(|&[r, g, b, a]| {
                    display(Vec3::new(r, g, b), a, camera.eye, scene.sun, exposure, white_balance)
                })
                .collect();
            overlay(&mut shown, &RgbImage::from_raw(width, height, picture).ok_or("bad image size")?, 0, row);
            let mut map = RgbImage::new(width, height);
            for index in 0..width * height {
                let (x, y) = (index % width, index / width);
                let block = &blocks[((y / BLOCK) * columns + x / BLOCK) as usize];
                let color = error(block).map_or(Rgb([40, 40, 40]), |stops| {
                    let stops = stops.clamp(-1.0, 1.0);
                    let shade = (255.0 * (1.0 - stops.abs())) as u8;
                    if stops > 0.0 { Rgb([255, shade, shade]) } else { Rgb([shade, shade, 255]) }
                });
                map.put_pixel(x, y, color);
            }
            overlay(&mut errors, &map, 0, row);
        }
        shown.save(format!("{renders}/{}-pt.webp", camera.name))?;
        errors.save(format!("{renders}/{}-pt-error.webp", camera.name))?;
    }
    if !totals.is_empty() {
        println!("overall mean error {:.3} stops", totals.iter().sum::<f32>() / totals.len() as f32);
    }
    Ok(())
}
