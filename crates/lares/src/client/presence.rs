//! Live radar tracks, animated between samples.
use crate::protocol::tracks::Track;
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

fn posture_profile(height: Option<Vec2>) -> Vec2 {
    let Some(height) = height else { return Vec2::ONE };
    let span = height.y - height.x;
    if height.y <= 0.62 && span <= 0.48 {
        vec2(1.85, 0.60)
    } else if (0.70..=1.36).contains(&height.y) && height.x >= 0.22 && span <= 0.95 {
        vec2(1.21, 0.84)
    } else if height.y >= 1.48 && (span >= 0.42 || height.x >= 1.10) {
        vec2(0.79, 0.99)
    } else {
        Vec2::ONE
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
}

#[derive(Default)]
pub struct Presence {
    detections: Vec<Detection>,
    pub ghosts: Vec<Ghost>,
    received: Option<Instant>,
    tick: Option<Instant>,
    /// Smoothed seconds between radar samples, which sets how long each glide takes.
    interval: f32,
}

impl Presence {
    pub fn ingest(&mut self, tracks: &[Track]) {
        let now = Instant::now();
        if let Some(last) = self.received.replace(now) {
            let gap = now.duration_since(last).as_secs_f32().clamp(0.2, 2.0);
            self.interval = if self.interval > 0.0 { self.interval.mul_add(0.7, gap * 0.3) } else { gap };
        }
        self.detections.iter_mut().for_each(|detection| detection.visible = false);
        for &Track { id, position, height } in tracks.iter().take(MAX_PEOPLE) {
            if let Some(detection) = self.detections.iter_mut().find(|detection| detection.id == id) {
                // A new glide starts from wherever the last one got to, so motion never jumps.
                if detection.ghost.position.distance_squared(position) > 4.0 {
                    detection.ghost.position = position;
                }
                detection.from = detection.ghost.position;
                detection.target = position;
                detection.progress = 0.0;
                detection.visible = true;
                detection.target_height = height.or(detection.target_height);
                detection.ghost.height_bounds = detection.ghost.height_bounds.or(height);
                continue;
            }
            if self.detections.len() >= MAX_PEOPLE {
                let faintest = self.detections.iter().enumerate();
                let faintest = faintest.min_by(|(_, a), (_, b)| a.ghost.opacity.total_cmp(&b.ghost.opacity)).unwrap().0;
                self.detections.remove(faintest);
            }
            self.detections.push(Detection {
                id,
                ghost: Ghost { position, opacity: 0.0, height_bounds: height, profile: posture_profile(height) },
                from: position,
                target: position,
                progress: 1.0,
                visible: true,
                target_height: height,
            });
        }
    }

    /// Whether a currently tracked person stands within `radius` metres of `point`.
    pub fn occupied(&self, point: Vec2, radius: f32) -> bool {
        self.detections.iter().any(|d| d.visible && d.ghost.position.distance(point) <= radius)
    }

    /// Glides each person between radar samples, one sample interval behind, and fades out lost tracks.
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
            detection.progress = (detection.progress + dt / self.interval.max(0.2)).min(1.0);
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
                moving |= approach(&mut ghost.profile, posture_profile(ghost.height_bounds), posture_blend);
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
    use crate::{
        floor_plan::{
            RoomId,
            model::{self, Kind},
        },
        protocol::tracks::room_position,
        render::scene::Scene,
    };
    use core::time::Duration;

    fn track(x: f32, y: f32, height: Option<Vec2>) -> [Track; 1] {
        [Track { id: 1, position: room_position(vec2(x, y)), height }]
    }

    #[test]
    fn posture_profiles() {
        let [standing, sitting, lying, crouching, reaching] =
            [(0.8, 1.75), (0.49, 0.75), (0.12, 0.46), (0.03, 0.59), (0.03, 1.31)]
                .map(|(low, high)| posture_profile(Some(vec2(low, high))));
        assert!(standing.x < sitting.x && sitting.x < lying.x);
        assert!(standing.y > sitting.y && sitting.y > lying.y);
        assert_eq!([crouching, reaching], [Vec2::ONE; 2]);
    }

    #[test]
    fn ghost_glide() {
        let ago = |seconds: f32| Instant::now().checked_sub(Duration::from_secs_f32(seconds)).unwrap();
        let mut presence = Presence::default();
        presence.ingest(&track(0.0, 4.0, None));
        let start = presence.detections[0].ghost.position;
        presence.received = Some(ago(1.0));
        presence.ingest(&track(0.3, 4.0, None));
        let end = room_position(vec2(0.3, 4.0));
        // Frames are 0.1 s apart, the longest step `advance` accepts.
        for frame in 1..=10 {
            presence.tick = Some(ago(0.1));
            presence.advance();
            let expected = start.lerp(end, frame as f32 / 10.0);
            assert!(presence.detections[0].ghost.position.distance(expected) < 0.001, "frame {frame}");
        }
        assert!(presence.detections[0].ghost.position.distance(end) < 0.00001, "the glide ends on the sample");
        presence.tick = Some(ago(0.1));
        assert!(!presence.advance(), "a finished glide needs no more frames");
    }

    #[test]
    fn ghost_height() {
        let mut presence = Presence::default();
        presence.ingest(&track(0.5, 4.0, Some(vec2(0.5, 0.75))));
        presence.advance();
        assert!((presence.ghosts[0].height_bounds.unwrap().y - 0.75).abs() < 0.001);
        presence.ingest(&track(0.5, 4.0, Some(vec2(0.5, 1.75))));
        presence.tick = Instant::now().checked_sub(Duration::from_millis(70));
        assert!(presence.advance());
        let height = presence.ghosts[0].height_bounds.unwrap().y;
        assert!((0.75..1.75).contains(&height));
    }

    #[test]
    fn radar_alignment() {
        let scene = Scene::new(&model::rooms(), 0.0);
        let chair = scene.objects.iter().find(|object| object.kind == Kind::Chair).unwrap().pos.truncate();
        assert!(room_position(vec2(1.49, 5.19)).distance(chair) < 0.45);
        let kitchen = (RoomId::Kitchen.footprint().0 - RoomId::plan_origin()) * vec2(1.0, -1.0);
        assert!(room_position(vec2(-1.55, 1.03)).distance(kitchen) < 0.00001);
        assert!(room_position(vec2(-1.49, 4.85)).distance(vec2(-0.35, -0.35)) < 0.00001);
    }
}
