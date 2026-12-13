//! Labels and review results exchanged by the presence calibration panel.
use glam::Vec2;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Posture {
    #[default]
    Standing,
    Sitting,
    Lying,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Label {
    pub position: Vec2,
    pub posture: Posture,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub enum Action {
    Begin { seconds: u16, label: Label },
    Mark(Label),
    Finish,
    Save,
    Undo,
    Discard,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Status {
    Idle,
    Recording { seconds: u16 },
    Preview(Preview),
    Saved,
    Error(String),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Preview {
    pub points: Vec<[Vec2; 3]>,
    pub empty_points: Vec<Vec2>,
    pub matched: u16,
    pub missed: u16,
    pub empty: u16,
    pub before: f32,
    pub after: f32,
    pub validation: Option<[ReplayMetrics; 2]>,
    pub can_save: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct ReplayMetrics {
    pub frames: u16,
    pub missed: u16,
    pub extra: u16,
    pub wrong_room: u16,
    pub error: f32,
}
