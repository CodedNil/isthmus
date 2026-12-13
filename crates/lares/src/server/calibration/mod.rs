//! Labelled radar recordings, validation, and the active calibration.
use self::{
    fit::{Fit, active_start},
    recording::Run,
    replay::{Detectability, Report},
};
use super::radar::{Coverage, Observation, filter::Noise};
use crate::{
    floor_plan::RoomId,
    protocol::{
        calibration::{Action, Label, Posture, ReplayMetrics, Status},
        decode, encode,
        socket::invalid,
        tracks::Sensor,
    },
};
use glam::{Vec2, vec2};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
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
mod recording;
mod replay;

const FILE_HEADER: &[u8] = b"LARES-PRESENCE\x03";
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
    replay: Vec<Report>,
}

#[derive(Clone)]
pub(super) struct Model {
    sessions: Vec<Arc<SessionData>>,
    coverage: [Detectability; 3],
    origin: Vec2,
    fits: [Fit; 3],
    active_from: [usize; 3],
}

impl Default for Model {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Model {
    fn new(sessions: Vec<Arc<SessionData>>) -> Self {
        let active_from = Sensor::ALL.map(|sensor| active_start(sensor, &sessions));
        let fits = Sensor::ALL.map(|sensor| Fit::train(sensor, &sessions[active_from[sensor as usize]..]));
        let origin = RoomId::plan_origin();
        let coverage = Sensor::ALL.map(|sensor| {
            let slot = sensor as usize;
            Detectability::train(sensor, &fits[slot], &sessions[active_from[slot]..], origin)
        });
        Self { sessions, coverage, origin, fits, active_from }
    }

