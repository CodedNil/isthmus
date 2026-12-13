//! Live radar tracks, animated between samples.
use crate::protocol::{calibration::Posture, tracks::Track};
use isthmus::glam::Vec2;
#[cfg(test)]
use isthmus::glam::vec2;
use std::time::Instant;

const MAX_PEOPLE: usize = 20;
const HANDOFF_RADIUS: f32 = 0.30;

#[derive(Clone, Copy)]
pub struct Ghost {
    pub position: Vec2,
    pub opacity: f32,
    pub height_bounds: Option<Vec2>,
    /// Blend weights for sitting and lying. The remainder is standing.
    pub pose: Vec2,
    pub facing: Option<Vec2>,
}

const fn pose_weights(posture: Option<Posture>) -> Vec2 {
    match posture {
        Some(Posture::Standing) | None => Vec2::ZERO,
        Some(Posture::Sitting) => Vec2::X,
        Some(Posture::Lying) => Vec2::Y,
    }
}

struct Detection {
    id: u32,
    ghost: Ghost,
    target: Vec2,
    velocity: Vec2,
    trend: Vec2,
    sample: Instant,
    response: f32,
    provisional: bool,
    visible: bool,
    target_height: Option<Vec2>,
    posture: Option<Posture>,
    target_facing: Option<Vec2>,
}

#[derive(Default)]
pub struct Presence {
    detections: Vec<Detection>,
    pub ghosts: Vec<Ghost>,
    received: Option<Instant>,
    tick: Option<Instant>,
}

impl Presence {
    pub fn ingest(&mut self, tracks: &[Track]) -> bool {
        let tracks = &tracks[..tracks.len().min(MAX_PEOPLE)];
        let near = |a: Vec2, b: Vec2| a.distance_squared(b) < HANDOFF_RADIUS * HANDOFF_RADIUS;
        let shown = |track: &&Track| {
            !track.provisional || !tracks.iter().any(|other| !other.provisional && near(track.position, other.position))
        };
        let count = self.detections.len();
        self.detections.retain(|detection| {
            let mut visible = tracks.iter().filter(shown);
            visible.clone().any(|track| track.id == detection.id)
                || !visible.any(|track| near(track.position, detection.ghost.position))
        });
        let mut changed = self.detections.len() != count;
        let now = Instant::now();
        self.received = Some(now);
        self.detections.iter_mut().for_each(|detection| detection.visible = false);
        for &Track { id, position, height, posture, facing, provisional, uncertainty } in tracks.iter().filter(shown) {
            let response = (0.038 + uncertainty * 0.045).min(0.10);

            if let Some(detection) = self.detections.iter_mut().find(|detection| detection.id == id) {
                if detection.target != position {
                    changed = true;
                    let gap = now.duration_since(detection.sample).as_secs_f32();
                    detection.trend = if !provisional && !detection.provisional && (0.025..0.35).contains(&gap) {
                        let speed = ((position - detection.target) / gap).clamp_length_max(2.5);
                        detection.trend.lerp(speed, 0.65)
                    } else {
                        Vec2::ZERO
                    };
                    detection.target = position;
                    detection.sample = now;
                    detection.response = response;
                }
                detection.provisional = provisional;
                detection.visible = true;
                detection.target_height = height;
                detection.posture = posture;
                detection.target_facing = facing;
                detection.ghost.height_bounds =
                    height.map(|measured| detection.ghost.height_bounds.unwrap_or(measured));
                continue;
            }
            if self.detections.len() >= MAX_PEOPLE {
                let faintest = self.detections.iter().enumerate();
                let faintest = faintest.min_by(|(_, a), (_, b)| a.ghost.opacity.total_cmp(&b.ghost.opacity)).unwrap().0;
                self.detections.remove(faintest);
            }
            changed = true;
            self.detections.push(Detection {
                id,
                ghost: Ghost {
                    position,
                    opacity: if provisional { 0.26 } else { 0.72 },
                    height_bounds: height,
                    pose: pose_weights(posture),
                    facing,
                },
                target: position,
                velocity: Vec2::ZERO,
                trend: Vec2::ZERO,
                sample: now,
                response,
                provisional,
                visible: true,
                target_height: height,
                posture,
                target_facing: facing,
            });
        }
        changed
    }

