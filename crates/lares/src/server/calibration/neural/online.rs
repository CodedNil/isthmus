//! Learn only from independent, simultaneous views of a single confirmed person.
//! All windows are ephemeral. A calibration change invalidates even in-flight work.
use super::{History, Instant, NeuralValidation, RECENT, ReportState, Signature, Snapshot};
use crate::server::calibration::replay;
use glam::Vec2;
use std::{mem, sync::Arc};
use tokio::task::{JoinHandle, spawn_blocking};

type Pair = [Signature; 2];
const BATCH: usize = 64;

#[derive(Default)]
pub(in crate::server) struct Learner {
    base: Option<Arc<Snapshot>>,
    live: Option<Arc<Snapshot>>,
    previous: Option<Pair>,
    batch: Vec<(Pair, Pair)>,
    pending: Option<JoinHandle<Option<Snapshot>>>,
}

impl Learner {
    pub(in crate::server) async fn current(&mut self, model: Option<Arc<Snapshot>>) -> Option<Arc<Snapshot>> {
        if !matches!((&model,&self.base), (Some(a),Some(b)) if Arc::ptr_eq(a,b)) {
            *self = Self { base: model.clone(), live: model, ..Self::default() };
        }
        if let Some(task) = self.pending.take_if(|task| task.is_finished()) {
            match task.await {
                Ok(Some(candidate)) => {
                    tracing::info!(validation=?candidate.validation,"promoting runtime radar model");
                    self.live = Some(Arc::new(candidate));
                }
                Ok(None) => (),
                Err(error) => tracing::warn!(%error,"runtime radar training failed"),
            }
        }
        self.live.clone()
    }

    pub(in crate::server) fn observe(&mut self, history: &History, now: Instant, solo: bool) {
        let Some(base) = &self.base else { return };
        let Some(score) = self.live.as_ref().and_then(|s| s.validation) else { return };
        if self.pending.is_some() || score.position_error.is_none() {
            return;
        }
        if !solo {
            self.previous = None;
            return;
        }
        // Reports arrive independently. Keep the last agreed pair until both sensors refresh.
        let Some(pair) = overlap(base, history, now) else { return };
        let Some(old) = self.previous else {
            self.previous = Some(pair);
            return;
        };
        if old
            .iter()
            .zip(pair)
            .any(|(a, b)| a.sensor != b.sensor || a.id != b.id || b.seen.saturating_duration_since(a.seen) > RECENT)
        {
            self.previous = Some(pair);
            return;
        }
        if old.iter().zip(pair).any(|(a, b)| b.seen.saturating_duration_since(a.seen).as_millis() < 150) {
            return;
        }
        self.previous = Some(pair);
        let velocity = velocities(&old, &pair);
        if velocity.iter().any(|v| !v.is_finite() || v.length() > 2.5) || velocity[0].distance(velocity[1]) > 0.6 {
            return;
        }
        // Staggered radar updates can be half a second apart at rest.
        // Require closer synchronization when observing motion.
        if velocity.iter().any(|v| v.length() >= 0.25)
            && [old, pair].iter().any(|[a, b]| a.seen.max(b.seen).duration_since(a.seen.min(b.seen)).as_millis() > 180)
        {
            return;
        }
        self.batch.push((old, pair));
        if self.batch.len() == BATCH {
            self.previous = None;
            let batch = mem::take(&mut self.batch);
            let base = Arc::clone(base);
            self.pending = Some(spawn_blocking(move || {
                let mut candidate = (*base).clone();
                adapt(&mut candidate, &batch);
                let next = replay::validate(candidate.held_out.iter().map(AsRef::as_ref), &candidate)?;
                candidate.validation = Some(next);
                improves(score, next).then_some(candidate)
            }));
        }
    }
}

fn overlap(base: &Snapshot, history: &History, now: Instant) -> Option<Pair> {
    let mut sources = history
        .reports
        .iter()
        .filter_map(|reports| reports.back())
        .filter(|r| !r.tracks.is_empty() && now.saturating_duration_since(r.seen).as_millis() <= 650);
    for r in [sources.next()?, sources.next()?] {
        if r.state != ReportState::Complete || r.tracks.len() != 1 || r.event.is_none() {
            return None;
        }
    }
    if sources.next().is_some() {
        return None;
    }
    let estimates = base.estimates(history, now);
    let mut fresh = estimates.iter().filter(|e| {
        e.fresh
            && now.saturating_duration_since(e.seen).as_millis() <= 650
            && e.track.uncertainty <= 0.55
            && e.track.presence.is_none_or(|p| p >= 0.8)
    });
    let a = fresh.next()?.signature();
    let b = fresh.next()?.signature();
    let (early, late) = if a.seen <= b.seen { (a, b) } else { (b, a) };
    (a.position.distance(b.position) <= 0.5 && base.association(early, late) > 0.0).then_some([a, b])
}

