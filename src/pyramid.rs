//! Build coarse levels from occupied chunks without modifying native data.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::TryStreamExt;
use icechunk::{
    Store,
    diff::Diff,
    format::Path,
    repository::{RepositoryErrorKind, VersionInfo},
    session::SessionErrorKind,
    storage::StorageErrorKind,
};

use crate::{
    Error, Level, Reduction, Result, SnapshotId, Window, World, Zone,
    chunks::{self, SIDE},
    metadata::{self, ArrayPath, Layer},
};

type Coordinates = BTreeSet<(usize, usize)>;
type Changes = BTreeMap<u8, Coordinates>;

/// A north-first raster and the native data it represents.
#[derive(Debug)]
pub struct Overview {
    /// Native snapshot used by the last rebuild or refresh that updated this overview.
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
    /// After native edits, call [`Self::refresh_overviews`] or rebuild again.
    pub async fn rebuild_overviews(&self, layer: &str, reduction: Reduction) -> Result<SnapshotId> {
        self.build_overviews(layer, reduction, false).await
    }

    /// Refresh the coarser levels of a layer after editing native cells.
    ///
    /// Uses Icechunk history to recompute only affected chunks. With no edits
    /// to this layer, returns the current head and keeps the original source
    /// snapshot. Otherwise, all levels record the same new source in one commit.
    ///
    /// Falls back to a [full rebuild](Self::rebuild_overviews) on the first
    /// refresh, a different reduction, pruned history or external changes to
    /// the derived data. As for a full rebuild, unknown metadata is rejected.
    pub async fn refresh_overviews(&self, layer: &str, reduction: Reduction) -> Result<SnapshotId> {
        self.build_overviews(layer, reduction, true).await
    }

    async fn build_overviews(
        &self,
        layer: &str,
        reduction: Reduction,
        incremental: bool,
    ) -> Result<SnapshotId> {
        // Edits that others save meanwhile are kept. They are newer than the
        // recorded source, so the next refresh covers them.
        let mut tries = 0;
        loop {
            let store = self.writer().await?;
            let message = self
                .stage_overviews(&store, layer, reduction, incremental)
                .await?;
            if let Some(id) = self.save(&store, &message, &mut tries).await? {
                return Ok(id);
            }
        }
    }

    async fn stage_overviews(
        &self,
        store: &Store,
        layer: &str,
        reduction: Reduction,
        incremental: bool,
    ) -> Result<String> {
        let source = store.session().read().await.snapshot_id().clone();
        let info = metadata::layer(store, layer).await?;
        let (first, _) = info.native.parent().ok_or(Error::NoOverview(info.native))?;
        let mut changes = None;
        if incremental {
            // A Grid62 build writes every level of all 62 zones together. The
            // history check below invalidates this anchor on any metadata edit.
            match info.provenance(store, Zone::new(1)?, first).await {
                Ok((previous, method)) if method == reduction => {
                    changes = self
                        .changed_chunks(layer, &info, &previous, &source)
                        .await?;
                }
                Ok(_) | Err(Error::NoLevel(..)) => (),
                Err(e) => return Err(e),
            }
        }
        let message = build_message(layer, &source);
        if changes.as_ref().is_some_and(BTreeMap::is_empty) {
            return Ok(message);
        }

        for id in 1..=62 {
            let zone = Zone::new(id)?;
            let mut level = info.native;
            let mut fine = info.array(store, zone, level).await?;
            let mut pending = match &mut changes {
                None => coordinates(store, &fine).await?,
                Some(by_zone) => by_zone.remove(&id).unwrap_or_default(),
            };
            while let Some((parent, factor)) = level.parent() {
                let coarse = info
                    .prepare_overview(store, zone, parent, &source, reduction)
                    .await?;
                let mut obsolete = if changes.is_none() {
                    coordinates(store, &coarse).await?
                } else {
                    Coordinates::new()
                };
                // Each input chunk maps wholly into one output chunk. Combine
                // siblings before writing so each output chunk is written once.
                let mut groups = BTreeMap::new();
                for (r, c) in pending {
                    groups
                        .entry((r / factor, c / factor))
                        .or_insert_with(Vec::new)
                        .push(tile(zone, level, r, c)?);
                }
                pending = Coordinates::new();
                for ((r, c), children) in groups {
                    // Both factors divide SIDE, so each child owns a disjoint
                    // rectangle. For a single edit, patch that rectangle directly.
                    if changes.is_some()
                        && let [child] = children.as_slice()
                    {
                        let values = chunks::read(store, &fine, *child).await?;
                        let (part, block) = child.overview(&values, reduction)?;
                        chunks::write(store, &coarse, part, &block).await?;
                        pending.insert((r, c));
                        continue;
                    }
                    let output = tile(zone, parent, r, c)?;
                    let mut cells = if changes.is_some() {
                        chunks::read(store, &coarse, output).await?
                    } else {
                        vec![f32::NAN; output.rows() * output.cols()]
                    };
                    for child in children {
                        let values = chunks::read(store, &fine, child).await?;
                        let (part, block) = child.overview(&values, reduction)?;
                        for (i, row) in block.chunks_exact(part.cols()).enumerate() {
                            let start = (part.row() - output.row() + i) * output.cols()
                                + (part.col() - output.col());
                            cells[start..start + part.cols()].copy_from_slice(row);
                        }
                    }
                    // During refresh, propagate deletions too. chunks::write
                    // removes a chunk once its last valid cell disappears.
                    if changes.is_some() || cells.iter().any(|v| !v.is_nan()) {
                        chunks::write(store, &coarse, output, &cells).await?;
                        pending.insert((r, c));
                        obsolete.remove(&(r, c));
                    }
                }
                for (r, c) in obsolete {
                    count!(deletes);
                    store.delete(&format!("{}/c/{r}/{c}", coarse.key)).await?;
                }
                fine = coarse;
                level = parent;
            }
        }
        Ok(message)
    }

