//! Capture and review the marker and the radar reports in one timeline.
use super::{
    Evidence, Model, SessionData, acceptable, cell,
    fit::coordinate_median,
    replay::{self, Report},
    room,
};
use crate::{
    protocol::{
        calibration::{Label, Preview},
        tracks::{RadarTrack, Sensor},
    },
    server::radar::{Coverage, Observation, ReportState},
};
use glam::{Vec2, vec2};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::Instant;

pub(super) struct Run {
    pub(super) until: Instant,
    pub(super) labels: Vec<(Instant, Label)>,
    pub(super) observations: Vec<Observation>,
    pub(super) last: [Option<Instant>; 3],
    pub(super) origin: Vec2,
}

impl Run {
    pub(super) fn sample(&mut self, observations: &[Observation]) {
        for reading in observations {
            let last = &mut self.last[reading.sensor as usize];
            if last.is_some_and(|seen| seen >= reading.seen)
                || reading.seen < self.labels[0].0
                || reading.seen > self.until
            {
                continue;
            }
            *last = Some(reading.seen);
            if self.observations.len() < 1800 {
                self.observations.push(reading.clone());
            }
        }
    }

    pub(super) fn sample_empty(&mut self, coverage: [Coverage; 3], now: Instant) {
        for (sensor, state) in Sensor::ALL.into_iter().zip(coverage) {
            // Shelly can leave an explicitly empty state in force between events.
            // Sample only that live lease, at its reported one-second cadence.
            if matches!(state, Coverage::Empty(until) if now < until)
                && self.last[sensor as usize]
                    .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(950))
            {
                self.sample(&[Observation {
                    sensor,
                    seen: now,
                    tracks: Vec::new(),
                    delay: Duration::ZERO,
                    state: ReportState::Complete,
                }]);
            }
        }
    }

    fn label_at(&self, at: Instant) -> Option<(Label, bool)> {
        let index = self.labels.partition_point(|(seen, _)| *seen <= at).checked_sub(1)?;
        let (start, mut label) = self.labels[index];
        let moving = if let Some(&(end, following)) = self.labels.get(index + 1)
            && label.posture == following.posture
            && end > start
            && end.duration_since(start) < Duration::from_millis(500)
        {
            let t = at.duration_since(start).as_secs_f32() / end.duration_since(start).as_secs_f32();
            let moving = label.position.distance(following.position) > 0.03;
            label.position = label.position.lerp(following.position, t);
            moving
        } else {
            false
        };
        Some((label, moving))
    }

    fn candidate<'reading>(
        &self,
        reading: &'reading Observation,
        label: Label,
        model: &Model,
    ) -> Option<&'reading RadarTrack> {
        let fit = &model.fits[reading.sensor as usize];
        let radius = fit.matching_radius();
        let mut ranked = reading
            .tracks
            .iter()
            .filter_map(|track| {
                let raw = vec2(track.x, track.y);
                let distance = fit.map(raw).distance(label.position);
                (distance <= radius)
                    .then_some((distance + fit.height_cost(label.posture, track.height_bounds()), track))
            })
            .collect::<Vec<_>>();
        ranked.sort_unstable_by(|left, right| left.0.total_cmp(&right.0));
        if let Some(&(score, track)) = ranked.first() {
            return ranked.get(1).is_none_or(|other| other.0 - score >= 0.40).then_some(track);
        }
        // The old alignment can miss a person after a remount. Require a unique
        // local return that persists across reports before using it as evidence.
        let [track] = reading.tracks.as_slice() else { return None };
        if room(label.position, self.origin) != Some(reading.sensor.mount().room) {
            return None;
        }
        let persistent = self
            .observations
            .iter()
            .filter(|other| {
                other.sensor == reading.sensor
                    && other.seen.max(reading.seen).duration_since(other.seen.min(reading.seen))
                        <= Duration::from_secs(3)
                    && matches!(other.tracks.as_slice(), [other] if other.id == track.id)
            })
            .take(3)
            .count()
            == 3;
        persistent.then_some(track)
    }

    fn corroborate_mark(&self, reading: &Observation, label: Label, model: &Model) -> Label {
        // A second calibrated view can absorb a little drag or timing error.
        // It never supplies a landmark outside the user's labelled vicinity.
        let at = reading.seen - reading.delay - model.delay(reading.sensor);
        let start = self.observations.partition_point(|sample| sample.seen < at - Duration::from_millis(250));
        let peer = self.observations[start..]
            .iter()
            .take_while(|sample| sample.seen <= at + Duration::from_millis(1600))
            .filter(|sample| sample.sensor != reading.sensor && sample.state == ReportState::Complete)
            .filter_map(|sample| {
                let measured_at = sample.seen - sample.delay - model.delay(sample.sensor);
                if measured_at.max(at).duration_since(measured_at.min(at)) > Duration::from_millis(200)
                    || !model
                        .detectability(sample.sensor, label.position, Some(label.posture))
                        .is_some_and(|p| p >= 0.60)
                {
                    return None;
                }
                let mut candidates = sample
                    .tracks
                    .iter()
                    .map(|point| model.map(sample.sensor, vec2(point.x, point.y)))
                    .filter(|&point| point.distance_squared(label.position) <= 0.45 * 0.45);
                let point = candidates.next()?;
                candidates.next().is_none().then_some(point)
            })
            .min_by(|left, right| {
                left.distance_squared(label.position).total_cmp(&right.distance_squared(label.position))
            });
        peer.map_or(label, |point| Label { position: label.position.lerp(point, 0.20), ..label })
    }

    pub(super) fn lag(&self, sensor: Sensor, model: &Model) -> Option<f32> {
        let prior = model.delay(sensor);
        let samples: Vec<_> = self
            .observations
            .iter()
            .filter(|sample| sample.sensor == sensor)
            .filter_map(|sample| {
                let at = sample.seen - sample.delay;
                let (label, _) = self.label_at(at - prior)?;
                let track = self.candidate(sample, label, model)?;
                Some((at, track.id, model.map(sensor, vec2(track.x, track.y))))
            })
            .collect();
        let score = |delay: f32| {
            let lag = Duration::from_secs_f32(delay);
            let mut errors = Vec::new();
            for pair in samples.windows(2) {
                let [(first, first_id, a), (last, last_id, b)] = pair else { continue };
                let interval = last.saturating_duration_since(*first);
                if first_id != last_id || !(Duration::from_millis(220)..=Duration::from_secs(2)).contains(&interval) {
                    continue;
                }
                // Every candidate delay is scored on the same labelled intervals.
                if *first < self.labels[0].0 + Duration::from_millis(900) || b.distance(*a) < 0.22 {
                    continue;
                }
                let (Some((from, _)), Some((to, _))) = (self.label_at(*first - lag), self.label_at(*last - lag)) else {
                    continue;
                };
                errors.push(((b - a) - (to.position - from.position)).length().min(1.3));
            }
            if errors.len() < 5 {
                return None;
            }
            errors.sort_by(f32::total_cmp);
            Some(0.65 * errors[errors.len() / 2] + 0.35 * errors[errors.len() * 4 / 5])
        };
        let baseline = score(prior.as_secs_f32())?;
        let (delay, error) = (0..=9)
            .map(|step| step as f32 * 0.1)
            .filter_map(|delay| Some((delay, score(delay)? + 0.03 * delay)))
            .min_by(|(_, a), (_, b)| a.total_cmp(b))?;
        (error + 0.08 < baseline && error < baseline * 0.90).then_some(delay)
    }

    pub(super) fn review(mut self, model: &Model) -> (Arc<SessionData>, Preview) {
        let delay = Sensor::ALL.map(|sensor| self.lag(sensor, model));
        let mut hits = BTreeMap::<_, Vec<Evidence>>::new();
        let mut empty = BTreeMap::<_, (Sensor, Vec2, Instant, usize)>::new();
        let mut matched = 0;
        let mut reports = Vec::new();
        self.observations.sort_by_key(|report| report.seen);
        for reading in &self.observations {
            let sensor = reading.sensor;
            let lag = delay[sensor as usize].map_or_else(|| model.delay(sensor), Duration::from_secs_f32);
            let Some((label, moving)) = self.label_at(reading.seen - reading.delay - lag) else { continue };
            let Some(occupied) = room(label.position, self.origin) else { continue };
            reports.push(Report::new(reading, self.labels[0].0, label));
            let chosen = self.candidate(reading, label, model);
            let target = if moving && chosen.is_some() { self.corroborate_mark(reading, label, model) } else { label };
            for track in &reading.tracks {
                let raw = vec2(track.x, track.y);
                let mapped = model.map(sensor, raw);
                if chosen.is_some_and(|chosen| chosen.id == track.id) {
                    matched += 1;
                    let observation = Evidence {
                        sensor,
                        raw,
                        label: Some(target),
                        height: track.height_bounds(),
                        weight: if moving { 0.45 } else { 1.0 },
                    };
                    hits.entry((sensor as usize, cell(label.position), label.posture as usize, moving))
                        .or_default()
                        .push(observation);
                } else if reading.state == ReportState::Complete
                    && mapped.distance(label.position) > 2.3
                    && room(mapped, self.origin).is_some_and(|other| other != occupied)
                {
                    let entry = empty.entry((sensor as usize, cell(raw))).or_insert((sensor, raw, reading.seen, 1));
                    if entry.2 != reading.seen {
                        entry.2 = reading.seen;
                        entry.3 += 1;
                    }
                }
            }
        }

        let mut points = Vec::new();
        for ((_, _, _, moving), observations) in hits {
            let mut raw: Vec<_> = observations.iter().map(|point| point.raw).collect();
            let mut positions: Vec<_> =
                observations.iter().filter_map(|point| point.label.map(|label| label.position)).collect();
            let mut heights: Vec<_> = observations.iter().filter_map(|point| point.height).collect();
            let mut representative = observations[0];
            representative.raw = coordinate_median(&mut raw);
            if let Some(label) = &mut representative.label {
                label.position = coordinate_median(&mut positions);
            }
            representative.height = (!heights.is_empty()).then(|| coordinate_median(&mut heights));
            representative.weight = (observations.iter().map(|point| point.weight).sum::<f32>() / 3.0).min(1.0);
            let stationary: Vec<_> = observations
                .iter()
                .filter(|point| {
                    point.label.zip(representative.label).is_some_and(|(a, b)| a.position.distance(b.position) < 0.06)
                })
                .collect();
            if !moving && stationary.len() >= 3 {
                let count = stationary.len().min(5);
                for index in 0..count {
                    let sampled = *stationary[index * (stationary.len() - 1) / (count - 1)];
                    points.push(Evidence { weight: representative.weight / count as f32, ..sampled });
                }
            } else {
                points.push(representative);
            }
        }
        let ghosts: Vec<_> = empty
            .into_values()
            .filter(|&(sensor, raw, _, count)| {
                matched >= 3
                    && count >= 2
                    && !points
                        .iter()
                        .any(|point| point.sensor == sensor && point.raw.distance_squared(raw) < 0.55 * 0.55)
            })
            .map(|(sensor, raw, ..)| Evidence { sensor, raw, label: None, height: None, weight: 0.0 })
            .collect();
        let empty_points = ghosts.iter().take(48).map(|point| model.map(point.sensor, point.raw)).collect();
        let empty = ghosts.len() as u16;
        points.extend(ghosts);

        let proposed = Arc::new(SessionData { points, delay, replay: reports });
        let validation = model.validate(&proposed);
        let trial = model.with(Arc::clone(&proposed));
        let replay = replay::run(&proposed.replay, &trial, Some(model), self.origin);
        let missed = proposed
            .replay
            .iter()
            .filter(|report| {
                let region = room(report.label.position, self.origin);
                let in_range = region == Some(report.sensor.mount().room)
                    || model
                        .detectability(report.sensor, report.label.position, Some(report.label.posture))
                        .is_some_and(|p| p >= 0.5);
                in_range && report.hit(&trial.fits[report.sensor as usize]) == Some(false)
            })
            .count() as u16;
        let median = |index: usize| {
            let mut errors: Vec<_> = replay.points.iter().map(|point| point[index].distance(point[0])).collect();
            errors.sort_by(f32::total_cmp);
            errors.get(errors.len() / 2).copied().unwrap_or_default()
        };
        let preview = Preview {
            matched,
            missed,
            empty,
            before: median(1),
            after: median(2),
            validation,
            can_save: (matched >= 2 || missed >= 3) && acceptable(validation),
            empty_points,
            points: replay.points.iter().step_by(replay.points.len().div_ceil(96).max(1)).copied().collect(),
        };
        (proposed, preview)
    }
}
