//! `cargo run -p lares --release --example frame_bench -- [width height [frames [png]]]`
//! Times frames of the live plan view headlessly and optionally saves the last one.
//! Add `ISTHMUS_GPU_TIMINGS=1` for per-pass GPU time.
use image::RgbaImage;
use lares::app::bench;
use std::{env, error::Error};

fn main() -> Result<(), Box<dyn Error>> {
    lares::init_logging();
    let mut args = env::args().skip(1);
    let width = args.next().map_or(Ok(1920), |v| v.parse())?;
    let height = args.next().map_or(Ok(1080), |v| v.parse())?;
    let frames = args.next().map_or(Ok(8), |v| v.parse())?;
    let time = env::var("LARES_TIMESTAMP").map_or(Ok(1_782_043_200.0), |v| v.parse())?;
    let pixels = bench::run([width, height], frames, time)?;
    if let Some(path) = args.next() {
        RgbaImage::from_raw(width, height, pixels).ok_or("bad image size")?.save(path)?;
    }
    Ok(())
}
