//! Build coarse levels from occupied chunks without modifying native data.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::TryStreamExt;
use icechunk::{Store, format::Path};

use crate::{
    Error, Level, Reduction, Result, SnapshotId, Window, World, Zone,
    chunks::{self, SIDE},
    metadata::{self, ArrayPath},
    world::commit,
};

/// A north-first raster and the native data it represents.
#[derive(Debug)]
pub struct Overview {
    /// Native snapshot at the start of the last rebuild.
    pub source: SnapshotId,
    /// Operation applied at every step of the resolution sequence.
    pub reduction: Reduction,
    /// Cells in row-major order, with NaN for missing data.
    pub values: Vec<f32>,
}

impl World {
    /// Rebuild every coarser level of one layer in a separate atomic commit.
    ///
    /// Reads all occupied native chunks. Each step reduces the preceding
    /// level, preserving fractional means in float32 even for integer inputs.
    /// Native edits do not update these arrays until the next rebuild.
    pub async fn rebuild_overviews(&self, layer: &str, reduction: Reduction) -> Result<SnapshotId> {
        let store = self.writer().await?;
        let source = store.session().read().await.snapshot_id().clone();
        let info = metadata::layer(&store, layer).await?;
        if info.native.parent().is_none() {
            return Err(Error::NoOverview(info.native));
        }

        for id in 1..=62 {
            let zone = Zone::new(id)?;
            let mut level = info.native;
            let mut fine = info.array(&store, zone, level).await?;
            let mut occupied = coordinates(&store, &fine).await?;
            while let Some((parent, factor)) = level.parent() {
                let coarse = info
                    .prepare_overview(&store, zone, parent, &source, reduction)
                    .await?;
                let mut obsolete = coordinates(&store, &coarse).await?;
                // Each input chunk maps wholly into one output chunk. Combine
                // siblings before writing so each output chunk is written once.
                let mut groups = BTreeMap::new();
                for (r, c) in occupied {
                    groups
                        .entry((r / factor, c / factor))
                        .or_insert_with(Vec::new)
                        .push(tile(zone, level, r, c)?);
                }
                occupied = BTreeSet::new();
                for ((r, c), children) in groups {
                    let output = tile(zone, parent, r, c)?;
                    let mut cells = vec![f32::NAN; output.rows() * output.cols()];
                    for child in children {
                        let values = chunks::read(&store, &fine, child).await?;
                        let (part, block) = child.overview(&values, reduction)?;
                        for (i, row) in block.chunks_exact(part.cols()).enumerate() {
                            let start = (part.row() - output.row() + i) * output.cols()
                                + (part.col() - output.col());
                            cells[start..start + part.cols()].copy_from_slice(row);
                        }
                    }
                    if cells.iter().any(|v| !v.is_nan()) {
                        chunks::write(&store, &coarse, output, &cells).await?;
                        occupied.insert((r, c));
                        obsolete.remove(&(r, c));
                    }
                }
                for (r, c) in obsolete {
                    store.delete(&format!("{}/c/{r}/{c}", coarse.key)).await?;
                }
                fine = coarse;
                level = parent;
            }
        }
        commit(&store, format!("Rebuild {layer} overviews from {source}")).await
    }

    /// Read a stored overview at a fixed snapshot. The returned source ID
    /// identifies the data used for the rebuild, even after later native edits.
    pub async fn read_overview_at(
        &self,
        id: &SnapshotId,
        layer: &str,
        window: Window,
    ) -> Result<Overview> {
        let store = self.reader(id).await?;
        let info = metadata::layer(&store, layer).await?;
        let (source, reduction) = info
            .provenance(&store, window.zone(), window.level())
            .await?;
        let path = info.array(&store, window.zone(), window.level()).await?;
        let values = chunks::read(&store, &path, window).await?;
        Ok(Overview {
            source,
            reduction,
            values,
        })
    }
}

fn tile(zone: Zone, level: Level, r: usize, c: usize) -> Result<Window> {
    let [height, width] = zone.shape(level);
    let row = r * SIDE;
    let col = c * SIDE;
    let rows = height.saturating_sub(row).min(SIDE);
    let cols = width.saturating_sub(col).min(SIDE);
    Ok(Window::new(zone, level, row, col, rows, cols)?)
}

// The index lives in memory for one zone and level. Pixel buffers are per chunk.
async fn coordinates(store: &Store, array: &ArrayPath) -> Result<BTreeSet<(usize, usize)>> {
    let path = Path::try_from(format!("/{}", array.key).as_str())
        .map_err(|_| Error::Incompatible(array.key.clone()))?;
    let session = store.session();
    let session = session.read().await;
    let mut coords = std::pin::pin!(session.chunk_coordinates(&path).await?);
    let mut result = BTreeSet::new();
    while let Some(coord) = coords.try_next().await? {
        let &[r, c] = coord.0.as_slice() else {
            return Err(Error::Incompatible(array.key.clone()));
        };
        result.insert((r as usize, c as usize));
    }
    Ok(result)
}
