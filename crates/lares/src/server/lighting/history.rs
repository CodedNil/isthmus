//! Attribute confirmed on/off transitions to the service call that caused them.
use crate::{
    protocol::{LIGHT_HISTORY_LIMIT, LightEvent, LightGroup, LightTrigger, Snapshot},
    server::home_assistant::event::{Reply, StateChange},
};
use jiff::Timestamp;
use serde_json::Value;
use std::time::Duration;
use tokio::time::Instant;

const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const HARDWARE_ECHO: Duration = Duration::from_secs(2);
const CONTEXT_LIFETIME: Duration = Duration::from_secs(30);

struct Intent {
    group: LightGroup,
    on: bool,
    at: Instant,
    request: Option<u64>,
    context: Option<String>,
    trigger: LightTrigger,
}

struct Transition {
    group: LightGroup,
    at: Instant,
    context: [Option<String>; 2],
    event: LightEvent,
}

#[derive(Default)]
pub(super) struct History {
    /// Indexed by `LightGroup`.
    pub(super) entries: [Vec<LightEvent>; LightGroup::ALL.len()],
    intents: Vec<Intent>,
    pending: Vec<Transition>,
}

impl History {
    pub(super) fn reconnect(&mut self) {
        self.intents.clear();
        self.pending.clear();
    }

    pub(super) fn command(&mut self, group: LightGroup, on: bool, id: u64, trigger: LightTrigger, at: Instant) {
        self.intents.push(Intent { group, on, at, request: Some(id), context: None, trigger });
    }

    pub(super) fn external(&mut self, group: LightGroup, on: bool, context: &Value, at: Instant) {
        let Some(id) = context["id"].as_str() else { return };
        let trigger = if context["user_id"].is_string() { LightTrigger::HomeAssistant } else { LightTrigger::Remote };
        self.intents.push(Intent { group, on, at, request: None, context: Some(id.to_owned()), trigger });
    }

    pub(super) fn result(&mut self, reply: Reply<'_>) {
        let Some(index) = self.intents.iter().position(|intent| intent.request == Some(reply.id)) else { return };
        if reply.success {
            let intent = &mut self.intents[index];
            intent.request = None;
            intent.context = reply.context().map(str::to_owned);
        } else {
            self.intents.remove(index);
        }
    }

    #[cfg(test)]
    fn observe(&mut self, group: LightGroup, event: &Value, at: Instant) {
        let mut event = event.clone();
        event["data"]["entity_id"] = group.entity().into();
        if let Some(change) = StateChange::from_event(&event) {
            self.record(group, change, at);
        }
    }

    pub(super) fn record(&mut self, group: LightGroup, change: StateChange<'_>, at: Instant) {
        let Some(on) = change.new.power().filter(|&on| change.old.power() == Some(!on)) else { return };
        let time = change.new.changed.or(change.fired).unwrap_or_else(Timestamp::now).as_second();
        let context = change.context;
        let trigger = if context["user_id"].is_string() { LightTrigger::HomeAssistant } else { LightTrigger::Unknown };
        let context = ["id", "parent_id"].map(|key| context[key].as_str().map(str::to_owned));
        self.pending.push(Transition { group, at, context, event: LightEvent { time, on, trigger } });
    }

    pub(super) fn publish(&mut self, state: &mut Snapshot, now: Instant) -> bool {
        let mut waiting = Vec::new();
        let mut changed = false;
        for transition in self.pending.drain(..) {
            let candidates = self.intents.iter().rev().filter(|intent| {
                intent.group == transition.group
                    && intent.on == transition.event.on
                    && transition.at.saturating_duration_since(intent.at) < CONTEXT_LIFETIME
            });
            // Keep the group in order while a service result can still identify an earlier transition.
            if waiting.iter().any(|earlier: &Transition| earlier.group == transition.group)
                || candidates.clone().any(|intent| {
                    intent.request.is_some()
                        && intent.at <= transition.at
                        && now.saturating_duration_since(intent.at) < ACK_TIMEOUT
                })
            {
                waiting.push(transition);
                continue;
            }
            let event = LightEvent { trigger: trigger(&candidates, &transition), ..transition.event };
            let entries = &mut self.entries[transition.group as usize];
            entries.insert(0, event);
            entries.truncate(LIGHT_HISTORY_LIMIT);
            changed = true;
        }
        self.pending = waiting;
        self.intents.retain(|intent| {
            let lifetime = if intent.request.is_some() { ACK_TIMEOUT } else { CONTEXT_LIFETIME };
            now.saturating_duration_since(intent.at) < lifetime
        });
        if changed {
            state.light_history.clone_from(&self.entries);
        }
        changed
    }
}

