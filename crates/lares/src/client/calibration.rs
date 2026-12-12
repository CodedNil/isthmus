//! A single floor-plan recording workflow.
use crate::{
    protocol::{
        Command,
        calibration::{Action, Label, Posture, Status},
    },
    render::{
        Frame,
        geometry::camera::Perspective,
        overlay::{draw_text, fit_line, history, presence::calibration_mark},
        scene::Scene,
    },
};
use isthmus_2d::prelude::*;
use std::time::{Duration, Instant};

const LENGTHS: [u16; 7] = [5, 10, 20, 30, 60, 120, 180];
const POSTURES: [(Posture, &str); 3] =
    [(Posture::Standing, "Standing"), (Posture::Sitting, "Sitting"), (Posture::Lying, "Lying")];
const MARGIN: f32 = 8.0;
const INK: Vec4 = vec4(0.93, 0.98, 0.96, 1.0);
const MARK: Vec4 = vec4(1.0, 0.85, 0.39, 1.0);

#[derive(Clone, Copy, Eq, PartialEq)]
enum Control {
    Duration,
    Record,
    Finish,
    Retry,
    Save,
    Undo,
    Close,
}

pub struct Calibration {
    open: bool,
    label: Option<Label>,
    posture: Posture,
    length: usize,
    status: Status,
    until: Option<Instant>,
    countdown: u16,
    dragging: bool,
    pending_label: Option<Label>,
    pending_action: bool,
    last_label: Option<Instant>,
    pub revision: u64,
}

impl Default for Calibration {
    fn default() -> Self {
        Self {
            open: false,
            label: None,
            posture: Posture::Standing,
            length: 3,
            status: Status::Idle,
            until: None,
            countdown: 0,
            dragging: false,
            pending_label: None,
            pending_action: false,
            last_label: None,
            revision: 0,
        }
    }
}

impl Calibration {
    pub const fn open(&self) -> bool {
        self.open
    }

    pub const fn dragging(&self) -> bool {
        self.dragging
    }

    pub const fn release(&mut self) {
        self.dragging = false;
    }

    pub fn footer(&self, viewport: Vec2) -> f32 {
        if self.open { 110.0f32.min(viewport.y * 0.29) + MARGIN * 2.0 } else { 0.0 }
    }

    fn bounds(&self, view: Perspective) -> Rect {
        let width = (view.viewport.x - MARGIN * 2.0).clamp(1.0, if self.open { 432.0 } else { 132.0 });
        let height = if self.open { self.footer(view.viewport) - MARGIN * 2.0 } else { 34.0 };
        let right = if self.open { view.viewport.x.midpoint(width) } else { view.viewport.x - MARGIN };
        let bottom = view.viewport.y - MARGIN;
        Rect::new(vec2(right - width, bottom - height), vec2(right, bottom))
    }

    fn cell(panel: Rect, row: usize, column: usize) -> Rect {
        let step = panel.size() / 3.0;
        let center = panel.min + vec2(column as f32 + 0.5, row as f32 + 0.5) * step;
        Rect::from_center_size(center, (step - vec2(6.0, 5.0)).max(Vec2::ONE))
    }

    fn row(panel: Rect, row: usize) -> Rect {
        Rect::from_center_size(Self::cell(panel, row, 1).center(), vec2(panel.size().x, panel.size().y / 3.0))
    }

    const fn editable(&self) -> bool {
        !matches!(self.status, Status::Preview(_) | Status::Saved)
    }

    fn actions(&self) -> [Option<Control>; 3] {
        use Control::{Close, Duration, Finish, Record, Retry, Save, Undo};
        match &self.status {
            Status::Recording { .. } => [None, Some(Finish), Some(Close)],
            Status::Preview(preview) => [Some(Retry), preview.can_save.then_some(Save), Some(Close)],
            Status::Saved => [Some(Retry), Some(Undo), Some(Close)],
            Status::Idle | Status::Error(_) => [Some(Duration), Some(Record), Some(Close)],
        }
    }

