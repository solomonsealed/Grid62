//! Read a Grid62 fixture with the stock Zarr adapter in a separate process, then
//! edit it with Grid62 on the same Icechunk release.

use std::{env, fs, path::PathBuf, sync::Arc};

use grid62::{Level::Km1, Window, World, Zone};
use icechunk::{
    Repository, format::SnapshotId, new_local_filesystem_storage, repository::VersionInfo,
};
use zarrs::{
    array::{Array, ArrayError},
    storage::{AsyncReadableStorageTraits, StoreKey, byte_range::ByteRange},
};
use zarrs_icechunk::AsyncIcechunkStore;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        env::var_os("GRID62_INTEROP_DIR").ok_or("set GRID62_INTEROP_DIR to the sparse fixture")?,
    );
    let snapshots: serde_json::Value =
        serde_json::from_reader(fs::File::open(dir.join("snapshots.json"))?)?;
    let storage = new_local_filesystem_storage(&dir.join("icechunk")).await?;
    let repo = Repository::open(storage).execute().await?;
    let south = StoreKey::new("32/height/1km/height/c/9/0")?;

    for phase in ["empty", "imported", "cleared", "corrupt"] {
        let id = snapshots[phase].as_str().ok_or("missing snapshot ID")?;
        let version = VersionInfo::SnapshotId(SnapshotId::try_from(id)?);
        let session = repo.readonly_session(&version).await?;
        let reader = Arc::new(AsyncIcechunkStore::new(session));

        // Probe the original adapter failure independently of Zarr's read strategy.
        // The southern chunk exists only in the deliberately corrupt snapshot.
        let ranges = [ByteRange::new(0..1), ByteRange::new(1..2)];
        let stream = reader
            .get_partial_many(&south, Box::new(ranges.into_iter()))
            .await?;
        assert_eq!(stream.is_some(), phase == "corrupt", "{phase} range lookup");

        let array = Array::async_open(reader.clone(), "/32/height/1km/height").await?;
        let result = array
            .async_retrieve_array_subset::<Vec<f32>>(&[8999..9001, 12..14])
            .await;
        if phase == "corrupt" {
            assert!(
                matches!(result, Err(ArrayError::CodecError(_))),
                "expected a decode failure, got {result:?}"
            );
        } else {
            let values = result?;
            assert_eq!(values.len(), 4);
            if phase == "imported" {
                assert_eq!(&values[..2], &[0., -7.5]);
                assert!(values[2..].iter().all(|v| v.is_nan()));
            } else {
                assert!(values.iter().all(|v| v.is_nan()));
            }
        }
        println!("Verified {phase} snapshot {id}");
    }

    let world = World::open(repo).await?;
    let window = Window::new(Zone::new(32)?, Km1, 8999, 12, 1, 2)?;
    let imported = snapshots["imported"]
        .as_str()
        .ok_or("missing snapshot ID")?;
    let imported = SnapshotId::try_from(imported)?;
    let values = world.read_at(&imported, "height", window).await?;
    assert_eq!(values, [0., -7.5]);
    world.write("height", window, &[1., 2.]).await?;
    assert_eq!(world.read("height", window).await?, [1., 2.]);
    println!("Edited the fixture with Grid62 on Icechunk 2.5.0");
    Ok(())
}
