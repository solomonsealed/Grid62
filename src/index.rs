//! Find the chunks that a snapshot stores or that a diff touches, without
//! reading raster data.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::TryStreamExt;
use icechunk::{Store, diff::Diff, format::Path};

use crate::{
    Error, Level, Result, SnapshotId, Window, World, Zone,
    chunks::SIDE,
    metadata::{self, ArrayPath, Layer},
    task::run,
};

/// Rows and columns in the chunk grid of one array.
pub(crate) type Coordinates = BTreeSet<(usize, usize)>;
/// Native chunks by zone number.
pub(crate) type Changes = BTreeMap<u8, Coordinates>;

impl World {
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
    /// # let repo = Repository::create(storage).execute().await?;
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

/// Take the changed native chunks of a layer out of a diff.
///
/// Derived chunks stay in it. Only overview refresh needs to inspect them.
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
pub(crate) async fn coordinates(store: &Store, array: &ArrayPath) -> Result<Coordinates> {
    let path = array_path(array)?;
    let (session, key) = (store.session(), array.key.clone());
    run(async move {
        let session = session.read().await;
        let mut coords = std::pin::pin!(session.chunk_coordinates(&path).await?);
        let mut result = BTreeSet::new();
        while let Some(coord) = coords.try_next().await? {
            let &[r, c] = coord.0.as_slice() else {
                return Err(Error::Incompatible(key));
            };
            result.insert((r as usize, c as usize));
        }
        Ok(result)
    })
    .await
}
