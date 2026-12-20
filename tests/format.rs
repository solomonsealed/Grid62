//! Verify storage directly through Icechunk, independently of the Grid62 reader.

use std::sync::Arc;

use grid62::{Error, Level, Window, World, Zone};
use icechunk::{Repository, Store, format::ByteRange, repository::VersionInfo};
use serde_json::Value;
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn setup() -> Result<(World, Store)> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("depth", Level::Km1, "m").await?;
    let session = world.repository().writable_session("main").await?;
    Ok((
        world,
        Store::from_session(Arc::new(RwLock::new(session))).await,
    ))
}

async fn reader(world: &World) -> Result<Store> {
    let version = VersionInfo::SnapshotId(world.latest().await?);
    let session = world.repository().readonly_session(&version).await?;
    Ok(Store::from_session(Arc::new(RwLock::new(session))).await)
}

const ARRAY: &str = "01/depth/1km/depth/zarr.json";
const CHUNK: &str = "01/depth/1km/depth/c/18/0";

#[tokio::test]
async fn edge_chunks_are_padded_and_removed_when_cleared() -> Result<()> {
    let (world, _) = setup().await?;
    let cell = Window::new(Zone::new(1)?, Level::Km1, 18_399, 799, 1, 1)?;
    world.write("depth", cell, &[1.25]).await?;
    let snapshot = reader(&world).await?;
    let array: Value = serde_json::from_slice(&snapshot.get(ARRAY, &ByteRange::ALL).await?)?;
    assert_eq!(array["shape"], serde_json::json!([18_400, 800]));
    assert_eq!(array["attributes"]["proj:code"], "EPSG:32601");
    assert_eq!(array["attributes"]["units"], "m");
    let compressed = snapshot.get(CHUNK, &ByteRange::ALL).await?;
    let raw = zstd::bulk::decompress(&compressed, 4_000_000)?;
    assert_eq!(raw.len(), 4_000_000);
    let index = (399 * 1_000 + 799) * 4;
    assert_eq!(&raw[index..index + 4], &1.25_f32.to_le_bytes());

    world.write("depth", cell, &[f32::NAN]).await?;
    assert!(!reader(&world).await?.exists(CHUNK).await?);
    assert!(world.read("depth", cell).await?[0].is_nan());
    Ok(())
}

#[tokio::test]
async fn corrupt_data_cannot_be_mistaken_for_an_unwritten_chunk() -> Result<()> {
    let (world, store) = setup().await?;
    let cell = Window::new(Zone::new(1)?, Level::Km1, 18_399, 799, 1, 1)?;
    store
        .set(CHUNK, zstd::bulk::compress(&[0; 4], 1)?.into())
        .await?;
    let id = store
        .session()
        .write()
        .await
        .commit("Truncate chunk")
        .execute()
        .await?;
    assert!(matches!(
        world.read("depth", cell).await,
        Err(Error::Incompatible(_))
    ));
    assert!(world.write("depth", cell, &[0.0]).await.is_err());
    assert_eq!(world.latest().await?, id);
    Ok(())
}

#[tokio::test]
async fn an_unexpected_codec_is_rejected_before_writing() -> Result<()> {
    let (world, store) = setup().await?;
    let mut array: Value = serde_json::from_slice(&store.get(ARRAY, &ByteRange::ALL).await?)?;
    array["codecs"][1]["name"] = "blosc".into();
    store.set(ARRAY, array.to_string().into()).await?;
    let head = store
        .session()
        .write()
        .await
        .commit("Change codec")
        .execute()
        .await?;
    let cell = Window::new(Zone::new(1)?, Level::Km1, 18_399, 799, 1, 1)?;
    assert!(matches!(
        world.write("depth", cell, &[5.0]).await,
        Err(Error::Incompatible(_))
    ));
    assert_eq!(world.latest().await?, head);
    assert!(!reader(&world).await?.exists(CHUNK).await?);
    Ok(())
}
