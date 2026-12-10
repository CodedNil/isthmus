//! Map overlays and their shared labels and history cards.
use super::{Frame, geometry::camera::Perspective, scene::Scene};
use crate::{
    floor_plan::RoomId,
    protocol::{AirMonitor, DeviceId, Purifier, equipment::Device},
};
use dimmer::LightDimmer;
use isthmus_2d::prelude::*;

pub mod air_quality;
pub mod airflow;
pub mod badges;
pub mod bulbs;
pub mod climate_controls;
pub mod dimmer;
pub mod equipment;
pub mod forecast;
pub mod history;
pub mod monitor;
pub mod power;
pub mod presence;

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Detail {
    Power,
    Equipment(Device),
    Purifier(Purifier),
    Monitor(AirMonitor),
    Light(usize),
}

pub enum CardPress {
    Pin,
    Scrub(Rect),
}

struct Card {
    anchor: Vec2,
    panel: Rect,
    plots: [Option<Rect>; 4],
}

impl Card {
    const fn new(anchor: Vec2, panel: Rect, plot: Option<Rect>) -> Self {
        Self { anchor, panel, plots: [plot, None, None, None] }
    }

    fn plot_at(&self, point: Vec2) -> Option<Rect> {
        self.plots.into_iter().flatten().find(|plot| plot.contains(point))
    }
}

impl Detail {
    fn card(self, scene: &Scene, camera: Perspective, readout: Readout) -> Option<Card> {
        Some(match self {
            Self::Power => {
                scene.home.energy.watts?;
                let graph = power::graph(scene, camera, readout)?;
                Card::new(graph.panel.center(), graph.panel, Some(graph.plot))
            }
            Self::Equipment(device) if scene.home.connected => {
                let anchor = equipment::surface(device, scene, camera)?.center;
                let panel = equipment::card(scene, camera, device)?;
                Card::new(anchor, panel, equipment::plot(scene, device, panel))
            }
            Self::Purifier(fan) => {
                let (anchor, graph) = air_quality::layout(scene, fan, camera)?;
                Card::new(anchor, graph.panel, Some(graph.plot))
            }
            Self::Monitor(monitor) => {
                let layout = monitor::Layout::new(scene, camera, monitor)?;
                let panel = layout.panel?;
                Card { anchor: layout.sensor, panel, plots: monitor::plots(panel).map(Some) }
            }
            Self::Light(fixture) => {
                let (anchor, panel) = bulbs::card(scene, camera, fixture)?;
                Card::new(anchor, panel, None)
            }
            Self::Equipment(_) => return None,
        })
    }

    pub fn at(scene: &Scene, camera: Perspective, pointer: Vec2) -> Option<Self> {
        if let Some(monitor) = monitor::badge_at(scene, camera, pointer, 4.0) {
            return Some(Self::Monitor(monitor));
        }
        if scene.home.energy.watts.is_some()
            && scene.room_at(camera.sightline(pointer).0) == Some(RoomId::EntranceStorage as usize)
        {
            return Some(Self::Power);
        }
        if let Some(device) = equipment::hit(scene, camera, pointer) {
            return Some(Self::Equipment(device));
        }
        if let Some(light) = scene.bulb_at(camera, pointer) {
            return Some(Self::Light(light));
        }
        Purifier::ALL
            .into_iter()
            .find(|&fan| {
                scene.device(DeviceId::Purifier(fan)).is_some_and(|index| scene.hit(camera, index, pointer).is_some())
            })
            .map(Self::Purifier)
    }
}

/// Everything drawn over the plan that the pointer or the devices animate.
#[derive(Clone, Copy, PartialEq)]
pub struct Overlays {
    pub room_glow: [f32; RoomId::ALL.len()],
    pub detail: Option<Detail>,
    pub readout: Readout,
    pub dimmer: LightDimmer,
    /// Strength of the heater's, purifiers', and tower fan's plumes.
    pub airflow: Vec4,
    pub airflow_phase: Vec3,
    pub tower_sweep: f32,
}

impl Default for Overlays {
    fn default() -> Self {
        Self {
            room_glow: [0.0; _],
            detail: None,
            readout: Readout::default(),
            dimmer: LightDimmer::default(),
            airflow: Vec4::ZERO,
            airflow_phase: Vec3::ZERO,
            tower_sweep: 0.0,
        }
    }
}

impl Overlays {
    pub fn dismiss(&mut self) {
        self.detail = None;
        self.readout = Readout::default();
    }

    pub fn pin(&mut self, detail: Detail) {
        if self.detail != Some(detail) {
            self.readout = Readout::default();
        }
        self.detail = Some(detail);
        self.readout.pinned = true;
    }

    pub fn toggle(&mut self, detail: Detail) {
        if self.detail == Some(detail) && self.readout.pinned {
            self.dismiss();
        } else {
            self.pin(detail);
        }
    }

