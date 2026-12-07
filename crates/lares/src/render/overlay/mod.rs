//! Map overlays and their shared labels and history cards.
use super::{Frame, camera::Perspective, scene::Scene};
use crate::{
    floor_plan::RoomId,
    net::{AirMonitor, Purifier},
};
use dimmer::LightDimmer;
use isthmus_2d::prelude::*;

pub mod air_quality;
pub mod airflow;
pub mod badges;
pub mod bulbs;
pub mod dimmer;
pub mod forecast;
pub mod heater;
pub mod history;
pub mod monitor;
pub mod power;
pub mod presence;
pub mod tower_fan;

/// A card that fades in under the pointer, with the time on its plot that is being inspected.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Readout {
    amount: f32,
    pub probe: Option<f32>,
    pub pinned: bool,
}

impl Readout {
    pub fn opacity(self) -> f32 {
        smooth(self.amount)
    }

    fn fade(&mut self, open: bool, step: f32) {
        self.amount = (self.amount + if open { step } else { -step }).clamp(0.0, 1.0);
    }
}

/// Everything drawn over the plan that the pointer or the devices animate.
#[derive(Clone, Copy, PartialEq)]
pub struct Overlays {
    pub room_glow: [f32; RoomId::ALL.len()],
    pub power: Readout,
    pub purifier: (Purifier, Readout),
    pub monitor: (AirMonitor, Readout),
    pub dimmer: LightDimmer,
    pub light_history: Option<usize>,
    /// Strength of the heater's, purifiers', and tower fan's plumes.
    pub airflow: Vec4,
    pub airflow_phase: Vec3,
    pub tower_sweep: f32,
}

impl Default for Overlays {
    fn default() -> Self {
        Self {
            room_glow: [0.0; _],
            power: Readout::default(),
            purifier: (Purifier::Lounge, Readout::default()),
            monitor: (AirMonitor::Bedroom, Readout::default()),
            dimmer: LightDimmer::default(),
            light_history: None,
            airflow: Vec4::ZERO,
            airflow_phase: Vec3::ZERO,
            tower_sweep: 0.0,
        }
    }
}

impl Overlays {
    pub fn advance(&mut self, scene: &Scene, camera: Perspective, pointer: Option<Vec2>, dt: f32) {
        let unpinned = pointer.filter(|_| !self.power.pinned);
        let over_monitor = monitor::advance(&mut self.monitor, scene, camera, unpinned, dt);
        let pointer = pointer.filter(|_| !over_monitor);
        let graph = power::graph(scene, camera, self.power);
        let over_graph = pointer.zip(graph).filter(|(point, graph)| graph.panel.expanded(5.0).contains(*point));
        let hovered = if over_graph.is_some() {
            Some(RoomId::EntranceStorage as usize)
        } else {
            pointer.and_then(|point| scene.room_at(camera.sightline(point).0))
        };
        for (index, glow) in self.room_glow.iter_mut().enumerate() {
            let step = if hovered == Some(index) { dt / 0.43 } else { -dt / 0.52 };
            *glow = (*glow + step).clamp(0.0, 1.0);
        }
        let over_meter = scene.home.energy.watts.is_some() && hovered == Some(RoomId::EntranceStorage as usize);
        let pinned = self.power.probe.filter(|_| self.power.pinned);
        self.power.probe = over_graph
            .filter(|(point, graph)| graph.plot.expanded(5.0).contains(*point))
            .map_or(pinned, |(point, graph)| Some(graph.time_at(point)));
        self.power.fade(self.power.pinned || over_graph.is_some() || over_meter, dt / 0.24);
        let pointer = pointer.filter(|_| !self.power.pinned && over_graph.is_none());
        self.light_history = pointer.and_then(|point| scene.bulb_at(camera, point));
        air_quality::advance(&mut self.purifier, scene, camera, pointer, dt);
    }
}

fn draw_text(frame: &mut Frame<'_>, text: Text<'_>, color: Vec4) {
    frame.shader("plan text").with(text).shape(|_| text).fill(color);
}

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn fit_line(text: &str, size: f32, weight: f32, width: f32) -> Line {
    let line = Line::new(text, size, weight);
    if line.text.width > width { Line::new(text, size * width / line.text.width, weight) } else { line }
}