    fn with(&self, session: Arc<SessionData>) -> Self {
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

    pub(super) fn noise(&self, sensor: Sensor, raw: Vec2) -> Noise {
        self.fits[sensor as usize].noise(raw)
    }

    pub(super) fn delay(&self, sensor: Sensor) -> Duration {
        Duration::from_secs_f32(self.fits[sensor as usize].delay())
    }

    pub(super) fn detectability(&self, sensor: Sensor, position: Vec2, posture: Option<Posture>) -> Option<f32> {
        self.coverage[sensor as usize].at(position, posture, self.origin)
    }

    pub(super) fn clutter(&self, sensor: Sensor, raw: Vec2) -> f32 {
        let mut empty = 0;
        let mut occupied = 0;
        for session in &self.sessions[self.active_from[sensor as usize]..] {
            let mut nearby_empty = false;
            let occupied_here = session.points.iter().any(|point| {
                if point.sensor != sensor || point.raw.distance_squared(raw) > 0.55 * 0.55 {
                    return false;
                }
                nearby_empty |= point.label.is_none();
                point.label.is_some()
            });
            if occupied_here {
                occupied += 1;
            } else if nearby_empty {
                empty += 1;
            }
        }
        if empty >= 2 && empty > occupied * 2 { 1.5 } else { 0.0 }
    }

    fn validate(&self, proposed: &Arc<SessionData>) -> Option<[ReplayMetrics; 2]> {
        // Training and scoring never see the same recording. Old mount regimes
        // cannot score a proposed physical reorientation against the wrong geometry.
        let mut all = self.sessions.clone();
        all.push(Arc::clone(proposed));
        let active = Sensor::ALL.map(|sensor| active_start(sensor, &all));
        let mut touched = [false; 3];
        for report in &proposed.replay {
            touched[report.sensor as usize] = true;
        }
        let mut totals = [ReplayMetrics::default(); 2];
        let mut folds = 0;
        for (held, clip) in self
            .sessions
            .iter()
            .enumerate()
            .rev()
            .filter(|(index, clip)| {
                clip.replay.iter().any(|report| {
                    let sensor = report.sensor as usize;
                    touched[sensor] && *index >= active[sensor]
                })
            })
            .take(4)
        {
            let reports: Vec<_> =
                clip.replay.iter().filter(|report| held >= active[report.sensor as usize]).cloned().collect();
            let mut training: Vec<_> = self
                .sessions
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != held)
                .map(|(_, clip)| Arc::clone(clip))
                .collect();
            let baseline = Self::new(training.clone());
            training.push(Arc::clone(proposed));
            let trial = Self::new(training);
            let evaluated = [&baseline, &trial].map(|model| replay::run(&reports, model, None, self.origin).metrics);
            if evaluated[0].frames < 2 {
                continue;
            }
            for (total, part) in totals.iter_mut().zip(evaluated) {
                total.frames += part.frames;
                total.missed += part.missed;
                total.extra += part.extra;
                total.wrong_room += part.wrong_room;
                total.error += part.error * f32::from(part.frames - part.missed);
            }
            folds += 1;
        }
        (folds >= 2).then(|| {
            totals.map(|mut total| {
                total.error /= f32::from((total.frames - total.missed).max(1));
                total
            })
        })
    }
}

pub(super) struct Store {
    path: Option<PathBuf>,
    model: Mutex<Model>,
}

impl Store {
    pub(super) fn open(state_path: Option<&Path>) -> (Self, Model) {
        let path = state_path.map(|path| path.with_file_name("presence-recordings.postcard"));
        let model = path.as_ref().map_or_else(Model::default, |path| {
            match fs::read(path).and_then(|bytes| {
                let payload =
                    bytes.strip_prefix(FILE_HEADER).ok_or_else(|| invalid("unsupported calibration format"))?;
                decode::<Vec<SessionData>>(payload)
            }) {
                Ok(sessions) => Model::new(sessions.into_iter().map(Arc::new).collect()),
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
                let bytes = encode(&next.sessions.iter().map(Arc::as_ref).collect::<Vec<_>>())?;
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

fn acceptable(validation: Option<[ReplayMetrics; 2]>) -> bool {
    validation.is_none_or(|[before, after]| {
        let cost = |metrics: ReplayMetrics| {
            let bad =
                f32::from(metrics.missed) * 1.25 + f32::from(metrics.wrong_room) * 0.8 + f32::from(metrics.extra) * 0.3;
            (bad + metrics.error * f32::from(metrics.frames - metrics.missed)) / f32::from(metrics.frames.max(1))
        };
        cost(after) <= cost(before) + 0.12
    })
}

#[derive(Default)]
pub(super) struct Session {
    running: Option<Run>,
    pending: Option<Arc<SessionData>>,
    saved: Option<Arc<SessionData>>,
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

    pub(super) fn sample_empty(&mut self, coverage: [Coverage; 3], now: Instant) {
        if let Some(run) = &mut self.running {
            run.sample_empty(coverage, now);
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
                let reviewed = Arc::clone(&session);
                match store
                    .update(model, move |current| acceptable(current.validate(&session)).then(|| current.with(session)))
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
                        if current.sessions.last().is_none_or(|last| !Arc::ptr_eq(last, &saved)) {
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
    use crate::{protocol::tracks::RadarTrack, server::radar::ReportState};

    fn model_from<const N: usize>(sessions: [SessionData; N]) -> Model {
        Model::new(sessions.into_iter().map(Arc::new).collect())
    }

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
        let prior = model_from([first, second]);
        let mut candidate = recording(&[vec2(-0.6, 1.1), vec2(1.2, 2.3), vec2(-0.8, 3.0)]);
        candidate.points.push(match_point(
            sensor,
            vec2(0.0, 2.1),
            Label { position: vec2(-1.0, 2.1), posture: Posture::Standing },
            None,
        ));
        let model = prior.with(Arc::new(candidate));
        let test = vec2(0.1, 2.65);
        assert!(
            model.map(sensor, test).distance(location(test)) < mount.map(sensor, test).distance(location(test)) * 0.35
        );
    }

    #[test]
    fn independent_new_landmarks_can_replace_a_rotated_mount() {
        let sensor = Sensor::Bedroom;
        let authored = Model::default();
        let mount = sensor.mount().center();
        let landmarks = [vec2(-1.4, 0.7), vec2(1.25, 0.6), vec2(-0.9, 2.6), vec2(1.1, 2.55), vec2(0.1, 1.45)];
        let recording = |angle, raw_points: &[Vec2]| SessionData {
            points: raw_points
                .iter()
                .map(|&raw| {
                    let mapped = authored.map(sensor, raw);
                    let position = mount + Vec2::from_angle(angle).rotate(mapped - mount);
                    match_point(sensor, raw, Label { position, posture: Posture::Standing }, None)
                })
                .collect(),
            ..SessionData::default()
        };
        let old = model_from([recording(0.0, &landmarks), recording(0.0, &landmarks)]);
        let bad = old.with(Arc::new(recording(1.35, &landmarks[..1])));
        assert_eq!(bad.active_from[sensor as usize], 0);
        let moved = old.with(Arc::new(recording(1.35, &landmarks)));
        assert_eq!(moved.active_from[sensor as usize], 2);
        assert_eq!(moved.active_from[Sensor::Lounge as usize], 0);
        assert_eq!(moved.sessions.len(), 3);
        let unseen = vec2(-0.75, 1.8);
        let expected = mount + Vec2::from_angle(1.35).rotate(authored.map(sensor, unseen) - mount);
        assert!(moved.map(sensor, unseen).distance(expected) < 0.20);
        let mut settled = moved;
        for _ in 0..6 {
            settled = settled.with(Arc::new(recording(1.35, &landmarks)));
        }
        assert_eq!(settled.active_from[sensor as usize], 2);
    }

    #[test]
    fn learns_stationary_measurement_noise_beyond_the_labelled_spot() {
        let sensor = Sensor::Lounge;
        let raw = vec2(0.0, 1.0);
        let baseline = Model::default();
        let label = Label { position: baseline.map(sensor, raw), posture: Posture::Sitting };
        let recording = SessionData {
            points: [-0.04, -0.02, 0.0, 0.02, 0.04]
                .into_iter()
                .map(|jitter| match_point(sensor, raw + Vec2::X * jitter, label, None))
                .collect(),
            ..SessionData::default()
        };
        let learned = model_from([recording.clone(), recording]);
        let forward = sensor.mount().forward();
        let distant = raw * 4.0;
        assert!(learned.noise(sensor, distant).along(forward) < baseline.noise(sensor, distant).along(forward) - 0.05);
        assert!(
            learned.noise(sensor, distant).along(forward.perp()) > learned.noise(sensor, raw).along(forward.perp())
        );
        let kitchen = |model: &Model| model.noise(Sensor::Kitchen, distant).along(forward);
        assert_eq!(kitchen(&learned), kitchen(&baseline));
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
        assert_eq!(model_from([session(0.0)]).posture(sensor, Some(training[0].1)), None);
        let model = model_from([session(0.0), session(0.025)]);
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
        let model = model_from([empty.clone()]);
        assert_eq!(model.clutter(sensor, raw), 0.0);
        let model = model.with(Arc::new(empty));
        assert!(model.clutter(sensor, raw) > 0.0);
        assert!(model.clutter(sensor, raw - vec2(0.15, 0.26)) > 0.0);
        assert_eq!(model.clutter(sensor, raw - vec2(0.5, 0.5)), 0.0);
        assert_eq!(model.clutter(Sensor::Kitchen, raw), 0.0);
        let label = Label { position: model.map(sensor, raw), posture: Posture::Standing };
        let corrected = model.with(Arc::new(SessionData {
            points: vec![match_point(sensor, raw, label, None)],
            ..SessionData::default()
        }));
        assert_eq!(corrected.clutter(sensor, raw), 0.0);
    }

    #[test]
    fn coverage_learns_misses_by_posture_and_replay_keeps_outages_unknown() {
        use crate::server::radar::tracker::Tracker;
        let sensor = Sensor::Kitchen;
        let raw = vec2(-1.43, 1.01);
        let position = Model::default().map(sensor, raw);
        let origin = RoomId::plan_origin();
        let hit = RadarTrack { id: 1, x: raw.x, y: raw.y, ..RadarTrack::default() };
        let report = |index: u32, posture, tracks, state| Report {
            elapsed_ms: index * 1000,
            delay_ms: 0,
            sensor,
            state,
            label: Label { position, posture },
            tracks,
        };
        let clip = SessionData {
            replay: (0..6)
                .map(|index| {
                    if index < 3 {
                        report(index, Posture::Standing, vec![hit.clone()], ReportState::Complete)
                    } else {
                        report(index, Posture::Sitting, Vec::new(), ReportState::Complete)
                    }
                })
                .collect(),
            ..SessionData::default()
        };
        let single = model_from([clip.clone()]);
        assert_eq!(single.detectability(sensor, position, Some(Posture::Sitting)), None);
        let model = model_from([clip.clone(), clip.clone()]);
        assert!(model.detectability(sensor, position, Some(Posture::Sitting)).unwrap() < 0.40);
        assert!(model.detectability(sensor, position, Some(Posture::Standing)).unwrap() > 0.60);
        assert_eq!(model.detectability(Sensor::Lounge, position, None), None);
        let mut tracker = Tracker::new(origin);
        let start = Instant::now();
        let observe = |seconds, tracks, state| Observation {
            sensor,
            seen: start + Duration::from_secs(seconds),
            tracks,
            state,
            delay: Duration::ZERO,
        };
        for index in 0..2 {
            tracker.report(&observe(index, vec![hit.clone()], ReportState::Complete), &model);
        }
        let empty = observe(2, Vec::new(), ReportState::Complete);
        tracker.report(&empty, &model);
        let frame = tracker.frame(empty.seen, &model);
        assert_eq!(frame.seen, []);
        // With no posture estimate, the opposite posture's findings keep this neutral.
        assert_eq!(frame.held, []);
        let outage = observe(3, Vec::new(), ReportState::Offline);
        tracker.report(&outage, &model);
        assert_eq!(tracker.frame(outage.seen, &model).held, []);
        let scores = model.validate(&Arc::new(clip)).unwrap();
        assert_eq!(scores[0].frames, scores[1].frames);
        assert_eq!(scores[0].missed, 6);
        assert!(acceptable(Some(scores)));

        let blind = SessionData {
            replay: (0..3).map(|index| report(index, Posture::Sitting, Vec::new(), ReportState::Complete)).collect(),
            ..SessionData::default()
        };
        let model = model_from([blind.clone(), blind]);
        let mut tracker = Tracker::new(origin);
        for index in 0..2 {
            tracker.report(&observe(index, vec![hit.clone()], ReportState::Complete), &model);
        }
        assert_eq!(tracker.frame(start + Duration::from_secs(1), &model).seen.len(), 1);
        tracker.report(&empty, &model);
        let frame = tracker.frame(empty.seen, &model);
        assert_eq!(frame.seen, []);
        assert_eq!(frame.held.len(), 1);
        tracker.report(&outage, &model);
        assert_eq!(tracker.frame(outage.seen, &model).held, []);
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
                Observation {
                    sensor,
                    seen: start + Duration::from_secs_f32(time),
                    tracks: vec![track],
                    state: ReportState::Complete,
                    delay: Duration::ZERO,
                }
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
            session.sample(&[Observation {
                sensor,
                seen: now + Duration::from_secs(step),
                tracks: vec![track],
                state: ReportState::Complete,
                delay: Duration::ZERO,
            }]);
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
