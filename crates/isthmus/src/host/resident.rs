//! Data uploaded once and kept on the GPU, which draws reference instead of copying every frame.
use super::{
    buffer::{Buffer, Memory},
    error::RenderError,
};
use crate::ShaderData;
use ash::vk;
use core::{
    ops::{Deref, Range},
    slice,
};
use gpu_allocator::MemoryLocation;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

/// Marks a slice range that lives in the resident buffer rather than the frame's words.
pub const RESIDENT_FLAG: u32 = 1 << 31;

const DEVICE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::STORAGE_BUFFER.as_raw()
        | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS.as_raw()
        | vk::BufferUsageFlags::TRANSFER_DST.as_raw(),
);

/// The CPU mirror of every resident allocation, and the ranges written since the GPU copy was last updated.
#[derive(Default)]
pub struct ResidentStore {
    words: Vec<u32>,
    /// Where each live allocation's elements are on the host, mapped to its word offset and element size.
    allocations: HashMap<(usize, usize), (u32, usize)>,
    /// Word ranges written since the last upload.
    log: Vec<Range<usize>>,
    /// The GPU copy, in device memory.
    buffer: Option<Buffer>,
}

impl ResidentStore {
    /// The resident range for a slice, if it is exactly a live allocation of elements `words` long.
    pub fn find(&self, pointer: usize, len: usize, words: usize) -> Option<[u32; 2]> {
        let &(offset, size) = self.allocations.get(&(pointer, len))?;
        (size == words).then_some([offset | RESIDENT_FLAG, len as u32])
    }

    fn allocate(&mut self, words: usize) -> u32 {
        let offset = self.words.len();
        assert!(offset + words < RESIDENT_FLAG as usize, "resident data exceeds 8 GiB");
        self.words.resize(offset + words.max(1), 0);
        offset as u32
    }

    fn write<T: ShaderData>(&mut self, offset: usize, values: &[T]) {
        for (index, &value) in values.iter().enumerate() {
            value.write(&mut self.words, offset + index * T::WORDS);
        }
        self.log.push(offset..offset + values.len() * T::WORDS);
    }

    /// Makes the next frame upload everything again, as after the device is recreated.
    pub fn invalidate(&mut self) {
        self.buffer = None;
        self.log.clear();
    }

    /// Copies dirty words and retains retired buffers until the frame fence signals.
    pub fn record(
        &mut self,
        memory: &Rc<Memory>,
        cmd: vk::CommandBuffer,
        keep: &mut Vec<Buffer>,
    ) -> Result<super::heap::BufferBinding, RenderError> {
        let size = (self.words.len().max(1) * 4) as u64;
        let grow = self.buffer.as_ref().is_none_or(|buffer| buffer.size < size);
        if grow {
            if let Some(old) = self.buffer.take() {
                keep.push(old);
            }
            let limit = u64::from(memory.device.properties.limits.max_storage_buffer_range);
            if size > limit {
                return Err(RenderError::ResourceLimit { label: "isthmus resident", required: size, limit });
            }
            let capacity = size.next_power_of_two().max(1 << 16).min(limit);
            tracing::info!(megabytes = size >> 20, "resident data");
            self.buffer = Some(Buffer::with_location(memory, capacity, DEVICE, MemoryLocation::GpuOnly)?);
            self.log.clear();
            self.log.push(0..self.words.len());
        }
        let buffer = self.buffer.as_ref().unwrap();
        if !self.log.is_empty() {
            self.log.sort_unstable_by_key(|range| range.start);
            self.log.dedup_by(|next, previous| {
                if next.start > previous.end {
                    return false;
                }
                previous.end = previous.end.max(next.end);
                true
            });
            let staged: usize = self.log.iter().map(ExactSizeIterator::len).sum();
            if staged > 0 {
                let mut staging = Buffer::new(memory, (staged * 4) as u64, vk::BufferUsageFlags::TRANSFER_SRC)?;
                let mut regions = Vec::with_capacity(self.log.len());
                let mut at = 0;
                for range in &self.log {
                    staging.write(at * 4, bytemuck::cast_slice(&self.words[range.clone()]));
                    regions.push(
                        vk::BufferCopy::default()
                            .src_offset((at * 4) as u64)
                            .dst_offset((range.start * 4) as u64)
                            .size((range.len() * 4) as u64),
                    );
                    at += range.len();
                }
                let device = &memory.device.raw;
                let barrier = |src_stage, src_access, dst_stage, dst_access| {
                    let barrier = vk::MemoryBarrier2::default()
                        .src_stage_mask(src_stage)
                        .src_access_mask(src_access)
                        .dst_stage_mask(dst_stage)
                        .dst_access_mask(dst_access);
                    // SAFETY: the command buffer is recording and the barrier lives through the call.
                    unsafe {
                        device.cmd_pipeline_barrier2(
                            cmd,
                            &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&barrier)),
                        );
                    }
                };
                // Earlier frames may still be reading the ranges being replaced.
                barrier(
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::SHADER_STORAGE_READ,
                    vk::PipelineStageFlags2::COPY,
                    vk::AccessFlags2::TRANSFER_WRITE,
                );
                // SAFETY: both buffers are live and retained by the frame, and the regions lie inside them.
                unsafe {
                    device.cmd_copy_buffer(cmd, staging.raw, buffer.raw, &regions);
                }
                barrier(
                    vk::PipelineStageFlags2::COPY,
                    vk::AccessFlags2::TRANSFER_WRITE,
                    vk::PipelineStageFlags2::ALL_GRAPHICS,
                    vk::AccessFlags2::SHADER_STORAGE_READ,
                );
                keep.push(staging);
            }
            self.log.clear();
        }
        Ok(super::heap::BufferBinding { raw: buffer.raw, range: buffer.address_range() })
    }
}

