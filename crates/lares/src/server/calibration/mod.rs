//! Labelled radar recordings, validation, and the active calibration.
use self::fit::{Fit, coordinate_median, validation_score};
use super::radar::Observation;
use crate::{
    floor_plan::RoomId,
    protocol::{
        calibration::{Action, Label, Posture, Preview, Status},
        decode, encode,
        socket::invalid,
        tracks::{RadarTrack, Sensor},
    },
};
use glam::{Vec2, vec2};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    sync::{Mutex, watch},
    task::spawn_blocking,
    time::Instant,
};
use tracing::warn;

mod fit;

const FILE_HEADER: &[u8] = b"LARES-PRESENCE\x02";
const MAX_SESSIONS: usize = 64;
const CELL: f32 = 0.75;

fn cell(point: Vec2) -> [i32; 2] {
    (point / CELL).floor().as_ivec2().to_array()
}

fn room(point: Vec2, origin: Vec2) -> Option<RoomId> {
    RoomId::at(origin + point * vec2(1.0, -1.0))
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
struct Evidence {
    sensor: Sensor,
    raw: Vec2,
    label: Option<Label>,
    height: Option<Vec2>,
    weight: f32,
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
struct SessionData {
    points: Vec<Evidence>,
    delay: [Option<f32>; 3],
}

#[derive(Clone)]
pub(super) struct Model {
    sessions: Vec<SessionData>,
    fits: [Fit; 3],
}

impl Default for Model {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Model {
    fn new(sessions: Vec<SessionData>) -> Self {
        let fits = Sensor::ALL.map(|sensor| Fit::train(sensor, &sessions));
        Self { sessions, fits }
    }

    fn with(&self, session: SessionData) -> Self {
        let mut sessions = self.sessions.clone();
        if sessions.len() >= MAX_SESSIONS {
            sessions.remove(0);
        }
        sessions.push(session);
        Self::new(sessions)
    }

    pub(super) fn map(&self, sensor: Sensor, raw: Vec2) -> Vec2 {
        self.fits[sensor as usize].map(raw)
    }

    pub(super) fn posture(&self, sensor: Sensor, height: Option<Vec2>) -> Option<Posture> {
        self.fits[sensor as usize].posture(height?)
    }

    pub(super) fn delay(&self, sensor: Sensor) -> Duration {
        Duration::from_secs_f32(self.fits[sensor as usize].delay())
    }

    pub(super) fn suspect(&self, sensor: Sensor, raw: Vec2) -> bool {
        let location = cell(raw);
        let mut empty = 0;
        let mut occupied = 0;
        for session in &self.sessions {
            let points = || session.points.iter().filter(|point| point.sensor == sensor && cell(point.raw) == location);
            if points().any(|point| point.label.is_some()) {
                occupied += 1;
            } else if points().any(|point| point.label.is_none()) {
                empty += 1;
            }
        }
        empty >= 2 && empty > occupied * 2
    }

    fn validate(&self, proposed: &SessionData, origin: Vec2) -> Option<[f32; 2]> {
        // Hold out earlier recordings in turn. Keep the same evaluation data for both fits.
        if self.sessions.len() < 2 {
            return None;
        }
        let mut changed = [false; 3];
        for point in proposed.points.iter().filter(|point| point.label.is_some()) {
            changed[point.sensor as usize] = true;
        }
        let region = |point| room(point, origin);
        let mut scores = [0.0; 2];
        let mut count = 0.0;
        for (held, session) in self
            .sessions
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, session)| {
                session.points.iter().any(|point| point.label.is_some() && changed[point.sensor as usize])
            })
            .take(4)
        {
            let mut training: Vec<_> = self
                .sessions
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != held)
                .map(|(_, session)| session.clone())
                .collect();
            let relevant: Vec<_> =
                session.points.iter().filter(|point| changed[point.sensor as usize]).copied().collect();
            let baseline = Sensor::ALL.map(|sensor| Fit::train(sensor, &training));
            let Some(before) = validation_score(&baseline, &relevant, region) else { continue };
            training.push(proposed.clone());
            let trial = Sensor::ALL.map(|sensor| Fit::train(sensor, &training));
            let Some(after) = validation_score(&trial, &relevant, region) else { continue };
            scores[0] += before;
            scores[1] += after;
            count += 1.0;
        }
        (count >= 2.0).then(|| scores.map(|score| score / count))
    }
}

pub(super) struct Store {
    path: Option<PathBuf>,
    model: Mutex<Model>,
}