    pub fn press(&mut self, view: Perspective, scene: &Scene, pointer: Vec2, commands: &mut Vec<Command>) -> bool {
        let panel = self.bounds(view);
        if !panel.contains(pointer) {
            if self.open && self.editable() && !self.pending_action {
                self.dragging = true;
                self.point(view, scene, pointer);
            }
            return self.open;
        }
        self.revision += 1;
        if !self.open {
            self.open = true;
            return true;
        }
        if self.editable() && !self.pending_action {
            for (column, (posture, _)) in POSTURES.into_iter().enumerate() {
                if Self::cell(panel, 1, column).contains(pointer) {
                    self.posture = posture;
                    if let Some(label) = &mut self.label {
                        label.posture = posture;
                        self.pending_label = Some(*label);
                    }
                    return true;
                }
            }
        }
        let control = self.actions().into_iter().enumerate().find_map(|(column, control)| {
            control.filter(|control| {
                (!self.pending_action || *control == Control::Close) && Self::cell(panel, 2, column).contains(pointer)
            })
        });
        let action = match control {
            Some(Control::Close) => {
                self.open = false;
                self.status = Status::Idle;
                self.until = None;
                self.pending_label = None;
                self.pending_action = false;
                Some(Action::Discard)
            }
            Some(Control::Finish) => {
                if let Some(label) = self.pending_label.take() {
                    commands.push(Command::Calibration(Action::Mark(label)));
                }
                Some(Action::Finish)
            }
            Some(Control::Save) => Some(Action::Save),
            Some(Control::Undo) => Some(Action::Undo),
            Some(Control::Retry) => {
                self.status = Status::Idle;
                Some(Action::Discard)
            }
            Some(Control::Duration) => {
                self.length = (self.length + 1) % LENGTHS.len();
                None
            }
            Some(Control::Record) => {
                if self.label.is_none() {
                    self.status = Status::Error("Tap your position on the plan".into());
                }
                self.label.map(|label| {
                    self.pending_label = None;
                    self.last_label = None;
                    Action::Begin { seconds: LENGTHS[self.length], label }
                })
            }
            None => None,
        };
        if let Some(action) = action {
            self.pending_action = self.open;
            commands.push(Command::Calibration(action));
        }
        true
    }

    pub fn point(&mut self, view: Perspective, scene: &Scene, pointer: Vec2) {
        if !self.dragging {
            return;
        }
        let position = view.sightline(pointer).0;
        if scene.room_at(position).is_some() && self.label.is_none_or(|label| label.position.distance(position) > 0.015)
        {
            self.label = Some(Label { position, posture: self.posture });
            self.pending_label = self.label;
            self.revision += 1;
        }
    }

    pub fn status(&mut self, status: Status) {
        if !self.open {
            return;
        }
        self.until = match status {
            Status::Recording { seconds } => Some(Instant::now() + Duration::from_secs(u64::from(seconds))),
            _ => None,
        };
        self.status = status;
        self.pending_action = false;
        self.revision += 1;
    }

