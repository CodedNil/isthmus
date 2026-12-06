//! Live radar tracks mapped into room coordinates.
use crate::net::tracks::Track;
use isthmus::glam::{Vec2, vec2};
use std::time::Instant;

#[derive(Clone, Copy)]
pub struct Ghost {
    pub position: Vec2,
    pub opacity: f32,
    pub height_bounds: Option<Vec2>,
    /// The display silhouette in map axes. The radar does not supply a heading.
    pub profile: Vec2,
}

fn posture_profile(height: Vec2) -> Vec2 {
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

/// A tracked person, drawn gliding from where they were drawn toward their latest radar sample.
struct Detection {
    id: u32,
    /// Where they are drawn now.
    point: Vec2,
    /// Where the current glide started.
    from: Vec2,
    /// The latest radar sample.
    target: Vec2,
    /// How far through the glide, from 0 to 1.
    progress: f32,
    opacity: f32,
    visible: bool,
    height_bounds: Option<Vec2>,
    target_height: Option<Vec2>,
    profile: Vec2,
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
    pub(crate) fn ingest(&mut self, tracks: &[Track]) {
        let now = Instant::now();
        if let Some(last) = self.received.replace(now) {
            let gap = now.duration_since(last).as_secs_f32().clamp(0.2, 2.0);
            self.interval = if self.interval > 0.0 { self.interval.mul_add(0.7, gap * 0.3) } else { gap };
        }
        for detection in &mut self.detections {
            detection.visible = false;
        }
        for track in tracks.iter().take(20) {
            let point = Vec2::from_array(track.plan_position());
            if !point.is_finite() || point.abs().max_element() > 25.0 {
                continue;
            }
            let height = track.height_bounds().map(Vec2::from_array);
            if let Some(detection) = self.detections.iter_mut().find(|d| d.id == track.id) {
                // A new glide starts from wherever the last one got to, so motion never jumps.
                if detection.point.distance(point) > 2.0 {
                    detection.point = point;
                }
                detection.from = detection.point;
                detection.target = point;
                detection.progress = 0.0;
                detection.visible = true;
                if let Some(height) = height {
                    detection.height_bounds.get_or_insert(height);
                    detection.target_height = Some(height);
                }
            } else {
                if self.detections.len() >= 20 {
                    let oldest = self
                        .detections
                        .iter()
                        .enumerate()
                        .min_by(|(_, a), (_, b)| a.opacity.total_cmp(&b.opacity))
                        .map_or(0, |(i, _)| i);
                    self.detections.remove(oldest);
                }
                self.detections.push(Detection {
                    id: track.id,
                    point,
                    from: point,
                    target: point,
                    progress: 1.0,
                    opacity: 0.0,
                    visible: true,
                    height_bounds: height,
                    target_height: height,
                    profile: height.map_or(Vec2::ONE, posture_profile),
                });
            }
        }
    }

    /// Whether a currently tracked person stands within `radius` metres of `point`.
    pub fn occupied(&self, point: Vec2, radius: f32) -> bool {
        self.detections.iter().any(|d| d.visible && d.point.distance(point) <= radius)
    }

    /// Glides each person between radar samples, one sample interval behind, and fades out lost tracks.
    pub fn advance(&mut self) -> bool {
        let now = Instant::now();
        let dt = self.tick.replace(now).map_or(1.0 / 60.0, |last| now.duration_since(last).as_secs_f32().min(0.1));
        let blend = 1.0 - (-dt / 0.18).exp();
        let posture_blend = 1.0 - (-dt / 0.38).exp();
        let stale = self.received.is_none_or(|last| last.elapsed().as_secs_f32() > 5.0);
        self.ghosts.clear();
        let mut moving = false;
        for detection in &mut self.detections {
            if stale {
                detection.visible = false;
            }
            let target_opacity = f32::from(u8::from(detection.visible));
            detection.progress = (detection.progress + dt / self.interval.max(0.2)).min(1.0);
            detection.point = detection.from.lerp(detection.target, detection.progress);
            let visible = detection.opacity > 0.002;
            detection.opacity += (target_opacity - detection.opacity) * blend;
            moving |= visible != (detection.opacity > 0.002);
            moving |= detection.progress < 1.0 || (target_opacity - detection.opacity).abs() > 0.005;
            if detection.opacity > 0.002 {
                if let (Some(current), Some(target)) = (&mut detection.height_bounds, detection.target_height) {
                    if current.distance_squared(target) < 0.0001 {
                        moving |= *current != target;
                        *current = target;
                    } else {
                        *current = current.lerp(target, blend);
                        moving = true;
                    }
                }
                let target_profile = detection.height_bounds.map_or(Vec2::ONE, posture_profile);
                if detection.profile.distance_squared(target_profile) < 0.0001 {
                    moving |= detection.profile != target_profile;
                    detection.profile = target_profile;
                } else {
                    detection.profile = detection.profile.lerp(target_profile, posture_blend);
                    moving = true;
                }
                self.ghosts.push(Ghost {
                    position: detection.point,
                    opacity: detection.opacity,
                    height_bounds: detection.height_bounds,
                    profile: detection.profile,
                });
            }
        }
        self.detections.retain(|d| d.visible || d.opacity > 0.002);
        moving
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        home,
        net::tracks,
        presence::*,
        render::{Scene, SunSettings},
    };
    use core::time::Duration;
    use isthmus::glam::vec2;

    fn room_position(x: f32, y: f32) -> Vec2 {
        Vec2::from_array(tracks::room_position(x, y))
    }

    #[test]
    fn the_posture_silhouette_uses_both_return_height_and_span() {
        let standing = posture_profile(vec2(0.8, 1.75));
        let sitting = posture_profile(vec2(0.49, 0.75));
        let lying = posture_profile(vec2(0.12, 0.46));
        assert!(standing.x < sitting.x && sitting.x < lying.x);
        assert!(standing.y > sitting.y && sitting.y > lying.y);
        assert_eq!(posture_profile(vec2(0.03, 0.59)), Vec2::ONE);
        assert_eq!(posture_profile(vec2(0.03, 1.31)), Vec2::ONE);
    }

    #[test]
    fn overlapping_tracks_merge_once_and_either_sensor_can_supply_the_position() {
        let first = [Track { id: 1, x: -1.62, y: 1.07, minz: Some(0.7), maxz: Some(1.5), ..Track::default() }];
        let lounge = [Track { id: 1, x: -0.10, y: 5.97, minz: Some(0.8), maxz: Some(1.7), ..Track::default() }];
        let merged = tracks::fuse([&first, &lounge, &[]]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, 1);
        assert!((Vec2::from_array(merged[0].plan_position()) - room_position(-1.62, 1.07)).length() < 0.001);
        let [min, max] = merged[0].height_bounds().unwrap();
        assert!((min - 0.7).abs() < 0.001 && (max - 1.7).abs() < 0.001);
        assert_eq!(tracks::fuse([&first, &[], &[]]).len(), 1);
        assert_eq!(tracks::fuse([&[], &lounge, &[]]).len(), 1);
    }

    #[test]
    fn bedroom_tracks_use_the_headboard_mount_and_have_separate_ids() {
        let track = [Track { id: 1, y: 1.0, ..Track::default() }];
        let merged = tracks::fuse([&track, &[], &track]);
        assert_eq!(merged.len(), 2);
        assert_ne!(merged[0].id, merged[1].id);
        let [x, y] = merged[1].plan_position();
        assert!((4.6..4.8).contains(&x) && (0.1..0.2).contains(&y));
    }

    #[test]
    fn people_glide_linearly_between_samples_instead_of_stopping_after_each_one() {
        let track = |x: f32| [Track { id: 1, x, y: 4.0, ..Track::default() }];
        let ago = |seconds: f32| Instant::now().checked_sub(Duration::from_secs_f32(seconds)).unwrap();
        let mut presence = Presence::default();
        presence.ingest(&track(0.0));
        let start = presence.detections[0].point;
        // The next sample arrives one second later, so the glide takes one second.
        presence.received = Some(ago(1.0));
        presence.ingest(&track(0.3));
        let end = room_position(0.3, 4.0);
        // Frames are 0.1 s apart, the longest step `advance` accepts.
        for frame in 1..=10 {
            presence.tick = Some(ago(0.1));
            presence.advance();
            let expected = start.lerp(end, frame as f32 / 10.0);
            assert!(presence.detections[0].point.distance(expected) < 0.001, "frame {frame}");
        }
        assert!(presence.detections[0].point.distance(end) < 0.00001, "the glide ends on the sample");
        presence.tick = Some(ago(0.1));
        assert!(!presence.advance(), "a finished glide needs no more frames");
    }

    #[test]
    fn the_ghost_eases_between_reported_heights() {
        let mut presence = Presence::default();
        let track = |maxz| [Track { id: 1, x: 0.5, y: 4.0, minz: Some(0.5), maxz: Some(maxz), ..Track::default() }];
        presence.ingest(&track(0.75));
        presence.advance();
        assert!((presence.ghosts[0].height_bounds.unwrap().y - 0.75).abs() < 0.001);
        presence.ingest(&track(1.75));
        presence.tick = Instant::now().checked_sub(Duration::from_millis(70));
        assert!(presence.advance());
        let height = presence.ghosts[0].height_bounds.unwrap().y;
        assert!((0.75..1.75).contains(&height));
    }

    #[test]
    fn alignment_preserves_all_three_post_tilt_correspondences() {
        assert!(room_position(1.49, 5.19).distance(vec2(-0.52, 1.98)) < 0.00001);
        let rooms = home::rooms();
        let vertices = rooms.iter().flat_map(|room| room.outline.iter().map(|point| room.position + *point));
        let min = vertices.clone().fold(Vec2::splat(f32::MAX), Vec2::min);
        let max = vertices.fold(Vec2::splat(f32::MIN), Vec2::max);
        let origin = (min + max) * 0.5;
        let scene = Scene::new_at(&rooms, 1_782_043_200.0, SunSettings::default());
        let chair = scene.movers().iter().find(|mover| mover.entity_id == "desk_chair").unwrap();
        let mut presence = Presence::default();
        presence.ingest(&[Track { id: 1, x: 1.49, y: 5.19, ..Track::default() }]);
        assert!(chair.wanted(&presence));
        let kitchen = rooms[2].position - origin;
        assert!(room_position(-1.55, 1.03).distance(vec2(kitchen.x, -kitchen.y)) < 0.00001);
        assert!(room_position(-1.49, 4.85).distance(vec2(-0.35, -0.35)) < 0.00001);
    }
}
