//! Locate native edits in sparse history, then compare the selected cells.

use futures_util::TryStreamExt;
use icechunk::{Store, repository::VersionInfo};

use crate::{
    Error, Result, SnapshotId, Window, World, Zone, chunks,
    metadata::{self, Layer},
    pyramid::{take_native_chunks, tile},
    task::run,
};

/// A change in one native cell of the requested zone.
///
/// Missing values, including cleared cells and integer fill codes, are `None`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellChange {
    /// Zero-based row in the zone array.
    pub row: usize,
    /// Zero-based column in the zone array.
    pub col: usize,
    /// Value at the first snapshot.
    pub before: Option<f32>,
    /// Value at the second snapshot.
    pub after: Option<f32>,
}

impl CellChange {
    /// Signed change in layer units (`after - before`), if both values exist.
    pub fn delta(&self) -> Option<f64> {
        Some(f64::from(self.after?) - f64::from(self.before?))
    }
}

impl World {
    async fn comparison<'a>(
        &self,
        before: &SnapshotId,
        after: &SnapshotId,
        layer: &'a str,
    ) -> Result<(Store, Store, Layer<'a>)> {
        let old = self.reader(before).await?;
        let new = self.reader(after).await?;
        let info = metadata::layer(&old, layer).await?;
        if info != metadata::layer(&new, layer).await? {
            return Err(Error::Incompatible(format!("layers/{layer}/zarr.json")));
        }
        Ok((old, new, info))
    }

    /// Locate native chunks touched between two snapshots without reading raster data.
    ///
    /// Windows are clipped to the array and ordered by zone, row and column.
    /// Rewrites, reversions and deletions all count. Overlap copies in adjacent
    /// zones appear independently. Other layers and derived levels are ignored.
    /// Use [`Self::cell_changes`] to check which values actually differ.
    ///
    /// Both snapshots must contain the layer with the same schema. Identical
    /// snapshots yield no windows. Otherwise `before` must be an ancestor of
    /// `after` with unpruned history between them.
    pub async fn changed_windows(
        &self,
        before: &SnapshotId,
        after: &SnapshotId,
        layer: &str,
    ) -> Result<Vec<Window>> {
        let (old, new, info) = self.comparison(before, after, layer).await?;
        if before == after {
            return Ok(Vec::new());
        }

        let (shared, start) = (self.0.clone(), before.clone());
        let end = VersionInfo::SnapshotId(after.clone());
        let mut diff = run(async move {
            // Icechunk can skip a missing transaction log for a pruned ancestor.
            // Refuse a potentially incomplete footprint.
            let mut ancestors = std::pin::pin!(shared.repository.ancestry(&end).await?);
            while let Some(snap) = ancestors.try_next().await? {
                if !snap.pruned_ancestor_tx_logs.is_empty() {
                    return Err(Error::Incompatible(format!(
                        "pruned history at {}",
                        snap.id
                    )));
                }
                if snap.parent_id.as_ref() == Some(&start) {
                    break;
                }
            }
            let start = VersionInfo::SnapshotId(start);
            Ok(shared.repository.diff(&start, &end).await?)
        })
        .await?;
        let mut windows = Vec::new();
        for (id, coords) in take_native_chunks(&mut diff, &info)? {
            let zone = Zone::new(id)?;
            info.array(&old, zone, info.native).await?;
            info.array(&new, zone, info.native).await?;
            for (row, col) in coords {
                windows.push(tile(zone, info.native, row, col)?);
            }
        }
        Ok(windows)
    }

    /// Compare a native window at two snapshots, in either order.
    ///
    /// Results follow row-major order and use absolute zone indexes. Two
    /// missing cells compare equal, as do positive and negative zero. Every
    /// other pair of unequal values yields a [`CellChange`].
    ///
    /// This reads the requested cells directly, even across branches or
    /// pruned history. Both snapshots must contain the same layer schema.
    /// Limit each window to one million cells, the area of one storage
    /// chunk. A window may cross chunk boundaries.
    pub async fn cell_changes(
        &self,
        before: &SnapshotId,
        after: &SnapshotId,
        layer: &str,
        window: Window,
    ) -> Result<Vec<CellChange>> {
        if window.rows() * window.cols() > chunks::SIDE * chunks::SIDE {
            return Err(Error::TooLarge);
        }
        let (old, new, info) = self.comparison(before, after, layer).await?;
        if window.level() != info.native {
            return Err(Error::NoLevel(layer.into(), window.level()));
        }
        let path = info.array(&old, window.zone(), info.native).await?;
        if before == after {
            return Ok(Vec::new());
        }
        info.array(&new, window.zone(), info.native).await?;
        let first = chunks::read(&old, &path, window).await?;
        let second = chunks::read(&new, &path, window).await?;
        let mut changes = Vec::new();
        for (index, (a, b)) in first.into_iter().zip(second).enumerate() {
            if a == b || (a.is_nan() && b.is_nan()) {
                continue;
            }
            changes.push(CellChange {
                row: window.row() + index / window.cols(),
                col: window.col() + index % window.cols(),
                before: (!a.is_nan()).then_some(a),
                after: (!b.is_nan()).then_some(b),
            });
        }
        Ok(changes)
    }
}
