//! Unit-output diffuse fields learned from pairs of traced lighting states.
use super::Renderer;
use crate::{
    protocol::{DeviceId, LightGroup},
    render::scene::Scene,
};
use isthmus::SurfaceHandle;
use isthmus_2d::prelude::*;
use std::array;

const GROUPS: usize = LightGroup::ALL.len();
const POSES: usize = 2;

pub(super) struct GroupFields {
    membership: Vec<Option<LightGroup>>,
    fields: [[Field; POSES]; GROUPS],
    next: [usize; GROUPS],
}

struct Field {
    surface: SurfaceHandle,
    image: Image,
    geometry: Option<u64>,
}

pub(super) struct Composition {
    pub reference: Image,
    pub terms: Vec<(Image, Vec3)>,
}

pub(super) struct Learning {
    pub before: Image,
    pub group: LightGroup,
    pub slot: usize,
    pub surface: SurfaceHandle,
    pub inverse_delta: Vec3,
}

impl GroupFields {
    pub fn new(gpu: &mut Renderer, scene: &Scene, size: [u32; 2]) -> Self {
        let membership = scene
            .light_sources()
            .map(|(object, _)| match object.device {
                Some(DeviceId::Light(group)) => Some(group),
                _ => None,
            })
            .collect();
        let fields = array::from_fn(|_| {
            array::from_fn(|_| {
                let (surface, image) = gpu.add_image_format(size, TextureFormat::Rgba16Float);
                Field { surface, image, geometry: None }
            })
        });
        Self { membership, fields, next: [0; GROUPS] }
    }

    pub fn compose(&self, geometry: u64, reference: &Image, old: &[Vec3], new: &[Vec3]) -> Option<Composition> {
        let mut terms = Vec::new();
        for (fields, delta) in self.fields.iter().zip(deltas(&self.membership, old, new)?) {
            if delta == Vec3::ZERO {
                continue;
            }
            let field = fields.iter().find(|field| field.geometry == Some(geometry))?;
            terms.push((field.image.clone(), delta));
        }
        (!terms.is_empty()).then(|| Composition { reference: reference.clone(), terms })
    }

    pub fn learn(&self, geometry: u64, before: &Image, old: &[Vec3], new: &[Vec3]) -> Option<Learning> {
        let deltas = deltas(&self.membership, old, new)?;
        let mut changed = LightGroup::ALL.into_iter().zip(deltas).filter(|(_, delta)| *delta != Vec3::ZERO);
        let (group, delta) = changed.next()?;
        // A small brightness step can lose too much precision in an RGBA16F difference.
        let fields = &self.fields[group as usize];
        if changed.next().is_some()
            || delta.abs().min_element() < 0.25
            || fields.iter().any(|field| field.geometry == Some(geometry))
        {
            return None;
        }
        let slot = self.next[group as usize];
        Some(Learning {
            before: before.clone(),
            group,
            slot,
            surface: fields[slot].surface,
            inverse_delta: delta.recip(),
        })
    }

    pub const fn remember(&mut self, group: LightGroup, slot: usize, geometry: u64) {
        self.fields[group as usize][slot].geometry = Some(geometry);
        self.next[group as usize] = (slot + 1) % POSES;
    }

    pub fn clear(&mut self) {
        for field in self.fields.iter_mut().flatten() {
            field.geometry = None;
        }
        self.next = [0; GROUPS];
    }
}

fn deltas(membership: &[Option<LightGroup>], old: &[Vec3], new: &[Vec3]) -> Option<[Vec3; GROUPS]> {
    if membership.len() != old.len() || old.len() != new.len() {
        return None;
    }
    let mut changes = [None; GROUPS];
    for ((group, &old), &new) in membership.iter().zip(old).zip(new) {
        let delta = new - old;
        if let Some(group) = group {
            let previous = changes[*group as usize].get_or_insert(delta);
            if (*previous - delta).abs().max_element() > 0.000_01 {
                return None;
            }
        } else if delta != Vec3::ZERO {
            return None;
        }
    }
    Some(changes.map(Option::unwrap_or_default))
}

#[cfg(test)]
mod tests {
    use super::*;
    use LightGroup::{Hall, Kitchen};

    #[test]
    fn group_fields_require_uniform_changes_across_fixtures() {
        let membership = [None, Some(Kitchen), Some(Kitchen), Some(Hall)];
        let dark = [Vec3::ZERO; 4];
        let target = [Vec3::ZERO, Vec3::X, Vec3::X, Vec3::Y];
        let changes = deltas(&membership, &dark, &target).unwrap();
        assert_eq!(changes[Kitchen as usize], Vec3::X);
        assert_eq!(changes[Hall as usize], Vec3::Y);
        assert!(deltas(&membership, &dark, &[Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::ZERO]).is_none());
        assert!(deltas(&membership, &dark, &[Vec3::X, Vec3::X, Vec3::X, Vec3::Y]).is_none());
    }
}