impl Store {
    pub(super) fn open(state_path: Option<&Path>) -> (Self, Model) {
        let path = state_path.map(|path| path.with_file_name("presence.postcard"));
        let model = path.as_ref().map_or_else(Model::default, |path| {
            match fs::read(path).and_then(|bytes| {
                let payload =
                    bytes.strip_prefix(FILE_HEADER).ok_or_else(|| invalid("unsupported calibration format"))?;
                decode(payload)
            }) {
                Ok(sessions) => Model::new(sessions),
                Err(error) => {
                    if error.kind() != io::ErrorKind::NotFound {
                        warn!(%error, "Could not load Lares presence calibration");
                    }
                    Model::default()
                }
            }
        });
        (Self { path, model: Mutex::new(model.clone()) }, model)
    }

    async fn update(
        &self,
        model_feed: &watch::Sender<Model>,
        edit: impl FnOnce(Model) -> Option<Model> + Send + 'static,
    ) -> io::Result<bool> {
        let mut model = self.model.lock().await;
        let current = model.clone();
        let path = self.path.clone();
        let next = spawn_blocking(move || {
            let Some(next) = edit(current) else { return Ok::<_, io::Error>(None) };
            if let Some(path) = path {
                let bytes = encode(&next.sessions)?;
                let directory =
                    path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                fs::create_dir_all(directory)?;
                let mut file = NamedTempFile::new_in(directory)?;
                file.write_all(FILE_HEADER)?;
                file.write_all(&bytes)?;
                file.as_file().sync_all()?;
                file.persist(&path).map_err(|error| error.error)?;
                File::open(directory)?.sync_all()?;
            }
            Ok(Some(next))
        })
        .await
        .map_err(io::Error::other)??;
        let Some(next) = next else { return Ok(false) };
        model.clone_from(&next);
        drop(model_feed.send_replace(next));
        drop(model);
        Ok(true)
    }
}

struct Run {
    until: Instant,
    labels: Vec<(Instant, Label)>,
    observations: Vec<Observation>,
    last: [Option<Instant>; 3],
    origin: Vec2,
}

