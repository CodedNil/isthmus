//! Labelled radar recordings, validation, and the active calibration.
use self::recording::{Recording, Run};
use super::radar::{Coverage, Observation};
use crate::{
    floor_plan::RoomId,
    protocol::calibration::{Action, Marks, Preview, ReportCounts, Status},
};
use glam::{Vec2, vec2};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write as _},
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

pub(super) mod neural;
mod recording;
mod replay;

const JOURNAL: &str = "presence-calibration.json";
const RECORDING_LIMIT: Duration = Duration::from_secs(180);

pub(super) fn replay_journal(state: &Path) -> io::Result<()> {
    let (_, model) = Store::open(Some(state))?;
    let snapshot = neural::fit(&model).ok_or_else(|| io::Error::other("Replay needs usable calibration recordings"))?;
    let validation = snapshot
        .validation()
        .ok_or_else(|| io::Error::other("Lighting replay needs usable training and held-out recordings"))?;
    let clips:Vec<_>=model.recordings.iter().enumerate().filter_map(|(i,clip)|{
        let (scores,motion)=replay::diagnostics(clip,&snapshot)?;
        Some(serde_json::json!({"clip":i,"held_out":snapshot.held_out.iter().any(|c|Arc::ptr_eq(c,clip)),"quality":scores,"motion":motion}))
    }).collect();
    let report = serde_json::json!({
        "clips":clips,
        "recordings": validation.recordings,
        "position_error_m": validation.position_error,
        "lighting": validation.lighting,
    });
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &report)?;
    writeln!(output)
}

fn room(point: Vec2, origin: Vec2) -> Option<RoomId> {
    RoomId::at(origin + point * vec2(1.0, -1.0))
}

#[derive(Clone, Default)]
pub(super) struct Model {
    recordings: Vec<Arc<Recording>>,
    revision: u64,
}

pub(super) struct Store {
    path: Option<PathBuf>,
    journal: Arc<Mutex<Vec<Arc<Recording>>>>,
}