    /// Only live, confirmed tracks can move furniture or doors.
    pub fn confirmed(&self) -> impl Iterator<Item = (&Ghost, Option<Posture>)> {
        self.detections.iter().filter(|d| d.visible && !d.provisional).map(|d| (&d.ghost, d.posture))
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
            let target_opacity = if !detection.visible {
                0.0
            } else if detection.provisional {
                0.38
            } else {
                1.0
            };
            // Integrate a critically damped spring analytically. Preserve velocity
            // on corrections and coast for at most one missed server tick.
            let age = now.duration_since(detection.sample).as_secs_f32();
            let lead = if detection.visible { age.min(0.12) * (1. - ((age - 0.12) / 0.18).clamp(0., 1.)) } else { 0. };
            let goal = detection.target + detection.trend * lead;
            let offset = ghost.position - goal;
            let omega = detection.response.recip();
            let decay = (-omega * dt).exp();
            let impulse = (detection.velocity + offset * omega) * dt;
            let next = goal + (offset + impulse) * decay;
            detection.velocity = ((detection.velocity - impulse * omega) * decay).clamp_length_max(5.);
            ghost.position += (next - ghost.position).clamp_length_max(5. * dt);
            let settled = ghost.position.distance_squared(detection.target) < 0.000_001
                && detection.velocity.length_squared() < 0.0004
                && (detection.trend == Vec2::ZERO || age >= 0.30);
            if settled {
                ghost.position = detection.target;
                detection.velocity = Vec2::ZERO;
            }
            let was_visible = ghost.opacity > 0.002;
            ghost.opacity += (target_opacity - ghost.opacity) * blend;
            let visible = ghost.opacity > 0.002;
            moving |= was_visible != visible || !settled || (target_opacity - ghost.opacity).abs() > 0.005;
            if visible {
                if let Some((current, target)) = ghost.height_bounds.as_mut().zip(detection.target_height) {
                    moving |= approach(current, target, blend);
                }
                moving |= approach(&mut ghost.pose, pose_weights(detection.posture), posture_blend);
                let heading = detection.target_facing.map(|heading| {
                    ghost.facing.map_or(heading, |previous| {
                        let angle = previous.angle_to(heading);
                        if angle.abs() < 0.01 {
                            heading
                        } else {
                            previous.rotate(Vec2::from_angle(angle * posture_blend))
                        }
                    })
                });
                moving |= heading != ghost.facing;
                ghost.facing = heading;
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
    fn overlapping_handoff_ghosts_clear_without_hiding_two_confirmed_people() {
        let track = |id, x, provisional| Track {
            id,
            position: vec2(x, 0.0),
            height: None,
            posture: None,
            facing: None,
            provisional,
            uncertainty: 0.2,
        };
        let mut presence = Presence::default();
        presence.ingest(&[track(1, 0.0, false), track(2, 0.1, true)]);
        presence.advance();
        assert_eq!(presence.ghosts.len(), 1);
        presence.ingest(&[track(2, 0.1, true)]);
        presence.advance();
        assert_eq!(presence.ghosts.len(), 1, "the old confirmed ghost should clear during an ID change");
        presence.ingest(&[track(3, 0.12, false), track(4, 0.2, false)]);
        presence.advance();
        assert_eq!(presence.ghosts.len(), 2);
    }

    #[test]
    fn ghost_glides_to_the_new_position_and_height_then_stops_animating() {
        let mut presence = Presence::default();
        let sample = |x, height| Track {
            id: 1,
            position: vec2(x, 4.0),
            height: Some(vec2(0.5, height)),
            posture: None,
            facing: None,
            provisional: false,
            uncertainty: 0.2,
        };
        let mut first = sample(0.0, 0.75);
        first.provisional = true;
        presence.ingest(&[first]);
        presence.advance();
        assert!((0.2..0.4).contains(&presence.ghosts[0].opacity));
        assert!(!presence.confirmed().any(|(g, _)| g.position.distance(vec2(0.0, 4.0)) <= 0.2));
        presence.ingest(&[sample(0.3, 1.75)]);
        let step = |presence: &mut Presence| {
            presence.tick = Instant::now().checked_sub(Duration::from_millis(25));
            presence.advance()
        };
        assert!(step(&mut presence));
        assert!((0.0..0.15).contains(&presence.ghosts[0].position.x));
        assert!((0.75..1.75).contains(&presence.ghosts[0].height_bounds.unwrap().y));
        assert!(!presence.ingest(&[sample(0.3, 1.75)]), "the same target must not restart the glide");
        assert!(step(&mut presence));
        assert!(presence.confirmed().any(|(g, _)| (0.05..0.3).contains(&g.position.x)));
        for _ in 0..48 {
            step(&mut presence);
        }
        assert_eq!(presence.ghosts[0].position, vec2(0.3, 4.0));
        assert_eq!(presence.ghosts[0].height_bounds.unwrap().y, 1.75);
        assert!(!step(&mut presence));
        presence.ingest(&[sample(4.0, 1.75)]);
        step(&mut presence);
        assert!(presence.ghosts[0].position.x < 0.44, "large corrections must not teleport");
        let mut oriented = sample(0.3, 1.75);
        oriented.facing = Some(-Vec2::X);
        presence.ingest(&[oriented.clone()]);
        step(&mut presence);
        assert_eq!(presence.ghosts[0].facing, Some(-Vec2::X));
        oriented.facing = Some(Vec2::Y);
        presence.ingest(&[oriented]);
        step(&mut presence);
        let turning = presence.ghosts[0].facing.unwrap();
        assert!(turning.x < 0.0 && turning.y > 0.0);
    }
}
