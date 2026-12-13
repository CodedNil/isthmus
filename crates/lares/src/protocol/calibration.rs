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

pub const PEOPLE: usize = 4;
pub type Marks = [Option<Person>; PEOPLE];

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Person {
    pub label: Label,
    /// A unit vector in centred floor-plan coordinates. For a lying person it points toward the feet.
    pub facing: Option<Vec2>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub enum Action {
    Begin(Marks),
    Mark(Marks),
    Finish,
    Save,
    Undo,
    Discard,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Status {
    Idle,
    Recording,
    Preview(Preview),
    Saved,
    Error(String),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NeuralFrame {
    pub tracks: Vec<NeuralTrack>,
    pub validation: Option<NeuralValidation>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NeuralTrack {
    pub position: Vec2,
    pub uncertainty: f32,
    pub presence: Option<f32>,
    pub posture: [Option<f32>; 3],
    pub facing: Option<Vec2>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct NeuralValidation {
    pub recordings: u8,
    pub position_error: Option<f32>,
    pub missed_rate: Option<f32>,
    pub false_positive_rate: Option<f32>,
    pub posture_accuracy: Option<f32>,
    pub facing_error_degrees: Option<f32>,
    pub lighting: LightingReplay,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct LightingReplay {
    pub arrivals: u32,
    pub missed: u32,
    pub false_ons: u32,
    pub median_delay_ms: Option<i32>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Readiness {
    pub solo_clips: [u8; 3],
    pub ready: [bool; 3],
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct ReportCounts {
    pub solo: u16,
    pub empty: u16,
    pub ambiguous: u16,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Preview {
    pub marks: Vec<Vec2>,
    pub usable: bool,
    pub neural: Option<NeuralFrame>,
    pub reports: ReportCounts,
}