fn velocities(old: &Pair, new: &Pair) -> [Vec2; 2] {
    [0, 1].map(|i| (new[i].position - old[i].position) / new[i].seen.duration_since(old[i].seen).as_secs_f32())
}

fn adapt(model: &mut Snapshot, batch: &[(Pair, Pair)]) {
    let mut shifts = [Vec2::ZERO; 3];
    let mut stationary = [0u32; 3];
    let mut trust = [0.0; 3];
    let mut count = [0u32; 3];
    for (old, new) in batch {
        let v = velocities(old, new);
        let dt = [0, 1].map(|i| new[i].seen.duration_since(old[i].seen).as_secs_f32());
        let error = [0, 1].map(|i| {
            let predicted = model.fuse(&[Signature { elapsed: dt[i], ..old[i] }]).0.position;
            predicted.distance(new[i].position)
        });
        for i in 0..2 {
            let sensor = new[i].sensor as usize;
            let peer = 1 - i;
            if v.iter().all(|speed| speed.length() < 0.25) {
                shifts[sensor] += (new[peer].position - new[i].position) * 0.5;
                stationary[sensor] += 1;
            }
            trust[sensor] += error[peer] - error[i];
            count[sensor] += 1;
            if model.moving[sensor] {
                model.network.train_motion(&old[i].state, dt[i], v[peer] * dt[i], 0.002);
            }
        }
    }
    for sensor in super::Sensor::ALL {
        let i = sensor as usize;
        if count[i] >= 8 {
            model.network.adjust(sensor, shifts[i] / stationary[i].max(8) as f32, trust[i] / count[i] as f32);
        }
    }
}

fn improves(old: NeuralValidation, new: NeuralValidation) -> bool {
    fn lower<T: PartialOrd>(old: Option<T>, new: Option<T>) -> bool {
        old.is_none_or(|a| new.is_some_and(|b| b <= a))
    }
    let (a, b) = (old.lighting, new.lighting);
    old.recordings > 0
        && new.recordings == old.recordings
        && old
            .position_error
            .zip(new.position_error)
            .is_some_and(|(x, y)| y.is_finite() && y + 0.001 <= x && y <= x * 0.99)
        && lower(old.missed_rate, new.missed_rate)
        && lower(old.false_positive_rate, new.false_positive_rate)
        && lower(old.posture_accuracy.map(|v| -v), new.posture_accuracy.map(|v| -v))
        && lower(old.facing_error_degrees, new.facing_error_degrees)
        && b.arrivals == a.arrivals
        && b.missed <= a.missed
        && b.false_ons <= a.false_ons
        && lower(a.median_delay_ms, b.median_delay_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::calibration::LightingReplay;
    #[test]
    fn corroborated_windows_align_stationary_views_and_teach_motion() {
        use super::super::{Network, Sensor};
        use std::{array, time::Duration};
        let mut model = Snapshot {
            decoder: None,
            rests: Vec::new(),
            network: Network::new(false, [false; 3], false),
            validation: None,
            trained: [true; 3],
            moving: [true; 3],
            held_out: Vec::new(),
        };
        let seen = Instant::now();
        let pair = [Sensor::Kitchen, Sensor::Lounge].map(|sensor| Signature {
            sensor,
            seen,
            id: 1,
            state: array::from_fn(|_| 0.0),
            position: if sensor == Sensor::Kitchen { Vec2::ZERO } else { Vec2::X * 0.4 },
            uncertainty: 0.2,
            height: None,
            elapsed: 0.0,
        });
        let next = pair.map(|s| Signature { seen: seen + Duration::from_millis(500), ..s });
        let moving = next.map(|s| Signature { position: s.position + Vec2::Y * 0.4, ..s });
        let before = model.fuse(&pair[..1]).0.position;
        adapt(&mut model, &[(pair, next); 16]);
        let aligned = model.fuse(&pair[..1]).0.position;
        assert!((aligned.x - before.x - 0.12).abs() < 0.0001);
        assert!((model.fuse(&pair[1..]).0.position.x - before.x + 0.12).abs() < 0.0001);
        adapt(&mut model, &[(pair, moving); 16]);
        let query = Signature { elapsed: 0.5, ..pair[0] };
        assert!(model.fuse(&[query]).0.position.y > before.y);
    }

    #[test]
    fn promotion_requires_labelled_improvement_without_regression() {
        let old = NeuralValidation {
            recordings: 1,
            position_error: Some(0.3),
            missed_rate: Some(0.1),
            false_positive_rate: None,
            posture_accuracy: Some(0.8),
            facing_error_degrees: None,
            lighting: LightingReplay::default(),
        };
        let mut new = NeuralValidation { position_error: Some(0.27), ..old };
        assert!(improves(old, new));
        assert!(!improves(old, old));
        assert!(!improves(old, NeuralValidation { posture_accuracy: None, ..new }));
        assert!(!improves(old, NeuralValidation { missed_rate: Some(0.2), ..new }));
        new.lighting.false_ons = 1;
        assert!(!improves(old, new));
    }
}
