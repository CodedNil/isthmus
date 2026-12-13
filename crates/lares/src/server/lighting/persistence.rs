//! Remember confirmed switch history and manual overrides between server runs.
use super::{MANUAL_ON, Manual, ZONES};
use crate::protocol::{LightEvent, LightGroup, decode, encode, socket::invalid};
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

const STATE_HEADER: &[u8] = b"LARES\x02";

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
    pub(super) fn open(path: PathBuf) -> Option<Self> {
        let state = match read_state(&path) {
            Ok(state) => state,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(error) => {
                warn!(%error, path = %path.display(), "Could not load Lares state. Persistence is disabled for this run");
                return None;
            }
        };
        let (sender, receiver) = watch::channel(state);
        tokio::spawn(write_changes(Arc::from(path), receiver));
        Some(Self { sender, started: Instant::now(), started_ms: Timestamp::now().as_millisecond() })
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

fn read_state(path: &Path) -> io::Result<Saved> {
    let bytes = fs::read(path)?;
    if let Some(payload) = bytes.strip_prefix(b"LARES\x01") {
        // V1 already kept all six histories, but only the first five overrides.
        let (history, old): ([Vec<LightEvent>; 6], [Option<Override>; 5]) = decode(payload)?;
        let mut overrides = [None; ZONES.len()];
        overrides[..old.len()].copy_from_slice(&old);
        return Ok(Saved { history, overrides });
    }
    let payload =
        bytes.strip_prefix(STATE_HEADER).ok_or_else(|| invalid("unrecognized Lares state format or version"))?;
    decode(payload)
}

async fn write_changes(path: Arc<Path>, mut receiver: watch::Receiver<Saved>) {
    while receiver.changed().await.is_ok() {
        loop {
            let state = encode(&*receiver.borrow_and_update());
            let target = Arc::clone(&path);
            let result = spawn_blocking(move || {
                let bytes = state?;
                let directory =
                    target.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                fs::create_dir_all(directory)?;
                let mut temp = NamedTempFile::new_in(directory)?;
                temp.write_all(STATE_HEADER)?;
                temp.write_all(&bytes)?;
                temp.as_file().sync_all()?;
                temp.persist(&*target).map_err(|error| error.error)?;
                fs::File::open(directory)?.sync_all()
            })
            .await;
            match result {
                Ok(Ok(())) => break,
                Ok(Err(error)) => warn!(%error, path = %path.display(), "Could not save Lares state"),
                Err(error) => {
                    warn!(%error, "Lares state writer stopped");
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
    use crate::{protocol::LightTrigger, server::STATE_FILE};
    use tempfile::tempdir;
    use tokio::time::timeout;

    #[test]
    fn migrates_five_overrides_without_losing_history() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(STATE_FILE);
        let mut history: [Vec<LightEvent>; 6] = Default::default();
        history[5].push(LightEvent { time: 10, on: true, trigger: LightTrigger::Lares });
        let payload = encode(&(&history, [Some(Override::Off); 5])).unwrap();
        fs::write(&path, [b"LARES\x01".as_slice(), &payload].concat()).unwrap();
        let saved = read_state(&path).unwrap();
        assert_eq!(saved.history, history);
        assert!(saved.overrides[..5].iter().all(|v| matches!(v, Some(Override::Off))));
        assert!(saved.overrides[5].is_none());
    }

    #[tokio::test]
    async fn saves_history_and_restores_unexpired_overrides() {
        let directory = tempdir().unwrap();
        let path = directory.path().join(STATE_FILE);
        let store = Store::open(path.clone()).unwrap();
        let event = LightEvent { time: Timestamp::now().as_second(), on: false, trigger: LightTrigger::Lares };
        let mut history: [Vec<LightEvent>; LightGroup::ALL.len()] = Default::default();
        history[LightGroup::Hall as usize].push(event);
        let hold = Manual::OnUntil(store.started + MANUAL_ON / 2);
        let mut manual = [Manual::Auto; ZONES.len()];
        manual[0] = Manual::Off;
        manual[1] = hold;
        store.record(&history, manual);

        timeout(Duration::from_secs(3), async {
            while !path.is_file() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(fs::read(&path).unwrap().starts_with(STATE_HEADER));
        let mut reopened = Store::open(path).unwrap();
        let saved = reopened.saved();
        assert_eq!(saved.history, history);
        assert!(matches!(reopened.manual(saved.overrides[0]), Manual::Off));
        let Manual::OnUntil(until) = reopened.manual(saved.overrides[1]) else { panic!("expected active hold") };
        assert!(until > reopened.started && until <= reopened.started + MANUAL_ON / 2);
        reopened.started_ms += MANUAL_ON.as_millis() as i64;
        assert!(matches!(reopened.manual(saved.overrides[1]), Manual::Auto));
    }
}