impl Run {
    fn sample(&mut self, observations: &[Observation]) {
        for reading in observations.iter().filter(|reading| !reading.tracks.is_empty()) {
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

    fn label_at(&self, at: Instant) -> Option<(Label, bool)> {
        let index = self.labels.partition_point(|(seen, _)| *seen <= at).checked_sub(1)?;
        let (start, mut label) = self.labels[index];
        let moving = if let Some(&(end, following)) = self.labels.get(index + 1)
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
        let &(score, track) = ranked.first()?;
        ranked.get(1).is_none_or(|other| other.0 - score >= 0.40).then_some(track)
    }

    fn lag(&self, sensor: Sensor, model: &Model) -> Option<f32> {
        let prior = model.delay(sensor);
        let samples: Vec<_> = self
            .observations
            .iter()
            .filter(|sample| sample.sensor == sensor)
            .filter_map(|sample| {
                let (label, _) = self.label_at(sample.seen - prior)?;
                let track = Self::candidate(sample, label, model)?;
                Some((sample.seen, model.map(sensor, vec2(track.x, track.y))))
            })
            .collect();
        let score = |delay: f32| {
            let lag = Duration::from_secs_f32(delay);
            let mut errors = Vec::new();
            for pair in samples.windows(2) {
                let [(first, a), (last, b)] = pair else { continue };
                let interval = last.saturating_duration_since(*first);
                if !(Duration::from_millis(220)..=Duration::from_secs(2)).contains(&interval) {
                    continue;
                }
                let (Some((from, _)), Some((to, _))) = (self.label_at(*first - lag), self.label_at(*last - lag)) else {
                    continue;
                };
                let labelled = to.position - from.position;
                if labelled.length() >= 0.17 || b.distance(*a) >= 0.22 {
                    errors.push(((b - a) - labelled).length().min(1.3));
                }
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

    fn review(self, model: &Model) -> (SessionData, Preview) {
        let delay = Sensor::ALL.map(|sensor| self.lag(sensor, model));
        let mut hits = BTreeMap::<_, Vec<Evidence>>::new();
        let mut empty = BTreeMap::<_, (Sensor, Vec2, Instant, usize)>::new();
        let mut matches = Vec::new();
        for reading in &self.observations {
            let lag =
                delay[reading.sensor as usize].map_or_else(|| model.delay(reading.sensor), Duration::from_secs_f32);
            let Some((label, moving)) = self.label_at(reading.seen - lag) else { continue };
            let Some(occupied) = room(label.position, self.origin) else { continue };
            let chosen = Self::candidate(reading, label, model);
            for track in &reading.tracks {
                let sensor = reading.sensor;
                let raw = vec2(track.x, track.y);
                let mapped = model.map(sensor, raw);
                let index = cell(raw);
                if chosen.is_some_and(|chosen| chosen.id == track.id) {
                    let observation = Evidence {
                        sensor,
                        raw,
                        label: Some(label),
                        height: track.height_bounds(),
                        weight: if moving { 0.5 } else { 1.0 },
                    };
                    matches.push(observation);
                    hits.entry((sensor as usize, index, label.posture as usize)).or_default().push(observation);
                } else if mapped.distance(label.position) > 2.3
                    && room(mapped, self.origin).is_some_and(|other| other != occupied)
                {
                    let entry = empty.entry((sensor as usize, index)).or_insert((sensor, raw, reading.seen, 1));
                    if entry.2 != reading.seen {
                        entry.2 = reading.seen;
                        entry.3 += 1;
                    }
                }
            }
        }

        let mut points = Vec::new();
        for ((sensor, location, _), observations) in hits {
            empty.remove(&(sensor, location));
            // A whole stationary minute contributes at most one full weight at this spot.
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
            points.push(representative);
        }
        let empty_start = points.len();
        if matches.len() >= 3 {
            points.extend(
                empty.into_values().filter(|(_, _, _, count)| *count >= 2).map(|(sensor, raw, ..)| Evidence {
                    sensor,
                    raw,
                    label: None,
                    height: None,
                    weight: 0.0,
                }),
            );
        }
        let proposed = SessionData { points, delay };
        let validation = model.validate(&proposed, self.origin);
        let trial = model.with(proposed.clone());
        let samples: Vec<_> = matches
            .iter()
            .filter_map(|point| {
                Some([point.label?.position, model.map(point.sensor, point.raw), trial.map(point.sensor, point.raw)])
            })
            .collect();
        let median = |index: usize| {
            let mut errors: Vec<_> = samples.iter().map(|point| point[index].distance(point[0])).collect();
            errors.sort_by(f32::total_cmp);
            errors.get(errors.len() / 2).copied().unwrap_or_default()
        };
        let preview = Preview {
            matched: samples.len() as u16,
            empty: (proposed.points.len() - empty_start) as u16,
            before: median(1),
            after: median(2),
            validation,
            can_save: !proposed.points.is_empty() && validation.is_none_or(|[before, after]| after <= before + 0.12),
            empty_points: proposed.points[empty_start..]
                .iter()
                .take(48)
                .map(|point| model.map(point.sensor, point.raw))
                .collect(),
            points: samples.iter().step_by(samples.len().div_ceil(96).max(1)).copied().collect(),
        };
        (proposed, preview)
    }
}

#[derive(Default)]
pub(super) struct Session {
    running: Option<Run>,
    pending: Option<SessionData>,
    saved: Option<SessionData>,
}

impl Session {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.running.as_ref().map(|run| run.until)
    }

    pub(super) fn sample(&mut self, observations: &[Observation]) {
        if let Some(run) = &mut self.running {
            run.sample(observations);
        }
    }

    pub(super) async fn finish(&mut self, model: &watch::Sender<Model>) -> Option<Status> {
        let run = self.running.take()?;
        let current = model.borrow().clone();
        match spawn_blocking(move || run.review(&current)).await {
            Ok((pending, preview)) => {
                self.pending = preview.can_save.then_some(pending);
                Some(Status::Preview(preview))
            }
            Err(error) => {
                warn!(%error, "Could not review Lares presence calibration");
                Some(Status::Error("Could not review calibration".into()))
            }
        }
    }

    pub(super) async fn action(
        &mut self,
        action: Action,
        store: &Store,
        model: &watch::Sender<Model>,
    ) -> Option<Status> {
        match action {
            Action::Begin { seconds, label } => {
                let origin = RoomId::plan_origin();
                if self.running.is_some() || room(label.position, origin).is_none() {
                    return Some(Status::Error("Mark a position inside the floor plan first".into()));
                }
                let seconds = seconds.clamp(3, 180);
                let now = Instant::now();
                self.pending = None;
                self.running = Some(Run {
                    until: now + Duration::from_secs(u64::from(seconds)),
                    labels: vec![(now, label)],
                    observations: Vec::new(),
                    last: [None; 3],
                    origin,
                });
                Some(Status::Recording { seconds })
            }
            Action::Mark(label) => {
                let run = self.running.as_mut()?;
                let now = Instant::now();
                if now <= run.until && run.labels.len() < 4000 && room(label.position, run.origin).is_some() {
                    run.labels.push((now, label));
                }
                None
            }
            Action::Finish => self.finish(model).await,
            Action::Discard => {
                *self = Self::default();
                Some(Status::Idle)
            }
            Action::Save => {
                let session = self.pending.clone()?;
                let reviewed = session.clone();
                match store
                    .update(model, move |current| {
                        current
                            .validate(&session, RoomId::plan_origin())
                            .is_none_or(|[before, after]| after <= before + 0.12)
                            .then(|| current.with(session))
                    })
                    .await
                {
                    Ok(true) => {
                        self.saved = Some(reviewed);
                        self.pending = None;
                        Some(Status::Saved)
                    }
                    Ok(false) => Some(Status::Error("A newer calibration changed the validation result".into())),
                    Err(error) => {
                        warn!(%error, "Could not save Lares presence calibration");
                        Some(Status::Error("Could not save calibration".into()))
                    }
                }
            }
            Action::Undo => {
                let saved = self.saved.clone()?;
                match store
                    .update(model, move |mut current| {
                        if current.sessions.last() != Some(&saved) {
                            return None;
                        }
                        current.sessions.truncate(current.sessions.len() - 1);
                        Some(Model::new(current.sessions))
                    })
                    .await
                {
                    Ok(true) => {
                        self.saved = None;
                        Some(Status::Idle)
                    }
                    Ok(false) => Some(Status::Error("Another calibration was saved after this one".into())),
                    Err(error) => {
                        warn!(%error, "Could not undo Lares presence calibration");
                        Some(Status::Error("Could not undo calibration".into()))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn match_point(sensor: Sensor, raw: Vec2, label: Label, height: Option<Vec2>) -> Evidence {
        Evidence { sensor, raw, label: Some(label), height, weight: 1.0 }
    }

    #[test]
    fn mount_prior_refines_heading_and_stays_robust_to_bad_marks() {
        let sensor = Sensor::Kitchen;
        let mount = Model::default();
        assert!(mount.map(sensor, Vec2::ZERO).abs_diff_eq(sensor.mount().center(), 0.001));
        let ahead = mount.map(sensor, Vec2::Y) - mount.map(sensor, Vec2::ZERO);
        assert!(ahead.abs_diff_eq(sensor.mount().forward(), 0.001));

        let location = |raw| {
            let base = mount.map(sensor, raw) - sensor.mount().center();
            sensor.mount().center() + Vec2::from_angle(0.29).rotate(base) * 1.10 + vec2(0.46, -0.22)
        };
        let recording = |positions: &[Vec2]| SessionData {
            points: positions
                .iter()
                .map(|&raw| {
                    match_point(sensor, raw, Label { position: location(raw), posture: Posture::Standing }, None)
                })
                .collect(),
            ..SessionData::default()
        };
        let first = recording(&[vec2(-1.4, 0.6), vec2(1.1, 1.1), vec2(0.3, 2.9)]);
        let second = recording(&[vec2(-0.8, 0.4), vec2(1.4, 1.9), vec2(-0.1, 3.4)]);
        let prior = Model::new(vec![first, second]);
        let mut candidate = recording(&[vec2(-0.6, 1.1), vec2(1.2, 2.3), vec2(-0.8, 3.0)]);
        candidate.points.push(match_point(
            sensor,
            vec2(0.0, 2.1),
            Label { position: vec2(-1.0, 2.1), posture: Posture::Standing },
            None,
        ));
        let [before, after] = prior.validate(&candidate, RoomId::plan_origin()).unwrap();
        assert!(after <= before + 0.12, "{before} → {after}");
        let model = prior.with(candidate);
        let test = vec2(0.1, 2.65);
        assert!(
            model.map(sensor, test).distance(location(test)) < mount.map(sensor, test).distance(location(test)) * 0.35
        );
    }

    #[test]
    fn posture_uses_sensor_specific_labels_and_independent_sessions() {
        let raw = vec2(0.0, 1.0);
        let sensor = Sensor::Bedroom;
        let position = Model::default().map(sensor, raw);
        // Intentionally use the taller return for sitting. The classifier should learn the labels.
        let training = [(Posture::Standing, vec2(0.20, 0.55)), (Posture::Sitting, vec2(0.95, 1.42))];
        let session = |noise: f32| SessionData {
            points: training
                .map(|(posture, height)| {
                    match_point(sensor, raw, Label { position, posture }, Some(height + Vec2::splat(noise)))
                })
                .to_vec(),
            ..SessionData::default()
        };
        assert_eq!(Model::new(vec![session(0.0)]).posture(sensor, Some(training[0].1)), None);
        let model = Model::new(vec![session(0.0), session(0.025)]);
        for (posture, height) in training {
            assert_eq!(model.posture(sensor, Some(height)), Some(posture));
            assert_eq!(model.posture(Sensor::Kitchen, Some(height)), None);
        }
        assert_eq!(model.posture(sensor, Some(vec2(0.64, 0.99))), None);
    }

    #[test]
    fn recurring_empty_room_tracks_need_more_confirmation_until_labelled_occupied() {
        let sensor = Sensor::Lounge;
        let raw = vec2(0.0, 1.0);
        let empty = SessionData {
            points: vec![Evidence { sensor, raw, label: None, height: None, weight: 0.0 }],
            ..SessionData::default()
        };
        let model = Model::new(vec![empty.clone()]);
        assert!(!model.suspect(sensor, raw));
        let model = model.with(empty);
        assert!(model.suspect(sensor, raw));
        assert!(!model.suspect(Sensor::Kitchen, raw));
        let label = Label { position: model.map(sensor, raw), posture: Posture::Standing };
        let corrected =
            model.with(SessionData { points: vec![match_point(sensor, raw, label, None)], ..SessionData::default() });
        assert!(!corrected.suspect(sensor, raw));
    }

    #[test]
    fn learns_radar_delay_from_changes_in_walking_direction() {
        let start = Instant::now();
        let sensor = Sensor::Lounge;
        let mount = sensor.mount();
        let position = |seconds: f32| {
            mount.center()
                + mount.forward() * (1.6 + 0.75 * (seconds * 1.7).sin())
                + mount.forward().perp() * (0.70 * (seconds * 2.2).cos())
        };
        let labels = (0..=140)
            .map(|step| {
                let time = step as f32 * 0.1;
                let label = Label { position: position(time), posture: Posture::Standing };
                (start + Duration::from_secs_f32(time), label)
            })
            .collect();
        let observations = (2..=12)
            .map(|step| {
                let time = step as f32;
                let raw = position(time - 0.5) - mount.center();
                let track = RadarTrack {
                    id: 1,
                    x: raw.dot(mount.forward().perp()),
                    y: raw.dot(mount.forward()),
                    ..RadarTrack::default()
                };
                Observation { sensor, seen: start + Duration::from_secs_f32(time), tracks: vec![track] }
            })
            .collect();
        let run = Run {
            until: start + Duration::from_secs(14),
            labels,
            observations,
            last: [None; 3],
            origin: RoomId::plan_origin(),
        };
        assert!((run.lag(sensor, &Model::default()).unwrap() - 0.5).abs() <= 0.11);
        assert_eq!(run.lag(Sensor::Kitchen, &Model::default()), None);
    }

    #[tokio::test]
    async fn previews_persists_and_undoes_a_fresh_recording() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.postcard");
        let (store, model) = Store::open(Some(&path));
        let (model, active) = watch::channel(model);
        let sensor = Sensor::Kitchen;
        let raw = vec2(-1.43, 1.01);
        let position = active.borrow().map(sensor, raw) + vec2(0.15, 0.1);
        let label = Label { position, posture: Posture::Standing };
        let mut session = Session::default();
        assert!(matches!(
            session.action(Action::Begin { seconds: 5, label }, &store, &model).await,
            Some(Status::Recording { .. })
        ));
        let now = Instant::now();
        for step in 0..4 {
            let track =
                RadarTrack { id: 1, x: raw.x, y: raw.y, minz: Some(0.25), maxz: Some(1.5), ..RadarTrack::default() };
            session.sample(&[Observation { sensor, seen: now + Duration::from_secs(step), tracks: vec![track] }]);
        }
        let Some(Status::Preview(preview)) = session.finish(&model).await else { panic!("expected preview") };
        assert!(preview.can_save && preview.matched == 4 && preview.after < preview.before);
        assert!(active.borrow().sessions.is_empty());
        assert!(matches!(session.action(Action::Save, &store, &model).await, Some(Status::Saved)));
        assert_eq!(Store::open(Some(&path)).1.sessions.len(), 1);
        assert!(matches!(session.action(Action::Undo, &store, &model).await, Some(Status::Idle)));
        assert!(Store::open(Some(&path)).1.sessions.is_empty());
        assert!(active.borrow().sessions.is_empty());
    }
}
