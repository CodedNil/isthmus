//! Live radar tracks, animated between samples.
use crate::protocol::{calibration::Posture, tracks::Track};
use isthmus::glam::{Vec2, vec2};
use std::time::Instant;

const MAX_PEOPLE: usize = 20;

#[derive(Clone, Copy)]
pub struct Ghost {
    pub position: Vec2,
    pub opacity: f32,
    pub height_bounds: Option<Vec2>,
    /// The display silhouette in map axes. The radar does not supply a heading.
    pub profile: Vec2,
}

const fn posture_profile(posture: Option<Posture>) -> Vec2 {
    match posture {
        Some(Posture::Standing) => vec2(0.79, 0.99),
        Some(Posture::Sitting) => vec2(1.21, 0.84),
        Some(Posture::Lying) => vec2(1.85, 0.60),
        None => Vec2::ONE,
    }
}

struct Detection {
    id: u32,
    ghost: Ghost,
    from: Vec2,
    target: Vec2,
    progress: f32,
    visible: bool,
    target_height: Option<Vec2>,
    posture: Option<Posture>,
}

#[derive(Default)]
pub struct Presence {
    detections: Vec<Detection>,
    pub ghosts: Vec<Ghost>,
    received: Option<Instant>,
    tick: Option<Instant>,
}

impl Presence {
    pub fn ingest(&mut self, tracks: &[Track]) {
        let now = Instant::now();
        self.received = Some(now);
        self.detections.iter_mut().for_each(|detection| detection.visible = false);
        for &Track { id, position, height, posture } in tracks.iter().take(MAX_PEOPLE) {
            if let Some(detection) = self.detections.iter_mut().find(|detection| detection.id == id) {
                // A new glide starts from wherever the last one got to, so motion never jumps.
                if detection.ghost.position.distance_squared(position) > 4.0 {
                    detection.ghost.position = position;
                }
                detection.from = detection.ghost.position;
                detection.target = position;
                detection.progress = 0.0;
                detection.visible = true;
                detection.target_height = height;
                detection.posture = posture;
                detection.ghost.height_bounds =
                    height.map(|measured| detection.ghost.height_bounds.unwrap_or(measured));
                continue;
            }
            if self.detections.len() >= MAX_PEOPLE {
                let faintest = self.detections.iter().enumerate();
                let faintest = faintest.min_by(|(_, a), (_, b)| a.ghost.opacity.total_cmp(&b.ghost.opacity)).unwrap().0;
                self.detections.remove(faintest);
            }
            self.detections.push(Detection {
                id,
                ghost: Ghost { position, opacity: 0.0, height_bounds: height, profile: posture_profile(posture) },
                from: position,
                target: position,
                progress: 1.0,
                visible: true,
                target_height: height,
                posture,
            });
        }
    }

    /// Whether a currently tracked person stands within `radius` metres of `point`.
    pub fn occupied(&self, point: Vec2, radius: f32) -> bool {
        self.detections.iter().any(|d| d.visible && d.ghost.position.distance(point) <= radius)
    }

    /// Glides toward each report and fades out lost tracks.
    pub fn advance(&mut self) -> bool {
        let now = Instant::now();
        let dt = self.tick.replace(now).map_or(1.0 / 60.0, |last| now.duration_since(last).as_secs_f32().min(0.1));
        let approach = |current: &mut Vec2, target: Vec2, blend: f32| {
            let changed = *current != target;
            *current = if current.distance_squared(target) < 0.0001 { target } else { current.lerp(target, blend) };
            changed
        };
        let blend = 1.0 - (-dt / 0.18).exp();
        let posture_blend = 1.0 - (-dt / 0.38).exp();
        let stale = self.received.is_none_or(|last| last.elapsed().as_secs_f32() > 5.0);
        let mut moving = false;
        self.ghosts.clear();
        self.detections.retain_mut(|detection| {
            let ghost = &mut detection.ghost;
            detection.visible &= !stale;
            let target_opacity = f32::from(u8::from(detection.visible));
            detection.progress = (detection.progress + dt / 0.20).min(1.0);
            ghost.position = detection.from.lerp(detection.target, detection.progress);
            let was_visible = ghost.opacity > 0.002;
            ghost.opacity += (target_opacity - ghost.opacity) * blend;
            let visible = ghost.opacity > 0.002;
            moving |=
                was_visible != visible || detection.progress < 1.0 || (target_opacity - ghost.opacity).abs() > 0.005;
            if visible {
                if let Some((current, target)) = ghost.height_bounds.as_mut().zip(detection.target_height) {
                    moving |= approach(current, target, blend);
                }
                moving |= approach(&mut ghost.profile, posture_profile(detection.posture), posture_blend);
                self.ghosts.push(*ghost);
            }
            detection.visible || visible
        });
        moving
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::time::Duration;

    #[test]
    fn ghost_glides_to_the_new_position_and_height_then_stops_animating() {
        let mut presence = Presence::default();
        let sample =
            |x, height| Track { id: 1, position: vec2(x, 4.0), height: Some(vec2(0.5, height)), posture: None };
        presence.ingest(&[sample(0.0, 0.75)]);
        presence.ingest(&[sample(0.3, 1.75)]);
        let step = |presence: &mut Presence| {
            presence.tick = Instant::now().checked_sub(Duration::from_millis(100));
            presence.advance()
        };
        assert!(step(&mut presence));
        assert!(presence.ghosts[0].position.abs_diff_eq(vec2(0.15, 4.0), 0.001));
        assert!((0.75..1.75).contains(&presence.ghosts[0].height_bounds.unwrap().y));
        for _ in 0..24 {
            step(&mut presence);
        }
        assert_eq!(presence.ghosts[0].position, vec2(0.3, 4.0));
        assert_eq!(presence.ghosts[0].height_bounds.unwrap().y, 1.75);
        assert!(!step(&mut presence));
    }
}
