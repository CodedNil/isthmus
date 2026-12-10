//! The server's view of the home: the live snapshot sent to plans, and every Home Assistant light behind it.
use crate::protocol::{Light, LightGroup, Snapshot};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub(super) struct Home {
    pub snapshot: Snapshot,
    /// Every Home Assistant light by entity ID, including the bulbs inside each group.
    pub lights: BTreeMap<String, Light>,
    /// The Home Assistant entity behind each `LightGroup`.
    entities: [String; LightGroup::ALL.len()],
}

impl Home {
    /// An empty home whose groups use the entities that `LARES_LIGHT_MAP` names, or their defaults.
    pub fn new(aliases: &BTreeMap<String, String>) -> Self {
        let entities = LightGroup::ALL
            .map(|group| aliases.get(group.entity()).cloned().unwrap_or_else(|| group.entity().to_owned()));
        Self { snapshot: Snapshot::default(), lights: BTreeMap::new(), entities }
    }

    pub fn entity(&self, group: LightGroup) -> &str {
        &self.entities[group as usize]
    }

    pub fn group(&self, entity: &str) -> Option<LightGroup> {
        LightGroup::ALL.into_iter().find(|&group| self.entity(group) == entity)
    }

    /// Records a light's state, or its absence, returning whether the snapshot plans see changed.
    pub fn set_light(&mut self, entity: &str, light: Option<Light>) -> bool {
        if self.lights.get(entity) == light.as_ref() {
            return false;
        }
        match light {
            Some(light) => self.lights.insert(entity.to_owned(), light),
            None => self.lights.remove(entity),
        };
        let Some(group) = self.group(entity) else { return false };
        // A group only counts once Home Assistant reports whether it is on.
        let shown = self.lights.get(entity).filter(|light| light.level.is_some() || light.awaiting_brightness).cloned();
        let slot = &mut self.snapshot.lights[group as usize];
        let changed = *slot != shown;
        *slot = shown;
        changed
    }
}