/// GPU-resident elements referenced directly by captured slices.
pub struct Resident<T: ShaderData> {
    data: Vec<T>,
    offset: u32,
    store: Rc<RefCell<ResidentStore>>,
}

impl<T: ShaderData> Resident<T> {
    pub(super) fn new(store: &Rc<RefCell<ResidentStore>>, data: Vec<T>) -> Self {
        let mut shared = store.borrow_mut();
        let offset = shared.allocate(data.len() * T::WORDS);
        shared.write(offset as usize, &data);
        shared.allocations.insert((data.as_ptr() as usize, data.len()), (offset, T::WORDS));
        drop(shared);
        Self { data, offset, store: Rc::clone(store) }
    }

    /// Copies the new elements into an existing region. The next submitted frame sees the changes.
    ///
    /// Panics if the region is outside this allocation.
    pub fn overwrite(&mut self, start: usize, values: &[T]) {
        let end = start.checked_add(values.len()).filter(|&end| end <= self.data.len()).expect("resident range");
        if !values.is_empty() {
            self.update(start..end, |target| target.copy_from_slice(values));
        }
    }

    /// Rewrites `range` of the elements with `edit`; the GPU sees the change from the next submitted frame.
    pub fn update(&mut self, range: Range<usize>, edit: impl FnOnce(&mut [T])) {
        let range = range.start.min(self.data.len())..range.end.min(self.data.len());
        edit(&mut self.data[range.clone()]);
        let offset = self.offset as usize + range.start * T::WORDS;
        self.store.borrow_mut().write(offset, &self.data[range]);
    }
}

impl<T: ShaderData> Deref for Resident<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.data
    }
}

impl<T: ShaderData> Drop for Resident<T> {
    fn drop(&mut self) {
        // The words stay allocated; only the host identity is forgotten, so a new Vec at this address never aliases it.
        self.store.borrow_mut().allocations.remove(&(self.data.as_ptr() as usize, self.data.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glam::UVec2;

    #[test]
    fn overwrite_changes_the_cpu_mirror_and_only_marks_replaced_words() {
        let store = Rc::new(RefCell::new(ResidentStore::default()));
        let mut data = Resident::new(&store, vec![UVec2::ZERO; 4]);
        store.borrow_mut().log.clear();

        data.overwrite(1, &[UVec2::new(2, 3), UVec2::new(4, 5)]);
        data.overwrite(4, &[]);

        assert_eq!(&*data, &[UVec2::ZERO, UVec2::new(2, 3), UVec2::new(4, 5), UVec2::ZERO]);
        let store = store.borrow();
        assert_eq!(store.words, [0, 0, 2, 3, 4, 5, 0, 0]);
        assert_eq!(store.log.len(), 1);
        assert_eq!(store.log[0], 2..6);
    }
}
