//! CPU cost of the unified lighting: startup, the sun moving and a light switching.
use lares::{
    bake::{Lighting, load_or_bake},
    home,
    render::{Scene, SunSettings},
};
use std::time::Instant;
use tracing::info;

fn main() {
    lares::init_logging();
    let noon = 1_782_043_200.0; // 2026-06-21 12:00 UTC
    let started = Instant::now();
    let mut scene = Scene::new_at(&home::rooms(), noon, SunSettings::default());
    info!("scene: {:?}", started.elapsed());
    let baked = load_or_bake(&scene).expect("lighting asset");
    info!("asset: {:?}", started.elapsed());
    let mut lighting = Lighting::new(baked, &scene.objects);
    info!("derived: {:?}", started.elapsed());
    let begun = Instant::now();
    lighting.trace_sun(&scene.objects, scene.sun.direction);
    info!("sun traced: {:?}", begun.elapsed());
    let begun = Instant::now();
    lighting.compose(&scene.objects, scene.sun);
    info!("composed: {:?}; {:?} since start", begun.elapsed(), started.elapsed());
    let begun = Instant::now();
    for state in 0..20 {
        scene.set_light_state("light.lounge_left_downlights", f32::from(state % 2 == 0));
        lighting.compose(&scene.objects, scene.sun);
    }
    info!("light switch: {:?} average", begun.elapsed() / 20);
}
