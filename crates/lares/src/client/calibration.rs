//! A single floor-plan recording workflow.
use crate::{
    protocol::{
        Command,
        calibration::{Action, Label, Marks, Person, Posture, Readiness, Status},
    },
    render::{
        Frame,
        geometry::camera::Perspective,
        overlay::{draw_text, fit_line, history, presence::calibration_mark},
        scene::Scene,
    },
};
use isthmus_2d::prelude::*;
use std::{
    mem,
    time::{Duration, Instant},
};

const POSTURES: [(Posture, &str); 3] =
    [(Posture::Standing, "Standing"), (Posture::Sitting, "Sitting"), (Posture::Lying, "Lying")];
const MARGIN: f32 = 8.0;
const INK: Vec4 = vec4(0.93, 0.98, 0.96, 1.0);
const MARK: Vec4 = vec4(1.0, 0.85, 0.39, 1.0);
const NEURAL: Vec4 = vec4(0.83, 0.66, 1.0, 1.0);

#[derive(Clone, Copy, Eq, PartialEq)]
enum Control {
    Record,
    Finish,
    Retry,
    Save,
    Undo,
    Close,
}

enum Gesture {
    Move { slot: usize, offset: Vec2, heading_from: Vec2 },
    Panel(f32),
    Orient(usize),
}

pub struct Calibration {
    open: bool,
    marks: Marks,
    selected: Option<usize>,
    status: Status,
    gesture: Option<Gesture>,
    panel_position: f32,
    pending_marks: bool,
    pending_action: bool,
    recording_clock: Option<(Instant, u64)>,
    readiness: Readiness,
    last_label: Option<Instant>,
    pub revision: u64,
}

