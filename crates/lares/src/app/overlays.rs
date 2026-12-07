//! Room highlighting and the interactive readouts layered over the floor plan.
use super::{App, approach};
use crate::render::{Perspective, PowerGraph};
use isthmus::glam::Vec2;

impl App {
    pub(crate) fn advance_hover(&mut self, dt: f32, viewport: Vec2) {
        let active = self.hovering && !self.is_dragging();
        let camera = self.camera.perspective(viewport);
        let dt = dt.clamp(0.0, 0.1);
        let pointer = (active && !self.power_pinned).then_some(self.pointer);
        let over_monitor = self.monitor.advance(&self.scene, camera, viewport, pointer, dt);
        let active = active && !over_monitor;
        let graph = if active { self.power_graph(viewport) } else { None };
        let inside_panel = graph.as_ref().is_some_and(|graph| graph.panel.expanded(5.0).contains(self.pointer));
        let power_room = self.scene.power_meter.map(|(_, room)| room);
        let hovered = if inside_panel {
            power_room
        } else {
            active.then(|| self.room_beneath_pointer(camera, viewport)).flatten()
        };
        let mut glow_changed = false;
        for (index, room) in self.scene.room_regions.iter_mut().enumerate() {
            let step = if hovered == Some(index) { dt / 0.43 } else { -dt / 0.52 };
            let next = (room.glow + step).clamp(0.0, 1.0);
            glow_changed |= room.glow.to_bits() != next.to_bits();
            room.glow = next;
        }
        self.room_glow_revision = self.room_glow_revision.wrapping_add(u64::from(glow_changed));

        let over_meter = self.scene.energy.watts.is_some() && hovered.is_some() && hovered == power_room;
        let over_readout = self.power_pinned || active && (inside_panel || over_meter);
        if let Some(graph) = graph.filter(|graph| graph.plot.expanded(5.0).contains(self.pointer)) {
            self.power_probe = graph.time_at(self.pointer);
        } else if !self.power_pinned {
            self.power_probe = -1.0;
        }
        approach(&mut self.power_hover, f32::from(u8::from(over_readout)), dt / 0.24);

        let pointer = (active && !self.power_pinned && !inside_panel).then_some(self.pointer);
        self.air_quality.advance(&self.scene, camera, viewport, pointer, dt);
    }

    fn room_beneath_pointer(&self, camera: Perspective, viewport: Vec2) -> Option<usize> {
        self.scene.room_at(camera.sightline(self.pointer - viewport * 0.5).0)
    }

    fn over_power_room(&self) -> bool {
        self.scene.energy.watts.is_some()
            && self.scene.power_meter.is_some_and(|(_, room)| {
                self.room_beneath_pointer(self.camera.perspective(self.viewport), self.viewport) == Some(room)
            })
    }

    pub(super) fn pin_power_readout(&mut self) -> bool {
        let probe = self
            .power_graph(self.viewport)
            .filter(|graph| graph.panel.contains(self.pointer))
            .map(|graph| graph.time_at(self.pointer))
            .or_else(|| self.over_power_room().then_some(-1.0));
        self.power_pinned = probe.is_some();
        if let Some(probe) = probe {
            self.power_probe = probe;
        }
        self.power_pinned
    }

    pub(super) fn power_graph(&self, viewport: Vec2) -> Option<PowerGraph> {
        let t = self.power_hover;
        if t <= 0.0 {
            return None;
        }
        let floor = PowerGraph::floor_bounds(&self.scene, self.camera.perspective(viewport), viewport)?;
        PowerGraph::new(floor, viewport, t * t * (3.0 - 2.0 * t))
    }
}
