//! Map-based room lighting policy. No device protocol or wall clock is needed to test it.

use super::radar::{Frame, STALE};
use crate::{
    floor_plan::{BED, RoomId},
    protocol::{LightGroup, tracks::Detection},
};
use glam::{Vec2, vec2};
use std::time::Duration;
use tokio::time::Instant;

pub(super) mod controller;
mod history;
mod persistence;

const ARRIVAL: Duration = Duration::from_millis(350);
const DEPARTURE: Duration = Duration::from_secs(5);
const MANUAL_ON: Duration = Duration::from_hours(1);
const MANUAL_OFF_VACANCY: Duration = Duration::from_mins(10);
const RETRY: Duration = Duration::from_millis(500);

/// The light groups that follow presence, which come first in `LightGroup` order.
const ZONES: [LightGroup; 5] =
    [LightGroup::Hall, LightGroup::Kitchen, LightGroup::LoungeLeft, LightGroup::LoungeRight, LightGroup::Bedroom];

impl LightGroup {
    const fn devices(self) -> &'static ZoneDevices {
        &DEVICES[self as usize]
    }

    fn locate(point: Vec2) -> Option<Self> {
        let room = RoomId::at(point)?;
        let local = point - room.footprint().0;
        match room {
            RoomId::Hall => Some(Self::Hall),
            RoomId::Kitchen => Some(Self::Kitchen),
            RoomId::Lounge if local.x >= 0.0 => Some(Self::LoungeLeft),
            RoomId::Lounge => Some(Self::LoungeRight),
            // Someone in bed is not a night-light trigger.
            RoomId::Bedroom if (local - BED.0).abs().cmple(BED.1 * 0.5).all() => None,
            RoomId::Bedroom | RoomId::Ensuite => Some(Self::Bedroom),
            _ => None,
        }
    }
}

struct ZoneDevices {
    target: &'static str,
    native: Option<(&'static str, usize)>,
    bulbs: &'static [&'static str],
    // Sensor::ALL indexes, not Shelly occupancy zones.
    coverage: &'static [usize],
}

impl ZoneDevices {
    fn members(&self, target: &str) -> &[&'static str] {
        if target == self.target {
            self.bulbs
        } else if let Some((_, count)) = self.native.filter(|&(native, _)| native == target) {
            &self.bulbs[..count]
        } else {
            &[]
        }
    }
}

// Native HA groups do not expose their members in state. Keep the fixture IDs with the default target.
macro_rules! zone_devices {
    ($zone:ident, $room:literal, $coverage:expr, $native:expr; $($suffix:literal),+) => {
        ZoneDevices {
            target: LightGroup::$zone.entity(),
            native: $native,
            bulbs: &[$(concat!("light.", $room, "_gu10_light", $suffix)),+],
            coverage: $coverage,
        }
    };
}

