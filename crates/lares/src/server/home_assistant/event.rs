//! Decode Home Assistant messages once for telemetry, lighting, and history, and encode the calls sent back.
use jiff::Timestamp;
use serde_json::{Value, json};

/// Subscription IDs, numbered in the order the bridge subscribes after authenticating.
pub(in crate::server) const STATE_EVENTS: u64 = 1;
pub(in crate::server) const SERVICE_EVENTS: u64 = 3;

/// One message from Home Assistant, decoded once for every consumer.
#[derive(Clone, Copy)]
pub(in crate::server) enum Message<'message> {
    State(StateChange<'message>),
    Service(ServiceCall<'message>),
    Reply(Reply<'message>),
    Other,
}

impl<'message> Message<'message> {
    pub fn read(message: &'message Value) -> Self {
        let event = &message["event"];
        match (message["type"].as_str(), message["id"].as_u64()) {
            (Some("event"), Some(STATE_EVENTS)) => StateChange::from_event(event).map_or(Self::Other, Self::State),
            (Some("event"), Some(SERVICE_EVENTS)) => ServiceCall::from_event(event).map_or(Self::Other, Self::Service),
            (Some("result"), Some(id)) => {
                Self::Reply(Reply { id, success: message["success"] == true, result: &message["result"] })
            }
            _ => Self::Other,
        }
    }

    pub const fn state(self) -> Option<StateChange<'message>> {
        if let Self::State(change) = self { Some(change) } else { None }
    }
}

/// The answer to one of our requests.
#[derive(Clone, Copy)]
pub(in crate::server) struct Reply<'message> {
    pub id: u64,
    pub success: bool,
    pub result: &'message Value,
}

impl<'message> Reply<'message> {
    /// The context Home Assistant gave the call, which the state changes it causes then carry.
    pub fn context(self) -> Option<&'message str> {
        self.result["context"]["id"].as_str()
    }
}

/// A service call made by anyone, as reported by the `call_service` subscription.
#[derive(Clone, Copy)]
pub(in crate::server) struct ServiceCall<'event> {
    pub domain: &'event str,
    pub service: &'event str,
    pub data: &'event Value,
    pub context: &'event Value,
}

impl<'event> ServiceCall<'event> {
    fn from_event(event: &'event Value) -> Option<Self> {
        let data = &event["data"];
        Some(Self {
            domain: data["domain"].as_str()?,
            service: data["service"].as_str()?,
            data: &data["service_data"],
            context: &event["context"],
        })
    }

    pub fn entities(self) -> impl Iterator<Item = &'event str> {
        let target = &self.data["entity_id"];
        let listed = target.as_array().into_iter().flatten().filter_map(Value::as_str);
        target.as_str().into_iter().chain(listed)
    }
}

/// A service call that Lares makes. The bridge numbers it when it is sent.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::server) struct Call {
    pub domain: &'static str,
    pub service: &'static str,
    /// One entity ID, or a list of them.
    pub target: Value,
    pub data: Value,
}

impl Call {
    pub fn new(domain: &'static str, target: impl Into<Value>, service: &'static str, data: Option<Value>) -> Self {
        Self { domain, service, target: target.into(), data: data.unwrap_or(Value::Null) }
    }

    pub fn request(&self, id: u64) -> Value {
        let mut request = json!({
            "id": id, "type": "call_service", "domain": self.domain, "service": self.service,
            "target": {"entity_id": self.target},
        });
        if !self.data.is_null() {
            request["service_data"] = self.data.clone();
        }
        request
    }
}

#[derive(Clone, Copy)]
pub(in crate::server) struct EntityState<'event> {
    pub value: Option<&'event str>,
    pub attributes: &'event Value,
    pub changed: Option<Timestamp>,
    pub reported: Option<Timestamp>,
    pub exists: bool,
}

impl<'event> EntityState<'event> {
    pub fn read(state: &'event Value) -> Self {
        let value =
            state["state"].as_str().map(str::trim).filter(|value| !matches!(*value, "" | "unknown" | "unavailable"));
        Self {
            value,
            attributes: &state["attributes"],
            changed: stamp(&state["last_changed"]),
            reported: stamp(&state["last_reported"]).or_else(|| stamp(&state["last_updated"])),
            exists: !state.is_null(),
        }
    }

    pub fn number(self) -> Option<f32> {
        self.value?.parse().ok().filter(|value: &f32| value.is_finite())
    }

    pub fn power(self) -> Option<bool> {
        match self.value {
            Some("on") => Some(true),
            Some("off") => Some(false),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::server) struct StateChange<'event> {
    pub entity: &'event str,
    pub old: EntityState<'event>,
    pub new: EntityState<'event>,
    pub context: &'event Value,
    pub fired: Option<Timestamp>,
}

impl<'event> StateChange<'event> {
    pub fn from_event(event: &'event Value) -> Option<Self> {
        let data = &event["data"];
        let new = &data["new_state"];
        Some(Self {
            entity: data["entity_id"].as_str()?,
            old: EntityState::read(&data["old_state"]),
            new: EntityState::read(new),
            context: event.get("context").unwrap_or_else(|| &new["context"]),
            fired: stamp(&event["time_fired"]),
        })
    }
}

pub fn stamp(value: &Value) -> Option<Timestamp> {
    value.as_str()?.parse().ok()
}