    pub fn tick(&mut self, now: Instant, commands: &mut Vec<Command>) {
        let seconds = self.until.map_or(0, |until| until.saturating_duration_since(now).as_secs_f32().ceil() as u16);
        if seconds != self.countdown {
            self.countdown = seconds;
            self.revision += 1;
        }
        if self.until.is_some()
            && !self.pending_action
            && self.last_label.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(90))
            && let Some(label) = self.pending_label.take()
        {
            commands.push(Command::Calibration(Action::Mark(label)));
            self.last_label = Some(now);
        }
    }

    pub fn draw(&self, frame: &mut Frame<'_>, view: Perspective) {
        let panel = self.bounds(view);
        if !self.open {
            history::panel(frame, panel, 0.98);
            Self::text(frame, panel, "Calibrate", INK);
            return;
        }
        if let Status::Preview(preview) = &self.status {
            for &position in &preview.empty_points {
                draw_text(
                    frame,
                    Line::new("×", 18.0, 760.0).centered(view.project(position, 0.0).0),
                    vec4(0.82, 0.76, 0.95, 1.0),
                );
            }
            for &[label, before, after] in &preview.points {
                for (position, tint, radius) in [
                    (before, vec4(1.0, 0.52, 0.40, 0.9), 7.0),
                    (after, vec4(0.34, 1.0, 0.73, 1.0), 5.0),
                    (label, MARK, 2.5),
                ] {
                    calibration_mark(frame, view.project(position, 0.0).0, radius, tint);
                }
            }
        } else if self.editable()
            && let Some(label) = self.label
        {
            let at = view.project(label.position, 0.0).0;
            calibration_mark(frame, at, 16.0, MARK);
            let caption = Rect::from_center_size(
                vec2(at.x.clamp(48.0, (view.viewport.x - 48.0).max(48.0)), at.y - 32.0),
                vec2(90.0, 25.0),
            );
            let (_, name) = POSTURES[label.posture as usize];
            history::panel(frame, caption, 1.0);
            Self::text(frame, caption, name, MARK);
        }
        history::panel(frame, panel, 0.98);
        let info = if self.pending_action {
            "Waiting for Lares…".to_owned()
        } else {
            match &self.status {
                Status::Idle => "Mark your spot while the other rooms are empty".into(),
                Status::Recording { .. } => format!("{}s left · Drag your marker as you move", self.countdown),
                Status::Preview(preview) if !preview.can_save => {
                    "Calibration worsened or had too little evidence".into()
                }
                Status::Preview(preview) if preview.matched == 0 => {
                    format!("{} repeated empty-room marks", preview.empty)
                }
                Status::Preview(preview) => format!(
                    "{:.2} → {:.2} m · {} matches · {} empty-room marks",
                    preview.before, preview.after, preview.matched, preview.empty
                ),
                Status::Saved => "Calibration saved".into(),
                Status::Error(error) => error.clone(),
            }
        };
        Self::text(frame, Self::row(panel, 0), &info, INK);
        if self.editable() {
            for (column, (posture, name)) in POSTURES.into_iter().enumerate() {
                let cell = Self::cell(panel, 1, column);
                let selected = posture == self.posture;
                history::panel(frame, cell, if selected { 1.0 } else { 0.65 });
                if selected {
                    calibration_mark(frame, vec2(cell.center().x, cell.max.y - 3.0), 2.0, MARK);
                }
                Self::text(frame, cell, name, if selected { MARK } else { INK });
            }
        } else if let Status::Preview(preview) = &self.status {
            let review = preview.validation.map_or_else(
                || "Gold · your marker   Coral · before   Green · after".into(),
                |[before, after]| format!("Held-out score {before:.2} → {after:.2}"),
            );
            Self::text(frame, Self::row(panel, 1), &review, INK);
        }
        let length = format!("Duration {}s", LENGTHS[self.length]);
        for (column, control) in self.actions().into_iter().enumerate() {
            let Some(control) = control else { continue };
            let label = match control {
                Control::Duration => &length,
                Control::Record => "Record",
                Control::Finish => "Finish",
                Control::Retry if matches!(self.status, Status::Saved) => "Again",
                Control::Retry => "Retry",
                Control::Save => "Save",
                Control::Undo => "Undo",
                Control::Close if matches!(self.status, Status::Recording { .. }) => "Cancel",
                Control::Close if matches!(self.status, Status::Preview(_)) => "Discard",
                Control::Close => "Close",
            };
            let cell = Self::cell(panel, 2, column);
            history::panel(frame, cell, 0.75);
            Self::text(frame, cell, label, INK);
        }
    }

    fn text(frame: &mut Frame<'_>, bounds: Rect, text: &str, tint: Vec4) {
        let size = (bounds.size().y * 0.52).clamp(7.0, 14.0);
        draw_text(
            frame,
            fit_line(text, size, 690.0, (bounds.size().x - 10.0).max(1.0)).centered(bounds.center()),
            tint,
        );
    }
}
