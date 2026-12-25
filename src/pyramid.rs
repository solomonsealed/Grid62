//! Build coarse levels from occupied chunks without modifying native data.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::TryStreamExt;
use icechunk::{Store, format::Path, repository::VersionInfo};

use crate::{
    Error, Reduction, Result, SnapshotId, View, Window, World, Zone, chunks,
    commit::{history_changed, not_found},
    index::{Changes, Coordinates, coordinates, take_native_chunks, tile},
    metadata::{self, Layer},
    task::run,
};

/// A north-first raster and the native data it represents.
#[derive(Debug)]
pub struct Overview {
    /// Native snapshot used by the last rebuild or refresh that updated this overview.
    /// [`View::overview_status`] finds out whether native cells changed since.
    pub source: SnapshotId,
    /// Operation applied at every step of the resolution sequence.
    pub reduction: Reduction,
    /// Cells in row-major order, with NaN for missing data.
    pub values: Vec<f32>,
}

/// Whether the stored overviews of a layer match its native cells.
///
/// Returned by [`View::overview_status`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum OverviewStatus {
    /// No native cells were saved since the source of the overviews.
    Fresh,
    /// Native cells were saved since, so the overviews can show old values.
    Stale,
    /// The history does not tell, for example because snapshots were removed
    /// from it or another program changed the overviews.
    Unknown,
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
        let (shared, message) = (self.0.clone(), build_message(layer, previous));
        let (start, head) = (previous.clone(), VersionInfo::SnapshotId(source.clone()));
        let build = run(async move {
            let mut ancestors = std::pin::pin!(shared.repository.ancestry(&head).await?);
            let mut build = None;
            while let Some(snap) = ancestors.try_next().await? {
                if snap.id == start {
                    return Ok(build);
                }
                // Icechunk may omit missing logs of expired ancestors from a diff.
                if !snap.pruned_ancestor_tx_logs.is_empty() {
                    break;
                }
                if build.is_none() && snap.message == message {
                    build = snap.parent_id.map(|parent| (parent, snap.id));
                }
            }
            Ok(None)
        });
        let build = match build.await {
            // A view stays open after its snapshot left the history.
            Err(Error::Repository(e)) if not_found(&e.kind) => None,
            build => build?,
        };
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
        let shared = self.0.clone();
        let diff = run(async move { Ok(shared.repository.diff(&from, &to).await) });
        let mut diff = match diff.await? {
            Ok(diff) => diff,
            Err(e) if history_changed(&e) => return Ok(None),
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
        self.at(id).await?.read_overview(layer, window).await
    }
}

impl View {
    /// Check whether the stored overviews of a layer still match the native
    /// cells of this snapshot. The answer covers all levels and zones.
    ///
    /// Comparing [`Overview::source`] with [`id`](Self::id) cannot tell, because
    /// a build is saved as a snapshot of its own. This looks for native edits in
    /// the history between the two, including those saved while the build ran.
    /// Other layers and application data outside the groups of this layer do not
    /// count, unless a group or array was moved. An edit counts even if a later
    /// one undid it.
    ///
    /// Unless the answer is [`Fresh`](OverviewStatus::Fresh), read native cells,
    /// or call [`World::refresh_overviews`] and open the snapshot it returns.
    /// The check itself never writes.
    ///
    /// Reads do not run this check. It loads a small object for each snapshot
    /// saved since the source, so run it once per view.
    ///
    /// A layer without stored overviews returns [`Error::NoLevel`]. A 1 km layer
    /// has no coarser level and returns [`Error::NoOverview`]. Records that are
    /// damaged or differ between levels or zones return [`Error::Incompatible`],
    /// and so do attributes that another program added to an overview group.
    ///
    /// ```
    /// # use grid62::{Level, OverviewStatus, Reduction, Window, World, icechunk::{self, Repository}};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let storage = icechunk::new_in_memory_storage().await?;
    /// # let repo = Repository::create(storage).execute().await?;
    /// # let world = World::create(repo).await?;
    /// # world.create_layer("elevation", Level::M100, "m").await?;
    /// # let window = Window::at_point(-122.3, 47.6, Level::M100)?;
    /// # world.write("elevation", window, &[42.]).await?;
    /// let built = world.rebuild_overviews("elevation", Reduction::Mean).await?;
    /// let edited = world.write("elevation", window, &[43.]).await?;
    ///
    /// let status = world.at(&edited).await?.overview_status("elevation").await?;
    /// assert_eq!(status, OverviewStatus::Stale);
    /// let status = world.at(&built).await?.overview_status("elevation").await?;
    /// assert_eq!(status, OverviewStatus::Fresh);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn overview_status(&self, layer: &str) -> Result<OverviewStatus> {
        let info = metadata::layer(&self.store, layer).await?;
        let (source, _) = info.common_provenance(&self.store).await?;
        let world = World(self.shared.clone());
        let changes = world.changed_chunks(layer, &info, &source, self.id());
        Ok(match changes.await? {
            None => OverviewStatus::Unknown,
            Some(changes) if changes.is_empty() => OverviewStatus::Fresh,
            Some(_) => OverviewStatus::Stale,
        })
    }
}

fn build_message(layer: &str, source: &SnapshotId) -> String {
    format!("Rebuild {layer} overviews from {source}")
}
