//! Map-based room lighting policy. No device protocol or wall clock is needed to test it.

use super::radar::{Frame, STALE};
use crate::floor_plan::RoomId;
use std::time::Duration;
use tokio::time::Instant;

pub(super) mod ha;

const ARRIVAL: Duration = Duration::from_millis(350);
const DEPARTURE: Duration = Duration::from_secs(5);
const MANUAL_ON: Duration = Duration::from_hours(1);
const MANUAL_OFF_VACANCY: Duration = Duration::from_mins(10);
const RETRY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
    Hall,
    Kitchen,
    LoungeLeft,
    LoungeRight,
    Bedroom,
}

impl Zone {
    const ALL: [Self; 5] = [Self::Hall, Self::Kitchen, Self::LoungeLeft, Self::LoungeRight, Self::Bedroom];

    const fn group(self) -> &'static str {
        match self {
            Self::Hall => "light.hall_downlights",
            Self::Kitchen => "light.kitchen_downlights",
            Self::LoungeLeft => "light.lounge_left_downlights",
            Self::LoungeRight => "light.lounge_right_downlights",
            Self::Bedroom => "light.bedroom_downlights",
        }
    }

    const fn native_group(self) -> &'static str {
        if matches!(self, Self::LoungeLeft) { "light.lounge_left_downlights_zigbee" } else { self.group() }
    }

    /// Sensor coverage determines whether a missing map position is trustworthy.
    /// These indexes match `Sensor::ALL`. They are not Shelly occupancy zones.
    const fn coverage(self) -> &'static [usize] {
        match self {
            Self::Hall => &[0, 1, 2],
            Self::Kitchen | Self::LoungeLeft | Self::LoungeRight => &[0, 1],
            Self::Bedroom => &[2],
        }
    }

    fn locate(point: [f32; 2]) -> Option<Self> {
        match RoomId::at(point)? {
            RoomId::Hall => Some(Self::Hall),
            RoomId::Kitchen => Some(Self::Kitchen),
            RoomId::Lounge => Some(if point[0] >= RoomId::Lounge.footprint().position[0] {
                Self::LoungeLeft
            } else {
                Self::LoungeRight
            }),
            RoomId::Bedroom if !RoomId::bed_contains(point) => Some(Self::Bedroom),
            RoomId::Ensuite => Some(Self::Bedroom),
            RoomId::Bedroom
            | RoomId::EntranceStorage
            | RoomId::Storage
            | RoomId::Boiler
            | RoomId::Spare
            | RoomId::Bathroom => None,
        }
    }
}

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
    fn turn_on(self, zone: Zone, minute: u16) -> Option<Action> {
        const MORNING: u16 = 7 * 60;
        const EVENING: u16 = 18 * 60;
        const NIGHT: u16 = 22 * 60;
        let night = !(MORNING..NIGHT).contains(&minute);
        let at = |brightness, kelvin| Some(Action::On { brightness, color: Color::Kelvin(kelvin) });
        match zone {
            Zone::Hall if (MORNING..9 * 60).contains(&minute) && self.rain.is_some_and(|rain| rain > 40.0) => {
                Some(Action::On { brightness: ramp(minute, 10, 80), color: Color::RainBlue })
            }
            Zone::Hall => at(ramp(minute, 10, 80), 3000),
            Zone::Kitchen => at(ramp(minute, 40, 90), 3000),
            Zone::Bedroom if self.sun_below && night => at(3, 2202),
            Zone::Bedroom if self.sun_below => at(25, 2700),
            Zone::LoungeLeft | Zone::LoungeRight if self.sun_below || self.lounge_lux.is_some_and(|lux| lux < 30.0) => {
                let brightness = if night {
                    15
                } else if minute >= EVENING {
                    35
                } else {
                    60
                };
                at(brightness, if night || minute >= EVENING { 2700 } else { 3000 })
            }
            Zone::Bedroom | Zone::LoungeLeft | Zone::LoungeRight => None,
        }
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
    Empty,
    Unknown,
}

fn readings(frame: &Frame, origin: [f32; 2], now: Instant) -> [Reading; 5] {
    let mut occupied = [None; 5];
    for (track, &seen) in frame.tracks.iter().zip(&frame.seen) {
        let [x, y] = track.position;
        if now.saturating_duration_since(seen) < STALE
            && let Some(zone) = Zone::locate([x + origin[0], origin[1] - y])
        {
            let last = &mut occupied[zone as usize];
            *last = Some(last.map_or(seen, |previous: Instant| previous.max(seen)));
        }
    }
    Zone::ALL.map(|zone| {
        occupied[zone as usize].map_or_else(
            || {
                if zone.coverage().iter().all(|&source| frame.coverage[source].known(now)) {
                    Reading::Empty
                } else {
                    Reading::Unknown
                }
            },
            Reading::Occupied,
        )
    })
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
    next_at: Instant,
    retry: bool,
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

    const fn reset_evidence(&mut self) {
        self.first_hit = None;
        self.absent_since = None;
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
        match reading {
            Reading::Occupied(seen) => {
                self.absent_since = None;
                if !self.occupied {
                    let first = *self.first_hit.get_or_insert(seen);
                    if seen.saturating_duration_since(first) < ARRIVAL {
                        return None;
                    }
                    self.occupied = true;
                    self.scene = entry_scene();
                    self.attempt = None;
                }
                (self.manual == Manual::Auto).then_some(self.scene).flatten()
            }
            Reading::Empty => {
                self.first_hit = None;
                let elapsed = now.saturating_duration_since(*self.absent_since.get_or_insert(now));
                if elapsed < DEPARTURE {
                    return None;
                }
                self.occupied = false;
                self.scene = None;
                if self.manual == Manual::Off && elapsed >= MANUAL_OFF_VACANCY {
                    self.manual = Manual::Auto;
                }
                (self.manual == Manual::Auto && self.managed).then_some(Action::Off)
            }
            Reading::Unknown => {
                self.reset_evidence();
                None
            }
        }
    }

    fn drive(&mut self, action: Option<Action>, actual: Option<bool>, now: Instant) -> Option<(Action, bool)> {
        let action = action?;
        if actual == Some(action.powered()) {
            if action == Action::Off {
                self.managed = false;
            }
            if let Some(attempt) = &mut self.attempt {
                if attempt.action != action {
                    self.attempt = None;
                } else if now >= attempt.next_at {
                    attempt.retry = true;
                }
            }
            return None;
        }
        // An unavailable light is not evidence it needs to be turned on. We may
        // still retry off after managing it, when vacancy is positively known.
        if action.powered() && actual.is_none() && self.attempt.is_none() {
            return None;
        }
        if let Some(attempt) = self.attempt
            && attempt.action == action
        {
            if attempt.retry || now < attempt.next_at {
                return None;
            }
            self.attempt = Some(Attempt { retry: true, ..attempt });
            return Some((action, true));
        }
        self.managed |= action.powered();
        self.attempt = Some(Attempt { action, next_at: now + RETRY, retry: false });
        Some((action, false))
    }
}

#[cfg(test)]
mod tests;
