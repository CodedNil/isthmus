//! Remember confirmed switch history and manual overrides between server runs.
use super::{MANUAL_ON, Manual, ZONES};
use crate::protocol::{LightEvent, LightGroup};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    sync::watch,
    task::spawn_blocking,
    time::{Instant, sleep},
};
use tracing::warn;

#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Saved {
    pub history: [Vec<LightEvent>; LightGroup::ALL.len()],
    pub overrides: [Option<Override>; ZONES.len()],
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum Override {
    Off,
    OnUntil(i64),
}

pub(super) struct Store {
    sender: watch::Sender<Saved>,
    started: Instant,
    started_ms: i64,
}

impl Store {
    pub(super) fn open(path: PathBuf) -> Self {
        let state = match fs::read(&path).and_then(|bytes| serde_json::from_slice(&bytes).map_err(io::Error::other)) {
            Ok(state) => state,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(error) => {
                warn!(%error, path = %path.display(), "Could not load Lares lighting state");
                Saved::default()
            }
        };
        let (sender, receiver) = watch::channel(state);
        tokio::spawn(write_changes(Arc::from(path), receiver));
        Self { sender, started: Instant::now(), started_ms: Timestamp::now().as_millisecond() }
    }

    pub(super) fn saved(&self) -> Saved {
        self.sender.borrow().clone()
    }

    pub(super) fn manual(&self, saved: Option<Override>) -> Manual {
        match saved {
            Some(Override::Off) => Manual::Off,
            Some(Override::OnUntil(end)) if end > self.started_ms => {
                let remaining = end.saturating_sub(self.started_ms) as u64;
                Manual::OnUntil(self.started + Duration::from_millis(remaining.min(MANUAL_ON.as_millis() as u64)))
            }
            _ => Manual::Auto,
        }
    }

    pub(super) fn record(&self, history: &[Vec<LightEvent>; LightGroup::ALL.len()], manual: [Manual; ZONES.len()]) {
        let overrides = manual.map(|manual| match manual {
            Manual::Off => Some(Override::Off),
            Manual::OnUntil(end) if end > self.started => {
                Some(Override::OnUntil(self.started_ms + end.duration_since(self.started).as_millis() as i64))
            }
            Manual::Auto | Manual::OnUntil(_) => None,
        });
        self.sender.send_if_modified(|saved| {
            if saved.history == *history && saved.overrides == overrides {
                return false;
            }
            saved.history.clone_from(history);
            saved.overrides = overrides;
            true
        });
    }
}

async fn write_changes(path: Arc<Path>, mut receiver: watch::Receiver<Saved>) {
    while receiver.changed().await.is_ok() {
        loop {
            let state = serde_json::to_vec(&*receiver.borrow_and_update());
            let target = Arc::clone(&path);
            let result = spawn_blocking(move || {
                let bytes = state?;
                let directory =
                    target.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                fs::create_dir_all(directory)?;
                let mut temp = NamedTempFile::new_in(directory)?;
                temp.write_all(&bytes)?;
                temp.as_file().sync_all()?;
                temp.persist(&*target).map_err(|error| error.error)?;
                fs::File::open(directory)?.sync_all()
            })
            .await;
            match result {
                Ok(Ok(())) => break,
                Ok(Err(error)) => warn!(%error, path = %path.display(), "Could not save Lares lighting state"),
                Err(error) => {
                    warn!(%error, "Lares lighting state writer stopped");
                    return;
                }
            }
            sleep(Duration::from_secs(5)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::LightTrigger;
    use tempfile::tempdir;
    use tokio::time::timeout;

    #[tokio::test]
    async fn saves_history_and_restores_unexpired_overrides() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("lighting.json");
        let store = Store::open(path.clone());
        let event = LightEvent { time: Timestamp::now().as_second(), on: false, trigger: LightTrigger::Lares };
        let mut history: [Vec<LightEvent>; LightGroup::ALL.len()] = Default::default();
        history[LightGroup::Hall as usize].push(event);
        let hold = Manual::OnUntil(store.started + MANUAL_ON / 2);
        store.record(&history, [Manual::Off, hold, Manual::Auto, Manual::Auto, Manual::Auto]);

        timeout(Duration::from_secs(3), async {
            while !path.is_file() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut reopened = Store::open(path);
        let saved = reopened.saved();
        assert_eq!(saved.history, history);
        assert!(matches!(reopened.manual(saved.overrides[0]), Manual::Off));
        let Manual::OnUntil(until) = reopened.manual(saved.overrides[1]) else { panic!("expected active hold") };
        assert!(until > reopened.started && until <= reopened.started + MANUAL_ON / 2);
        reopened.started_ms += MANUAL_ON.as_millis() as i64;
        assert!(matches!(reopened.manual(saved.overrides[1]), Manual::Auto));
    }
}