impl Store {
    pub(super) fn open(state_path: Option<&Path>) -> io::Result<(Self, Model)> {
        let path = state_path.map(|path| path.with_file_name(JOURNAL));
        let mut journal = Vec::new();
        if let Some(path) = &path {
            match File::open(path) {
                Ok(file) => {
                    let recordings: Vec<Recording> = serde_json::from_reader(BufReader::new(file))?;
                    journal.extend(recordings.into_iter().map(Arc::new));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let model = Model { recordings: journal.clone(), revision: 0 };
        Ok((Self { path, journal: Arc::new(Mutex::new(journal)) }, model))
    }

    async fn update<T: Send + 'static>(
        &self,
        model_feed: &watch::Sender<Model>,
        edit: impl FnOnce(Model, &mut Vec<Arc<Recording>>) -> Option<(Model, T)> + Send + 'static,
    ) -> io::Result<Option<T>> {
        let path = self.path.clone();
        let model_feed = model_feed.clone();
        let mut journal = Arc::clone(&self.journal).lock_owned().await;
        spawn_blocking(move || {
            let mut staged = journal.clone();
            let current = model_feed.borrow().clone();
            let Some((next, result)) = edit(current, &mut staged) else { return Ok::<_, io::Error>(None) };
            if let Some(path) = path {
                let directory =
                    path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                fs::create_dir_all(directory)?;
                let mut file = NamedTempFile::new_in(directory)?;
                {
                    let mut writer = BufWriter::new(&mut file);
                    serde_json::to_writer(&mut writer, &staged.iter().map(Arc::as_ref).collect::<Vec<_>>())?;
                    writer.write_all(b"\n")?;
                    writer.flush()?;
                }
                file.as_file().sync_all()?;
                file.persist(&path).map_err(|error| error.error)?;
                File::open(directory)?.sync_all()?;
            }
            *journal = staged;
            drop(model_feed.send_replace(next));
            drop(journal);
            Ok(Some(result))
        })
        .await
        .map_err(io::Error::other)?
    }
}

#[derive(Default)]
pub(super) struct Session {
    running: Option<Run>,
    pending: Option<Arc<Recording>>,
    saved: Option<Arc<Recording>>,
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

    pub(super) async fn finish(&mut self, predictor: Option<Arc<neural::Snapshot>>) -> Option<Status> {
        let run = self.running.take()?;
        match spawn_blocking(move || {
            let marks = run
                .labels
                .iter()
                .step_by(run.labels.len().div_ceil(36).max(1))
                .flat_map(|(_, marks)| marks.iter().flatten().map(|person| person.label.position))
                .collect();
            let usable = run.has_reports();
            let mut reports = ReportCounts::default();
            for report in &run.observations {
                if report.state != super::radar::ReportState::Complete {
                    continue;
                }
                let people = run.marks_at(report.seen - report.delay).into_iter().flatten().count();
                match (people, report.tracks.len()) {
                    (_, 0) => reports.empty += 1,
                    (1, 1) => reports.solo += 1,
                    (0, _) => {}
                    (..) => reports.ambiguous += 1,
                }
            }
            let recording = Arc::new(run.finish());
            let neural = predictor.map(|snapshot| snapshot.preview(&recording));
            (recording, Preview { marks, usable, neural, reports })
        })
        .await
        {
            Ok((recording, preview)) => {
                self.pending = preview.usable.then_some(recording);
                Some(Status::Preview(preview))
            }
            Err(error) => {
                warn!(%error, "Could not review Lares presence calibration");
                Some(Status::Error("Could not review calibration".into()))
            }
        }
    }

    fn valid_marks(marks: &Marks, origin: Vec2) -> bool {
        marks.iter().flatten().all(|person| {
            person.label.position.is_finite()
                && room(person.label.position, origin).is_some()
                && person.facing.is_none_or(Vec2::is_normalized)
        })
    }

    pub(super) async fn action(
        &mut self,
        action: Action,
        store: &Store,
        model: &watch::Sender<Model>,
        predictor: Option<Arc<neural::Snapshot>>,
    ) -> Option<Status> {
        match action {
            Action::Begin(marks) => {
                let origin = RoomId::plan_origin();
                if self.running.is_some() || !Self::valid_marks(&marks, origin) {
                    return Some(Status::Error("Mark a position inside the floor plan first".into()));
                }
                let now = Instant::now();
                self.pending = None;
                self.running = Some(Run {
                    until: now + RECORDING_LIMIT,
                    labels: vec![(now, marks)],
                    observations: Vec::new(),
                    last: [None; 3],
                    origin,
                });
                Some(Status::Recording)
            }
            Action::Mark(marks) => {
                let run = self.running.as_mut()?;
                let now = Instant::now();
                if now <= run.until && run.labels.len() < 4000 && Self::valid_marks(&marks, run.origin) {
                    run.labels.push((now, marks));
                }
                None
            }
            Action::Finish => self.finish(predictor).await,
            Action::Discard => {
                *self = Self::default();
                Some(Status::Idle)
            }
            Action::Save => {
                let recording = self.pending.take()?;
                match store
                    .update(model, move |current, journal| {
                        journal.push(Arc::clone(&recording));
                        Some((Model { recordings: journal.clone(), revision: current.revision + 1 }, recording))
                    })
                    .await
                {
                    Ok(Some(reviewed)) => {
                        self.saved = Some(reviewed);
                        self.pending = None;
                        Some(Status::Saved)
                    }
                    Ok(None) => None,
                    Err(error) => {
                        warn!(%error, "Could not save Lares presence calibration");
                        Some(Status::Error("Could not save calibration".into()))
                    }
                }
            }
            Action::Undo => {
                let saved = self.saved.clone()?;
                match store
                    .update(model, move |current, journal| {
                        if journal.last().is_none_or(|last| !Arc::ptr_eq(last, &saved)) {
                            return None;
                        }
                        journal.pop();
                        let next = Model { recordings: journal.clone(), revision: current.revision + 1 };
                        Some((next, ()))
                    })
                    .await
                {
                    Ok(Some(())) => {
                        self.saved = None;
                        Some(Status::Idle)
                    }
                    Ok(None) => Some(Status::Error("Another calibration was saved after this one".into())),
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
    use crate::{
        protocol::{
            calibration::{Label, Person, Posture},
            tracks::{RadarTrack, Sensor},
        },
        server::radar::{ReportState, test_event},
    };
    use std::slice;

    fn marks(label: Label) -> Marks {
        [Some(Person { label, facing: None }), None, None, None]
    }

    #[test]
    fn occupied_calibration_requires_repeated_detections_but_empty_labels_are_valid() {
        let start = Instant::now();
        let label = Label { position: Vec2::ZERO, posture: Posture::Sitting };
        let mut run = Run {
            until: start + Duration::from_secs(5),
            labels: vec![(start, marks(label))],
            observations: (0..3)
                .map(|i| Observation {
                    sensor: Sensor::Kitchen,
                    seen: start + Duration::from_secs(i),
                    tracks: Vec::new(),
                    delay: Duration::ZERO,
                    state: ReportState::Complete,
                    event: None,
                })
                .collect(),
            last: [None; 3],
            origin: RoomId::plan_origin(),
        };
        assert!(!run.has_reports());
        run.labels[0].1 = Marks::default();
        assert!(run.has_reports());
        run.labels[0].1 = marks(label);
        run.observations[0].tracks.push(RadarTrack::default());
        assert!(!run.has_reports());
        for r in &mut run.observations[1..] {
            r.tracks.push(RadarTrack::default());
        }
        assert!(run.has_reports());
        run.observations[1].state = ReportState::Partial;
        assert!(!run.has_reports());
    }

    #[tokio::test]
    async fn previews_persists_and_undoes_a_fresh_recording() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.postcard");
        fs::write(&path, b"lighting state").unwrap();
        let archived = serde_json::json!({ "duration_ms": 0, "marks": [], "observations": [] });
        let archive_count = 65;
        let journal_path = dir.path().join(JOURNAL);
        fs::write(&journal_path, serde_json::to_vec(&vec![archived; archive_count]).unwrap()).unwrap();
        let (store, model) = Store::open(Some(&path)).unwrap();
        let (model, active) = watch::channel(model);
        let sensor = Sensor::Kitchen;
        let raw = vec2(-1.43, 1.01);
        let position = vec2(-4.1, -0.5);
        let label = Label { position, posture: Posture::Standing };
        let mut session = Session::default();
        assert!(matches!(
            session.action(Action::Begin(marks(label)), &store, &model, None).await,
            Some(Status::Recording)
        ));
        let now = Instant::now();
        for step in 0..4 {
            let track =
                RadarTrack { id: 1, x: raw.x, y: raw.y, minz: Some(0.25), maxz: Some(1.5), ..RadarTrack::default() };
            let mut event = test_event(slice::from_ref(&track));
            Arc::make_mut(&mut event)["object"][0]["unparsed_field"] = serde_json::json!([1, 2, 3]);
            session.sample(&[Observation {
                sensor,
                seen: now + Duration::from_secs(step),
                tracks: vec![track],
                state: ReportState::Complete,
                event: Some(event),
                delay: Duration::ZERO,
            }]);
        }
        let Some(Status::Preview(preview)) = session.finish(None).await else { panic!("expected preview") };
        assert!(preview.usable);
        assert_eq!(active.borrow().recordings.len(), archive_count);
        assert!(matches!(session.action(Action::Save, &store, &model, None).await, Some(Status::Saved)));
        let saved: Vec<serde_json::Value> = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        assert_eq!(saved.len(), archive_count + 1);
        assert_eq!(
            saved[archive_count]["observations"][0]["event"]["object"][0]["unparsed_field"],
            serde_json::json!([1, 2, 3])
        );
        assert_eq!(fs::read(&path).unwrap(), b"lighting state");
        assert_eq!(Store::open(Some(&path)).unwrap().1.recordings.len(), archive_count + 1);
        assert!(matches!(session.action(Action::Undo, &store, &model, None).await, Some(Status::Idle)));
        let remaining: Vec<Recording> = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        assert_eq!(remaining.len(), archive_count);
        assert_eq!(active.borrow().recordings.len(), archive_count);
    }
}