impl Default for Calibration {
    fn default() -> Self {
        Self {
            open: false,
            marks: Marks::default(),
            selected: None,
            status: Status::Idle,
            gesture: None,
            panel_position: 1.0,
            pending_marks: false,
            pending_action: false,
            recording_clock: None,
            readiness: Readiness::default(),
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
        self.gesture.is_some()
    }

    pub const fn release(&mut self) {
        if self.dragging() {
            self.gesture = None;
        }
    }

    fn scale(viewport: Vec2) -> f32 {
        if cfg!(target_os = "android") { (viewport.min_element() / 460.0).clamp(1.0, 3.0) } else { 1.0 }
    }

    fn bounds(&self, view: Perspective) -> Rect {
        let scale = Self::scale(view.viewport);
        let margin = MARGIN * scale;
        let width = (view.viewport.x - margin * 2.0).clamp(1.0, if self.open { 432.0 } else { 156.0 } * scale);
        let height = if self.open { (110.0 * scale).min(view.viewport.y * 0.32) } else { 54.0 * scale };
        let right = if self.open { view.viewport.x.midpoint(width) } else { view.viewport.x - margin };
        let travel = (view.viewport.y - height - margin * 2.0).max(0.0);
        let top = margin + travel * if self.open { self.panel_position } else { 1.0 };
        Rect::new(vec2(right - width, top), vec2(right, top + height))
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
        use Control::{Close, Finish, Record, Retry, Save, Undo};
        match &self.status {
            Status::Recording => [None, Some(Finish), Some(Close)],
            Status::Preview(preview) => [Some(Retry), preview.usable.then_some(Save), Some(Close)],
            Status::Saved => [Some(Retry), Some(Undo), Some(Close)],
            Status::Idle | Status::Error(_) => [None, Some(Record), Some(Close)],
        }
    }

    pub fn press(&mut self, view: Perspective, scene: &Scene, pointer: Vec2, commands: &mut Vec<Command>) -> bool {
        let editable = self.editable() && !self.pending_action;
        let panel = self.bounds(view);
        if !panel.contains(pointer) {
            if self.open && editable {
                self.press_plan(view, scene, pointer);
            }
            return self.open;
        }
        self.revision += 1;
        if !self.open {
            self.open = true;
            return true;
        }
        if Self::row(panel, 0).contains(pointer) {
            let [add, remove] = Self::person_controls(panel);
            if editable && add.contains(pointer) {
                if let Some(slot) = self.marks.iter().position(Option::is_none) {
                    self.selected = Some(slot);
                    self.gesture = None;
                }
            } else if editable && remove.contains(pointer) {
                if let Some(slot) = self.selected
                    && self.marks[slot].is_some()
                    && (!matches!(self.status, Status::Recording) || self.marks.iter().flatten().count() > 1)
                {
                    self.marks[slot] = None;
                    self.selected = self.marks.iter().position(Option::is_some);
                    self.gesture = None;
                    self.pending_marks = true;
                }
            } else {
                self.gesture = Some(Gesture::Panel(pointer.y - panel.min.y));
            }
            return true;
        }
        if editable {
            for (column, (posture, _)) in POSTURES.into_iter().enumerate() {
                if Self::cell(panel, 1, column).contains(pointer) {
                    if let Some(mark) = self.selected.and_then(|slot| self.marks[slot].as_mut()) {
                        mark.label.posture = posture;
                        self.pending_marks = true;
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
                self.recording_clock = None;
                self.pending_marks = false;
                self.gesture = None;
                self.pending_action = false;
                Some(Action::Discard)
            }
            Some(Control::Finish) => {
                if mem::take(&mut self.pending_marks) {
                    commands.push(Command::Calibration(Action::Mark(self.marks)));
                }
                Some(Action::Finish)
            }
            Some(Control::Save) => Some(Action::Save),
            Some(Control::Undo) => Some(Action::Undo),
            Some(Control::Retry) => {
                self.status = Status::Idle;
                Some(Action::Discard)
            }
            Some(Control::Record) => {
                self.pending_marks = false;
                self.gesture = None;
                self.last_label = None;
                Some(Action::Begin(self.marks))
            }
            None => None,
        };
        if let Some(action) = action {
            self.pending_action = self.open;
            commands.push(Command::Calibration(action));
        }
        true
    }

    fn person_controls(panel: Rect) -> [Rect; 2] {
        let row = Self::row(panel, 0);
        let size = row.size().y * 0.9;
        [row.max.x - size * 0.65, row.min.x + size * 0.65]
            .map(|x| Rect::from_center_size(vec2(x, row.center().y), Vec2::splat(size)))
    }

    fn press_plan(&mut self, view: Perspective, scene: &Scene, pointer: Vec2) {
        let scale = Self::scale(view.viewport);
        let position = view.sightline(pointer).0;
        if let Some(slot) = self.selected
            && let Some(mark) = self.marks[slot]
        {
            let handle = Self::heading_point(view, mark.label.position, mark.facing.unwrap_or(Vec2::Y), scale);
            if pointer.distance(handle) <= 8.0 * scale {
                self.gesture = Some(Gesture::Orient(slot));
                return;
            }
        }
        let radius = 23.0 * scale;
        let hit = self
            .marks
            .iter()
            .enumerate()
            .filter_map(|(slot, mark)| {
                let mark = mark.as_ref()?;
                let distance = view.project(mark.label.position, 0.0).0.distance(pointer);
                (distance <= radius).then_some((slot, distance, mark.label.position))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let placing = self.selected.filter(|&slot| self.marks[slot].is_none());
        if let Some((slot, _, heading_from)) = hit.filter(|_| placing.is_none()) {
            self.selected = Some(slot);
            self.gesture = Some(Gesture::Move { slot, offset: heading_from - position, heading_from });
            self.revision += 1;
        } else if scene.room_at(position).is_some()
            && let Some(slot) = placing.or_else(|| (!self.marks.iter().any(Option::is_some)).then_some(0))
        {
            self.marks[slot] = Some(Person { label: Label { position, posture: Posture::Standing }, facing: None });
            self.selected = Some(slot);
            self.gesture = Some(Gesture::Orient(slot));
            self.pending_marks = true;
            self.revision += 1;
        }
    }

    pub fn point(&mut self, view: Perspective, scene: &Scene, pointer: Vec2) {
        if let Some(Gesture::Orient(slot)) = self.gesture {
            if let Some(mark) = &mut self.marks[slot] {
                let direction = view.sightline(pointer).0 - mark.label.position;
                if direction.length_squared() >= 0.04 * 0.04 {
                    mark.facing = direction.try_normalize();
                    self.pending_marks = true;
                    self.revision += 1;
                }
            }
            return;
        }
        if let Some(Gesture::Panel(offset)) = self.gesture {
            let margin = MARGIN * Self::scale(view.viewport);
            let travel = (view.viewport.y - self.bounds(view).size().y - margin * 2.0).max(1.0);
            let position = ((pointer.y - offset - margin) / travel).clamp(0.0, 1.0);
            if position.to_bits() != self.panel_position.to_bits() {
                self.panel_position = position;
                self.revision += 1;
            }
            return;
        }
        if let Some(Gesture::Move { slot, offset, heading_from }) = self.gesture
            && let Some(mark) = &mut self.marks[slot]
        {
            let position = view.sightline(pointer).0 + offset;
            if scene.room_at(position).is_some() && mark.label.position.distance(position) > 0.015 {
                mark.label.position = position;
                let movement = position - heading_from;
                if matches!(self.status, Status::Recording)
                    && mark.label.posture == Posture::Standing
                    && movement.length_squared() >= 0.08 * 0.08
                {
                    mark.facing = movement.try_normalize();
                    self.gesture = Some(Gesture::Move { slot, offset, heading_from: position });
                }
                self.pending_marks = true;
                self.revision += 1;
            }
        }
    }

    pub fn readiness(&mut self, readiness: Readiness) {
        if self.readiness != readiness {
            self.readiness = readiness;
            if self.open {
                self.revision += 1;
            }
        }
    }

    pub fn status(&mut self, status: Status, now: Instant) {
        if !self.open {
            return;
        }
        if matches!(status, Status::Recording) {
            self.recording_clock.get_or_insert((now, 0));
        } else {
            self.recording_clock = None;
        }
        self.status = status;
        self.pending_action = false;
        self.revision += 1;
    }

    pub fn tick(&mut self, now: Instant, commands: &mut Vec<Command>) {
        let Some((start, displayed)) = &mut self.recording_clock else { return };
        if self.pending_action {
            return;
        }
        let seconds = now.saturating_duration_since(*start).as_secs();
        if seconds != *displayed {
            *displayed = seconds;
            self.revision += 1;
        }
        if self.last_label.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(90))
            && mem::take(&mut self.pending_marks)
        {
            commands.push(Command::Calibration(Action::Mark(self.marks)));
            self.last_label = Some(now);
        }
    }

    pub fn draw(&self, frame: &mut Frame<'_>, view: Perspective) {
        let panel = self.bounds(view);
        let scale = Self::scale(view.viewport);
        if !self.open {
            history::panel(frame, panel, 0.98);
            Self::text(frame, panel, "Calibrate", INK, scale);
            return;
        }
        let prediction = match &self.status {
            Status::Preview(preview) => preview.neural.as_ref(),
            _ => None,
        };
        if let Some(prediction) = prediction {
            for track in &prediction.tracks {
                let at = view.project(track.position, 0.0).0;
                let tint = NEURAL.with_w(track.presence.unwrap_or(0.65) * 0.75 + 0.25);
                draw_text(frame, Line::new("+", 20.0 * scale, 760.0).centered(at), tint);
                Self::heading(frame, view, track.position, track.facing, tint, scale);
            }
        }
        if let Status::Preview(preview) = &self.status {
            for &position in &preview.marks {
                calibration_mark(frame, view.project(position, 0.0).0, 3.5, MARK);
            }
        } else if self.editable() {
            for (slot, mark) in self.marks.iter().enumerate() {
                let Some(mark) = mark else { continue };
                let at = view.project(mark.label.position, 0.0).0;
                let selected = self.selected == Some(slot);
                let tint = if selected { MARK } else { INK };
                calibration_mark(frame, at, 16.0 * scale, tint);
                draw_text(
                    frame,
                    Line::new(&(slot + 1).to_string(), 15.0 * scale, 760.0).centered(at),
                    vec4(0.05, 0.06, 0.07, 1.0),
                );
                Self::heading(frame, view, mark.label.position, mark.facing, tint, scale);
                if selected {
                    if mark.facing.is_none() {
                        let handle = Self::heading_point(view, mark.label.position, Vec2::Y, scale);
                        calibration_mark(frame, handle, 4.5 * scale, tint.with_w(0.55));
                    }
                    let inset = 49.0 * scale;
                    let caption = Rect::from_center_size(
                        vec2(at.x.clamp(inset, (view.viewport.x - inset).max(inset)), at.y - 32.0 * scale),
                        vec2(90.0, 25.0) * scale,
                    );
                    history::panel(frame, caption, 1.0);
                    Self::text(frame, caption, POSTURES[mark.label.posture as usize].1, MARK, scale);
                }
            }
        }
        history::panel(frame, panel, 0.98);
        let mut info = if self.pending_action {
            "Waiting for Lares…".to_owned()
        } else if let Some(Gesture::Orient(slot)) = self.gesture {
            if self.marks[slot].is_some_and(|mark| mark.label.posture == Posture::Lying) {
                "Drag toward the feet".into()
            } else {
                "Drag to set facing".into()
            }
        } else if self.editable() && self.selected.is_some_and(|slot| self.marks[slot].is_none()) {
            "Tap to place a person".into()
        } else {
            match &self.status {
                Status::Idle
                    if self
                        .selected
                        .and_then(|slot| self.marks[slot])
                        .is_some_and(|mark| mark.label.posture == Posture::Lying) =>
                {
                    "Point the facing dot toward the feet".into()
                }
                Status::Idle if self.marks.iter().any(Option::is_some) => {
                    let [kitchen, lounge, bedroom] = self.readiness.solo_clips;
                    format!("Kitchen {kitchen} · Lounge {lounge} · Bedroom {bedroom}")
                }
                Status::Idle => "Tap to place a person".into(),
                Status::Recording => "Drag a person as they move".into(),
                Status::Preview(preview) if preview.usable => {
                    prediction.and_then(|frame| frame.validation).map_or_else(
                        || "Review recording".into(),
                        |validation| {
                            let lights = validation.lighting;
                            format!("Replay · {} missed · {} false ons", lights.missed, lights.false_ons)
                        },
                    )
                }
                Status::Preview(_) => "No usable radar reports".into(),
                Status::Saved => "Calibration saved".into(),
                Status::Error(error) => error.clone(),
            }
        };
        if let Some((_, seconds)) = self.recording_clock {
            info = format!("{}:{:02} · {info}", seconds / 60, seconds % 60);
        }
        let mut heading = Self::row(panel, 0);
        if self.editable() {
            let [add, remove] = Self::person_controls(panel);
            heading.min.x = remove.max.x;
            heading.max.x = add.min.x;
            if self.marks.iter().any(Option::is_none) {
                history::panel(frame, add, 0.75);
                Self::text(frame, add, "+", INK, scale);
            }
            if self.selected.is_some_and(|slot| self.marks[slot].is_some())
                && (!matches!(self.status, Status::Recording) || self.marks.iter().flatten().count() > 1)
            {
                history::panel(frame, remove, 0.75);
                Self::text(frame, remove, "−", INK, scale);
            }
        }
        Self::text(frame, heading, &info, INK, scale);
        if matches!(self.status, Status::Idle) && self.marks.iter().all(Option::is_none) {
            for (column, (name, count)) in
                ["Kitchen", "Lounge", "Bedroom"].into_iter().zip(self.readiness.solo_clips).enumerate()
            {
                let tint = if self.readiness.ready[column] { INK } else { MARK };
                Self::text(frame, Self::cell(panel, 1, column), &format!("{name} {count}"), tint, scale);
            }
        } else if self.editable() {
            for (column, (posture, name)) in POSTURES.into_iter().enumerate() {
                let cell = Self::cell(panel, 1, column);
                let selected =
                    self.selected.and_then(|slot| self.marks[slot]).is_some_and(|mark| mark.label.posture == posture);
                history::panel(frame, cell, if selected { 1.0 } else { 0.65 });
                if selected {
                    calibration_mark(frame, vec2(cell.center().x, cell.max.y - 3.0), 2.0, MARK);
                }
                Self::text(frame, cell, name, if selected { MARK } else { INK }, scale);
            }
        } else if let Status::Preview(preview) = &self.status {
            let reports = preview.reports;
            let text = format!("{} solo · {} empty · {} ambiguous", reports.solo, reports.empty, reports.ambiguous);
            Self::text(frame, Self::row(panel, 1), &text, INK, scale);
        }
        if matches!(self.status, Status::Idle) && !self.readiness.ready.into_iter().any(|ready| ready) {
            Self::text(frame, Self::cell(panel, 2, 0), "Need two solo clips", MARK, scale);
        }
        for (column, control) in self.actions().into_iter().enumerate() {
            let Some(control) = control else { continue };
            let label = match control {
                Control::Record if self.marks.iter().all(Option::is_none) => "Record empty",
                Control::Record => "Record",
                Control::Finish => "Finish",
                Control::Retry if matches!(self.status, Status::Saved) => "Again",
                Control::Retry => "Retry",
                Control::Save => "Save",
                Control::Undo => "Undo",
                Control::Close if matches!(self.status, Status::Recording) => "Cancel",
                Control::Close if matches!(self.status, Status::Preview(_)) => "Discard",
                Control::Close => "Close",
            };
            let cell = Self::cell(panel, 2, column);
            history::panel(frame, cell, 0.75);
            Self::text(frame, cell, label, INK, scale);
        }
    }

    fn heading(frame: &mut Frame<'_>, view: Perspective, position: Vec2, facing: Option<Vec2>, tint: Vec4, scale: f32) {
        if let Some(facing) = facing {
            calibration_mark(frame, Self::heading_point(view, position, facing, scale), 4.5 * scale, tint);
        }
    }

    fn heading_point(view: Perspective, position: Vec2, facing: Vec2, scale: f32) -> Vec2 {
        view.project(position, 0.0).0 + view.direction(facing).normalize_or_zero() * (23.0 * scale)
    }

    fn text(frame: &mut Frame<'_>, bounds: Rect, text: &str, tint: Vec4, scale: f32) {
        let size = (bounds.size().y * 0.52).clamp(7.0, 17.0 * scale);
        draw_text(
            frame,
            fit_line(text, size, 690.0, (bounds.size().x - 10.0).max(1.0)).centered(bounds.center()),
            tint,
        );
    }
}
