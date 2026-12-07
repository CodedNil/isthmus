//! The complete shader and drawing vocabulary for 2D consumers.
#[cfg(not(target_arch = "spirv"))]
pub use crate::Line;
pub use crate::{Corner, FragmentExt, Paint, Quad, Ramp, Rect, Sample, Sdf, Shape, Text, source_over, surface};
pub use isthmus::prelude::*;
