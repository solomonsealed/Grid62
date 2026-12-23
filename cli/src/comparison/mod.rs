//! The CLI uses the whole comparison pipeline. Each example imports just
//! the stages it exercises, so reading volumes does not require GeoTIFF support.

pub(crate) mod fixture;
pub(crate) mod raster;
pub(crate) mod regions;
pub(crate) mod sample;
pub(crate) mod totals;

pub(crate) const PREVIEW: &[u8] = include_bytes!("change.svg");