fn trigger<'intent>(
    candidates: &(impl Iterator<Item = &'intent Intent> + Clone),
    transition: &Transition,
) -> LightTrigger {
    let own = |intent: &Intent| matches!(intent.trigger, LightTrigger::Auto { .. } | LightTrigger::Lares);
    let context_matches = |intent: &Intent| {
        intent.context.as_ref().is_some_and(|id| transition.context.iter().flatten().any(|context| context == id))
    };
    if let Some(intent) = candidates.clone().find(|intent| own(intent) && context_matches(intent)) {
        return intent.trigger;
    }
    if let Some(intent) = candidates.clone().find(|intent| !own(intent) && context_matches(intent)) {
        return intent.trigger;
    }
    let recent = candidates.clone().filter(|intent| (intent.at..intent.at + HARDWARE_ECHO).contains(&transition.at));
    let mut local = recent.clone().filter(|intent| own(intent));
    // Some hardware creates a new context for the state report. Use the successful local call only
    // when its timing is unambiguous and there is no evidence of a different Home Assistant action.
    if transition.event.trigger == LightTrigger::Unknown
        && !recent.clone().any(|intent| {
            !own(intent)
                && !candidates
                    .clone()
                    .any(|local| own(local) && local.context.is_some() && local.context == intent.context)
        })
        && let Some(intent) = local.next()
        && intent.request.is_none()
        && local.next().is_none()
    {
        return intent.trigger;
    }
    transition.event.trigger
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::tracks::{Detection, Sensor};
    use glam::vec2;
    use serde_json::json;

    fn transition(on: bool, context: &Value) -> Value {
        let (old, new) = if on { ("off", "on") } else { ("on", "off") };
        json!({
            "context": context, "data": { "old_state": {"state":old}, "new_state": {
                "state":new, "last_changed":"2026-12-06T12:00:00Z",
            } }
        })
    }

    #[test]
    fn confirmed_switches_attribute_remote_and_auto_even_before_the_result() {
        let mut history = History::default();
        let mut snapshot = Snapshot::default();
        let now = Instant::now();
        let detection = Detection { sensor: Sensor::Lounge, position: vec2(1.5, 2.0) };
        let auto = LightTrigger::Auto { detection: Some(detection) };
        history.command(LightGroup::Hall, true, 6, auto, now);
        history.external(LightGroup::Hall, true, &json!({"id":"ours", "user_id":"lares"}), now);
        history.observe(LightGroup::Hall, &transition(true, &json!({"parent_id":"ours"})), now);
        assert!(!history.publish(&mut snapshot, now));
        history.result(Reply { id: 6, success: true, result: &json!({"context":{"id":"ours"}}) });
        assert!(history.publish(&mut snapshot, now));
        assert_eq!(snapshot.light_history[LightGroup::Hall as usize][0].trigger, auto);

        let remote = json!({"id":"external", "parent_id":"button"});
        history.external(LightGroup::Hall, false, &remote, now);
        assert!(!history.publish(&mut snapshot, now));
        history.observe(LightGroup::Hall, &transition(false, &remote), now);
        assert!(history.publish(&mut snapshot, now));
        assert_eq!(snapshot.light_history[LightGroup::Hall as usize][0].trigger, LightTrigger::Remote);
        assert_eq!(snapshot.light_history[LightGroup::Hall as usize][1].trigger, auto);

        // Brightness-only reports never add a switch.
        history.observe(
            LightGroup::Hall,
            &json!({"data":{
                "old_state":{"state":"on","attributes":{"brightness":50}},
                "new_state":{"state":"on","attributes":{"brightness":120}}
            }}),
            now,
        );
        assert!(!history.publish(&mut snapshot, now));
    }

    #[test]
    fn confirmed_history_stays_bounded_across_reconnects() {
        let mut history = History::default();
        let mut state = Snapshot::default();
        let now = Instant::now();
        for i in 0..=LIGHT_HISTORY_LIMIT {
            history.observe(LightGroup::Hall, &transition(i % 2 == 0, &Value::Null), now);
        }
        assert!(history.publish(&mut state, now));
        history.reconnect();
        let entries = &history.entries[LightGroup::Hall as usize];
        assert_eq!(entries.len(), LIGHT_HISTORY_LIMIT);
        assert!(entries[0].on && !entries[LIGHT_HISTORY_LIMIT - 1].on);
        assert!(entries.iter().all(|entry| entry.trigger == LightTrigger::Unknown));
    }
}