    pub fn press_card(&mut self, scene: &Scene, camera: Perspective, point: Vec2) -> Option<CardPress> {
        let detail = self.detail?;
        let card = detail.card(scene, camera, self.readout)?;
        if !card.panel.contains(point) || (detail == Detail::Power && self.readout.amount == 0.0) {
            return None;
        }
        self.pin(detail);
        Some(card.plot_at(point).map_or(CardPress::Pin, |plot| {
            self.scrub(plot, point);
            CardPress::Scrub(plot)
        }))
    }

    pub fn scrub(&mut self, plot: Rect, point: Vec2) {
        self.readout.probe = Some(history::probe(plot, point));
    }

    pub fn advance(&mut self, scene: &Scene, camera: Perspective, pointer: Option<Vec2>, dt: f32) {
        let mut card = self.detail.and_then(|detail| detail.card(scene, camera, self.readout));
        if card.is_none() {
            self.dismiss();
        }
        let over_card =
            pointer.zip(card.as_ref()).is_some_and(|(point, card)| history::card_hover(card.anchor, card.panel, point));
        let target = if self.readout.pinned || over_card {
            self.detail
        } else {
            pointer.and_then(|point| Detail::at(scene, camera, point))
        };
        if target != self.detail && target.is_some() {
            self.dismiss();
            self.detail = target;
            card = target.and_then(|detail| detail.card(scene, camera, self.readout));
        }
        let open = target.is_some() && card.is_some();
        self.readout.fade(open, dt / 0.24);
        if !open && (self.detail != Some(Detail::Power) || self.readout.amount == 0.0) {
            self.dismiss();
        }
        let probe =
            pointer.zip(card.as_ref()).and_then(|(point, card)| Some(history::probe(card.plot_at(point)?, point)));
        if probe.is_some() || !self.readout.pinned {
            self.readout.probe = probe;
        }
        let hovered = if over_card && self.detail == Some(Detail::Power) {
            Some(RoomId::EntranceStorage as usize)
        } else {
            pointer.and_then(|point| scene.room_at(camera.sightline(point).0))
        };
        for (index, glow) in self.room_glow.iter_mut().enumerate() {
            let step = if hovered == Some(index) { dt / 0.43 } else { -dt / 0.52 };
            *glow = (*glow + step).clamp(0.0, 1.0);
        }
    }

    pub fn draw_details(&self, frame: &mut Frame<'_>, scene: &Scene, camera: Perspective) {
        let readout = if self.detail == Some(Detail::Power) { self.readout } else { Readout::default() };
        power::draw(frame, scene, camera, readout);
        match self.detail {
            Some(Detail::Monitor(monitor)) => monitor::draw(frame, scene, camera, monitor, self.readout),
            Some(Detail::Purifier(fan)) => air_quality::draw(frame, scene, camera, fan, self.readout),
            Some(Detail::Equipment(device)) => equipment::draw_detail(frame, scene, camera, device, self.readout.probe),
            Some(Detail::Light(fixture)) => bulbs::draw_history(frame, scene, camera, fixture),
            Some(Detail::Power) | None => {}
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floor_plan::model;

    #[test]
    fn hover_and_probe_purifier_history() {
        let scene = Scene::new(&model::rooms(), 0.0);
        let camera = Perspective::fit(scene.bounds, vec2(1200.0, 800.0));
        let (anchor, graph) = air_quality::layout(&scene, Purifier::Bedroom, camera).unwrap();
        let mut overlays = Overlays::default();
        overlays.advance(&scene, camera, Some(anchor), 0.24);
        assert_eq!(overlays.detail, Some(Detail::Purifier(Purifier::Bedroom)));
        overlays.advance(&scene, camera, Some(graph.plot.center()), 0.1);
        assert!((overlays.readout.probe.unwrap() - 0.5).abs() < 0.001);
        overlays.advance(&scene, camera, None, 0.24);
        assert!(overlays.detail.is_none());
    }

    #[test]
    fn pin_and_scrub_room_monitor() {
        let scene = Scene::new(&model::rooms(), 0.0);
        let camera = Perspective::fit(scene.bounds, vec2(1000.0, 660.0));
        let layout = monitor::Layout::new(&scene, camera, AirMonitor::Lounge).unwrap();
        let mut overlays = Overlays::default();
        overlays.advance(&scene, camera, Some(layout.sensor), 0.24);
        let detail = Detail::Monitor(AirMonitor::Lounge);
        assert_eq!(overlays.detail, Some(detail));
        overlays.toggle(detail);
        let chart = monitor::plots(layout.panel.unwrap())[3];
        assert!(matches!(overlays.press_card(&scene, camera, chart.center()), Some(CardPress::Scrub(_))));
        overlays.scrub(chart, chart.point(vec2(0.75, 0.5)));
        overlays.advance(&scene, camera, None, 0.1);
        assert!((overlays.readout.probe.unwrap() - 0.75).abs() < 0.001);
        assert_eq!(overlays.detail, Some(detail));
        overlays.dismiss();
        assert!(overlays.detail.is_none());
    }
}