const DEVICES: [ZoneDevices; 5] = [
    zone_devices!(Hall, "hall", &[0, 1, 2], None; "", "_2", "_3", "_4"),
    zone_devices!(Kitchen, "kitchen", &[0, 1], None; "", "_2"),
    zone_devices!(LoungeLeft, "lounge_left", &[0, 1], Some(("light.lounge_left_downlights_zigbee", 3)); "_3", "_4", "_5", "_6"),
    zone_devices!(LoungeRight, "lounge_right", &[0, 1], None; "", "_2", "_3", "_4"),
    zone_devices!(Bedroom, "bedroom", &[2], None; "", "_2", "_8", "_9"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
    Kelvin(u16),
    RainBlue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    On { brightness: u8, color: Color },
    Off,
}

impl Action {
    const fn powered(self) -> bool {
        matches!(self, Self::On { .. })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Environment {
    sun_below: bool,
    lounge_lux: Option<f32>,
    rain: Option<f32>,
}

impl Environment {
    fn turn_on(self, zone: LightGroup, minute: u16) -> Option<Action> {
        const MORNING: u16 = 7 * 60;
        const EVENING: u16 = 18 * 60;
        const NIGHT: u16 = 22 * 60;
        let night = !(MORNING..NIGHT).contains(&minute);
        let white = Color::Kelvin;
        let (brightness, color) = match zone {
            LightGroup::Hall => {
                let blue = (MORNING..9 * 60).contains(&minute) && self.rain.is_some_and(|rain| rain > 40.0);
                (ramp(minute, 10, 80), if blue { Color::RainBlue } else { white(3000) })
            }
            LightGroup::Kitchen => (ramp(minute, 40, 90), white(3000)),
            LightGroup::Bedroom if self.sun_below && night => (3, white(2202)),
            LightGroup::Bedroom if self.sun_below => (25, white(2700)),
            LightGroup::LoungeLeft | LightGroup::LoungeRight
                if self.sun_below || self.lounge_lux.is_some_and(|lux| lux < 30.0) =>
            {
                match (night, minute >= EVENING) {
                    (true, _) => (15, white(2700)),
                    (false, true) => (35, white(2700)),
                    (false, false) => (60, white(3000)),
                }
            }
            LightGroup::Bedroom | LightGroup::LoungeLeft | LightGroup::LoungeRight | LightGroup::Spare => return None,
        };
        Some(Action::On { brightness, color })
    }
}

fn ramp(minute: u16, low: u8, high: u8) -> u8 {
    let elapsed = minute.saturating_sub(7 * 60).min((22 * 60u16).saturating_sub(minute)).min(3 * 60);
    let range = u16::from(high - low);
    low + ((range * elapsed + 90) / 180) as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    Occupied(Instant),
    Confirmed(Instant),
    Anticipated(Instant),
    Empty,
    Unknown,
}

fn readings(
    frame: &Frame,
    origin: Vec2,
    since: Instant,
    now: Instant,
    bedroom_open: bool,
) -> [(Reading, Option<Detection>); 5] {
    let mut occupied = [None; 5];
    for (track, &(seen, detection)) in frame.tracks.iter().zip(&frame.seen) {
        if now.saturating_duration_since(seen) < STALE
            && let Some(zone) = LightGroup::locate(origin + track.position * vec2(1.0, -1.0))
        {
            let last = &mut occupied[zone as usize];
            if last.is_none_or(|(previous, _)| seen > previous) {
                *last = Some((seen, detection));
            }
        }
    }
    let mut readings = ZONES.map(|zone| match occupied[zone as usize] {
        Some((seen, detection)) if seen >= since => (Reading::Occupied(seen), Some(detection)),
        None if zone.devices().coverage.iter().all(|&source| frame.coverage[source].known(now)) => {
            (Reading::Empty, None)
        }
        // Positions from before this HA connection aren't an entry or vacancy.
        Some(_) | None => (Reading::Unknown, None),
    });
    let zone_at = |point| LightGroup::locate(origin + point * vec2(1.0, -1.0));
    for item in &frame.confirmed {
        if let Some(zone) = zone_at(item.detection.position)
            && zone_at(item.previous) == Some(zone)
            && matches!(readings[zone as usize].0, Reading::Occupied(at) if at == item.seen)
        {
            readings[zone as usize] = (Reading::Confirmed(item.seen), Some(item.detection));
        }
    }
    let world = |point| origin + point * vec2(1.0, -1.0);
    for &(seen, detection, previous) in &frame.anticipated {
        if seen >= since
            && now.saturating_duration_since(seen) <= Duration::from_millis(300)
            && let Some(zone) = predicted_zone(world(previous), world(detection.position), bedroom_open)
            && !matches!(readings[zone as usize].0, Reading::Occupied(_) | Reading::Confirmed(_))
        {
            readings[zone as usize] = (Reading::Anticipated(seen), Some(detection));
        }
    }
    readings
}

// Only use forecasts through openings when deciding to switch on a different room.
fn predicted_zone(from: Vec2, to: Vec2, bedroom_open: bool) -> Option<LightGroup> {
    let crosses = |axis: usize, boundary: f32, span: [f32; 2]| {
        let progress = (boundary - from[axis]) / (to[axis] - from[axis]);
        (0.0..=1.0).contains(&progress) && (span[0]..=span[1]).contains(&from.lerp(to, progress)[1 - axis])
    };
    let allowed = match (RoomId::at(from)?, RoomId::at(to)?) {
        (RoomId::Hall, RoomId::Bedroom) | (RoomId::Bedroom, RoomId::Hall) => {
            bedroom_open && crosses(0, 3.60, [0.10, 0.72])
        }
        (RoomId::Hall, RoomId::Lounge) | (RoomId::Lounge, RoomId::Hall) => crosses(1, -0.05, [-0.78, 0.18]),
        (RoomId::Kitchen, RoomId::Lounge) | (RoomId::Lounge, RoomId::Kitchen) => crosses(1, -0.05, [-5.10, -3.10]),
        _ => false,
    };
    allowed.then(|| LightGroup::locate(to)).flatten()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Manual {
    #[default]
    Auto,
    Off,
    OnUntil(Instant),
}

#[derive(Clone, Copy, Debug)]
struct Attempt {
    action: Action,
    retry_at: Option<Instant>,
}

impl Attempt {
    fn due(self, action: Action, now: Instant) -> bool {
        self.action == action && self.retry_at.is_some_and(|at| now >= at)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Visit {
    first_hit: Option<Instant>,
    absent_since: Option<Instant>,
    occupied: bool,
    managed: bool,
    manual: Manual,
    manual_at: Option<Instant>,
    scene: Option<Action>,
    attempt: Option<Attempt>,
}

impl Visit {
    fn manual(&mut self, powered: bool, now: Instant) {
        if self.manual_at.is_some_and(|at| at > now) {
            return;
        }
        self.manual_at = Some(now);
        self.manual = if powered { Manual::OnUntil(now + MANUAL_ON) } else { Manual::Off };
        self.managed = powered;
        self.attempt = None;
        if !powered {
            self.absent_since = None;
        }
    }

    fn reconnect(&mut self) {
        *self = Self { manual: self.manual, manual_at: self.manual_at, managed: self.managed, ..Self::default() };
    }

    /// Update confidence, independent of whether Home Assistant currently accepts a command.
    fn desired(
        &mut self,
        reading: Reading,
        now: Instant,
        entry_scene: impl FnOnce() -> Option<Action>,
    ) -> Option<Action> {
        if matches!(self.manual, Manual::OnUntil(until) if now >= until) {
            self.manual = Manual::Auto;
        }
        if let Reading::Occupied(seen) | Reading::Confirmed(seen) | Reading::Anticipated(seen) = reading {
            self.absent_since = None;
            if !self.occupied
                && (matches!(reading, Reading::Confirmed(_) | Reading::Anticipated(_))
                    || seen.saturating_duration_since(*self.first_hit.get_or_insert(seen)) >= ARRIVAL)
            {
                self.occupied = true;
                self.scene = entry_scene();
                self.attempt = None;
            }
            return self.scene.filter(|_| self.occupied && self.manual == Manual::Auto);
        }
        self.first_hit = None;
        if reading == Reading::Unknown {
            self.absent_since = None;
            return None;
        }
        let elapsed = now.saturating_duration_since(*self.absent_since.get_or_insert(now));
        if elapsed >= DEPARTURE {
            self.occupied = false;
            self.scene = None;
            if self.manual == Manual::Off && elapsed >= MANUAL_OFF_VACANCY {
                self.manual = Manual::Auto;
            }
            return (self.managed && self.manual == Manual::Auto).then_some(Action::Off);
        }
        None
    }

    fn drive(&mut self, action: Action, actual: Option<bool>, now: Instant) -> Option<Action> {
        let on = action.powered();
        let acknowledged = actual == Some(on);
        if acknowledged {
            self.managed &= on;
            self.attempt = self.attempt.filter(|attempt| attempt.action == action);
        } else if on && actual.is_none() && self.attempt.is_none() {
            // A missing light is not evidence it needs to be turned on.
            return None;
        }
        if let Some(retry) = self.attempt.as_mut().filter(|attempt| attempt.action == action) {
            if !retry.due(action, now) {
                return None;
            }
            retry.retry_at = None;
        } else if !acknowledged {
            self.managed |= on;
            self.attempt = Some(Attempt { action, retry_at: Some(now + RETRY) });
        }
        (!acknowledged).then_some(action)
    }
}

#[cfg(test)]
mod tests;
