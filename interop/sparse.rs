//! Sparse subset reads with zarrs_icechunk 0.5.1 and Icechunk 2.2.2.

use std::{env, fs, path::PathBuf, sync::Arc};

use grid62::{
    Level::Km1,
    Window, World, Zone,
    icechunk::{self, Repository, Store, repository::VersionInfo},
};
use tokio::sync::RwLock;
use zarrs::{
    array::Array,
    storage::{
        AsyncMaybeBytesIterator, AsyncReadableStorageTraits, MaybeBytes, StorageError, StoreKey,
        byte_range::ByteRangeIterator,
    },
};
use zarrs_icechunk::AsyncIcechunkStore;

// The adapter reports a missing key *inside* the stream of range results.
// zarrs expects None for the entire stream. Check the index of the same
// immutable snapshot, so only absent keys can become fill. Present chunks
// still use the adapter's actual range reads and zarrs' own decoder.
struct SparseReader(AsyncIcechunkStore);

impl SparseReader {
    async fn exists(&self, key: &StoreKey) -> Result<bool, StorageError> {
        Store::from_session(self.0.session())
            .await
            .exists(key.as_str())
            .await
            .map_err(|err| StorageError::Other(err.to_string()))
    }
}

#[async_trait::async_trait]
impl AsyncReadableStorageTraits for SparseReader {
    async fn get(&self, key: &StoreKey) -> Result<MaybeBytes, StorageError> {
        self.0.get(key).await
    }

    async fn get_partial_many<'a>(
        &'a self,
        key: &StoreKey,
        ranges: ByteRangeIterator<'a>,
    ) -> Result<AsyncMaybeBytesIterator<'a>, StorageError> {
        if !self.exists(key).await? {
            return Ok(None);
        }
        self.0.get_partial_many(key, ranges).await
    }

    async fn size_key(&self, key: &StoreKey) -> Result<Option<u64>, StorageError> {
        if !self.exists(key).await? {
            return Ok(None);
        }
        self.0.size_key(key).await
    }

    fn supports_get_partial(&self) -> bool {
        self.0.supports_get_partial()
    }
}

#[tokio::test]
async fn subset_across_a_sparse_chunk_boundary() -> Result<(), Box<dyn std::error::Error>> {
    // A separate reader can open the same snapshots with a newer Icechunk.
    // Keep normal test runs in memory and never reuse an existing directory.
    let output = env::var_os("GRID62_INTEROP_DIR").map(PathBuf::from);
    let storage = if let Some(dir) = &output {
        fs::create_dir(dir)?;
        icechunk::new_local_filesystem_storage(&dir.join("icechunk")).await?
    } else {
        icechunk::new_in_memory_storage().await?
    };
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    let empty = world.create_layer("height", Km1, "m").await?;
    // The first two samples sit in chunk [8, 0]. Row 9000 starts [9, 0].
    let edge = Window::new(Zone::new(32)?, Km1, 8999, 12, 1, 2)?;
    let imported = world.write("height", edge, &[0., -7.5]).await?;
    let cleared = world.write("height", edge, &[f32::NAN; 2]).await?;

    // Deliberately store invalid compressed data in the previously absent chunk.
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    store
        .set("32/height/1km/height/c/9/0", vec![1, 2, 3].into())
        .await?;
    let corrupt = store
        .session()
        .write()
        .await
        .commit("Invalid compressed bytes for readback test")
        .execute()
        .await?;

    for snapshot in [&empty, &imported, &cleared, &corrupt] {
        let session = world
            .repository()
            .readonly_session(&VersionInfo::SnapshotId(snapshot.clone()))
            .await?;
        let reader = Arc::new(SparseReader(AsyncIcechunkStore::new(session)));
        let array = Array::async_open(reader, "/32/height/1km/height").await?;
        let result = array
            .async_retrieve_array_subset::<Vec<f32>>(&[8999..9001, 12..14])
            .await;
        if snapshot == &corrupt {
            assert!(result.is_err(), "unreadable chunks must never become fill");
            continue;
        }
        let values = result?;
        assert_eq!(values.len(), 4);
        if snapshot == &imported {
            assert_eq!(&values[..2], &[0., -7.5]);
            assert!(values[2..].iter().all(|v| v.is_nan()));
        } else {
            assert!(values.iter().all(|v| v.is_nan()));
        }
    }
    if let Some(dir) = output {
        let snapshots = serde_json::json!({
            "empty": empty.to_string(),
            "imported": imported.to_string(),
            "cleared": cleared.to_string(),
            "corrupt": corrupt.to_string(),
        });
        serde_json::to_writer_pretty(
            fs::File::create_new(dir.join("snapshots.json"))?,
            &snapshots,
        )?;
    }
    Ok(())
}