    // None requires a full rebuild. An empty map means this layer is current.
    async fn changed_chunks(
        &self,
        layer: &str,
        info: &Layer<'_>,
        previous: &SnapshotId,
        source: &SnapshotId,
    ) -> Result<Option<Changes>> {
        let repo = self.repository();
        let head = VersionInfo::SnapshotId(source.clone());
        let mut ancestors = std::pin::pin!(repo.ancestry(&head).await?);
        let message = build_message(layer, previous);
        let mut build = None;
        loop {
            let Some(snap) = ancestors.try_next().await? else {
                return Ok(None);
            };
            if snap.id == *previous {
                break;
            }
            // Icechunk may omit missing logs of expired ancestors from a diff.
            if !snap.pruned_ancestor_tx_logs.is_empty() {
                return Ok(None);
            }
            if build.is_none() && snap.message == message {
                build = snap.parent_id.map(|parent| (parent, snap.id));
            }
        }
        let Some((parent, build)) = build else {
            return Ok(None);
        };
        // Skip the build itself. Its own writes to every overview must not mask
        // a later, independent modification of derived data. Edits saved while
        // it ran come between its source and its parent.
        let mut changes = Changes::new();
        for (from, to) in [(previous, &parent), (&build, source)] {
            if from == to {
                continue;
            }
            let Some(more) = self.changed_between(layer, info, from, to).await? else {
                return Ok(None);
            };
            for (zone, chunks) in more {
                changes.entry(zone).or_default().extend(chunks);
            }
        }
        Ok(Some(changes))
    }

    async fn changed_between(
        &self,
        layer: &str,
        info: &Layer<'_>,
        from: &SnapshotId,
        to: &SnapshotId,
    ) -> Result<Option<Changes>> {
        let [from, to] = [from, to].map(|id| VersionInfo::SnapshotId(id.clone()));
        let mut diff = match self.repository().diff(&from, &to).await {
            Ok(diff) => diff,
            Err(e)
                if matches!(
                    e.kind,
                    SessionErrorKind::BadSnapshotChainForDiff
                        | SessionErrorKind::RepositoryError(
                            RepositoryErrorKind::SnapshotNotFound { .. }
                                | RepositoryErrorKind::StorageError(
                                    StorageErrorKind::ObjectNotFound
                                )
                        )
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        // Applications may also store groups like /app/height in this repository.
        // Only /layers/{layer} and /{zone}/{layer} belong to the raster.
        let mut roots = BTreeSet::from(["layers".to_owned()]);
        for id in 1..=62 {
            roots.insert(Zone::new(id)?.to_string());
        }
        let belongs = |path: &Path| {
            let mut parts = path.buf().as_str().split('/').skip(1);
            let root = parts.next().unwrap_or_default();
            parts.next() == Some(layer) && roots.contains(root)
        };
        if !diff.moved_nodes.is_empty()
            || diff
                .new_groups
                .iter()
                .chain(&diff.new_arrays)
                .chain(&diff.deleted_groups)
                .chain(&diff.deleted_arrays)
                .chain(&diff.updated_groups)
                .chain(&diff.updated_arrays)
                .any(belongs)
        {
            return Ok(None);
        }
        let changes = take_native_chunks(&mut diff, info)?;
        if diff.updated_chunks.keys().any(belongs) {
            return Ok(None);
        }
        Ok(Some(changes))
    }

    /// Read a stored overview at a fixed snapshot. The returned source ID
    /// identifies the native data it represents, even after later native edits.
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

    /// List the stored chunks a window touches at a fixed snapshot, without
    /// reading raster data.
    ///
    /// The window selects the zone and either the native resolution or a stored
    /// overview. Make it as large as [`Zone::shape`] to list the whole zone.
    /// Addresses are `[row, column]` in the chunk grid, as in
    /// [`ChunkPart::chunk`](crate::ChunkPart::chunk), and run in row-major order.
    ///
    /// A listed chunk is present in storage. That does not mean it holds a
    /// measurement, since another Zarr writer can store a chunk of fill values
    /// alone. Grid62 deletes a chunk once its last value is cleared, so it is
    /// then absent here. Cells in absent chunks read as NaN.
    ///
    /// Icechunk reads the snapshot and the manifests of this one array, and
    /// keeps both in its cache. The cost grows with the number of chunks stored
    /// in the zone, whatever the size of the window.
    ///
    /// # Example
    ///
    /// Find the parts of a window that have no data yet.
    ///
    /// ```
    /// # use grid62::{Level, Window, World, Zone, icechunk::{self, Repository}};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let storage = icechunk::new_in_memory_storage().await?;
    /// # let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    /// # let world = World::create(repo).await?;
    /// # world.create_layer("elevation", Level::M1, "m").await?;
    /// # let window = Window::new(Zone::new(10)?, Level::M1, 999, 999, 2, 2)?;
    /// # let snapshot = world.write("elevation", window, &[0., 0., 0., f32::NAN]).await?;
    /// let stored = world.stored_chunks_at(&snapshot, "elevation", window).await?;
    /// let absent: Vec<_> = window
    ///     .chunks()
    ///     .filter(|part| !stored.contains(&part.chunk))
    ///     .collect();
    /// assert_eq!(absent.len(), 1);
    /// assert_eq!(absent[0].chunk, [1, 1]);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn stored_chunks_at(
        &self,
        id: &SnapshotId,
        layer: &str,
        window: Window,
    ) -> Result<Vec<[usize; 2]>> {
        let store = self.reader(id).await?;
        let info = metadata::layer(&store, layer).await?;
        let (zone, level) = (window.zone(), window.level());
        if level != info.native {
            info.provenance(&store, zone, level).await?;
        }
        let array = info.array(&store, zone, level).await?;
        let [rows, cols] = window.chunk_ranges();
        Ok(coordinates(&store, &array)
            .await?
            .into_iter()
            .filter(|(r, c)| rows.contains(r) && cols.contains(c))
            .map(|(r, c)| [r, c])
            .collect())
    }
}

fn build_message(layer: &str, source: &SnapshotId) -> String {
    format!("Rebuild {layer} overviews from {source}")
}

// Leave derived chunks in the diff. Only overview refresh needs to inspect them.
pub(crate) fn take_native_chunks(diff: &mut Diff, info: &Layer<'_>) -> Result<Changes> {
    let mut changes = Changes::new();
    for id in 1..=62 {
        let zone = Zone::new(id)?;
        let array = info.path(zone, info.native);
        let path = array_path(&array)?;
        // A replaced or relocated array can change cells without a chunk edit.
        if diff.new_arrays.contains(&path)
            || diff.deleted_arrays.contains(&path)
            || diff.updated_arrays.contains(&path)
            || diff
                .moved_nodes
                .iter()
                .any(|m| path.starts_with(&m.from) || path.starts_with(&m.to))
        {
            return Err(Error::Incompatible(array.key));
        }
        if let Some(coords) = diff.updated_chunks.remove(&path) {
            let [height, width] = zone.shape(info.native);
            for coord in coords {
                let &[r, c] = coord.0.as_slice() else {
                    return Err(Error::Incompatible(array.key));
                };
                let (r, c) = (r as usize, c as usize);
                if r >= height.div_ceil(SIDE) || c >= width.div_ceil(SIDE) {
                    return Err(Error::Incompatible(array.key));
                }
                changes.entry(id).or_default().insert((r, c));
            }
        }
    }
    Ok(changes)
}

pub(crate) fn tile(zone: Zone, level: Level, r: usize, c: usize) -> Result<Window> {
    Ok(Window::at_chunk(zone, level, [r, c])?)
}

fn array_path(array: &ArrayPath) -> Result<Path> {
    Path::try_from(format!("/{}", array.key).as_str())
        .map_err(|_| Error::Incompatible(array.key.clone()))
}

// The index lives in memory for one zone and level. Pixel buffers are per chunk.
async fn coordinates(store: &Store, array: &ArrayPath) -> Result<Coordinates> {
    let path = array_path(array)?;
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
