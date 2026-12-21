//! Verify storage directly through Icechunk, independently of the Grid62 reader.

use std::sync::Arc;

use grid62::{DataType, Error, Level, Patch, Window, World, Zone};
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
async fn create_layer_preserves_nodes_with_implicit_parents() -> Result<()> {
    let (world, store) = setup().await?;
    let level_key = "10/height/1m/zarr.json";
    let array_key = "01/cover/1km/cover/zarr.json";
    let group = r#"{"zarr_format":3,"node_type":"group","attributes":{"survey":7}}"#;
    store.set(level_key, group.into()).await?;
    store
        .set(array_key, store.get(ARRAY, &ByteRange::ALL).await?)
        .await?;
    let head = store
        .session()
        .write()
        .await
        .commit("Add nested nodes")
        .execute()
        .await?;
    let before = reader(&world).await?;

    for (name, level, key) in [
        ("height", Level::M1, level_key),
        ("cover", Level::Km1, array_key),
    ] {
        assert!(matches!(
            world.create_layer(name, level, "m").await,
            Err(Error::AlreadyExists(existing)) if existing == name
        ));
        assert_eq!(world.latest().await?, head);
        let after = reader(&world).await?;
        assert!(!after.exists(&format!("layers/{name}/zarr.json")).await?);
        assert_eq!(
            before.get(key, &ByteRange::ALL).await?,
            after.get(key, &ByteRange::ALL).await?
        );
    }
    Ok(())
}

#[tokio::test]
async fn layer_info_tracks_the_selected_snapshot_and_preserves_array_checks() -> Result<()> {
    let (world, store) = setup().await?;
    let before = world.latest().await?;
    let key = "layers/depth/zarr.json";
    let mut layer: Value = serde_json::from_slice(&store.get(key, &ByteRange::ALL).await?)?;
    let variable = &mut layer["attributes"]["utm:layer"]["variables"][0];
    variable["units"] = "cm".into();
    variable["data_type"] = "uint16".into();
    store.set(key, layer.to_string().into()).await?;
    let staged = World::layer_info_in(&store, "depth").await?;
    assert_eq!(staged.native, Level::Km1);
    assert_eq!(staged.data_type, DataType::UInt16);
    assert_eq!(staged.units, "cm");

    let after = store
        .session()
        .write()
        .await
        .commit("Update only the catalog")
        .execute()
        .await?;
    let original = world.layer_info_at(&before, "depth").await?;
    assert_eq!(original.data_type, DataType::Float32);
    assert_eq!(original.units, "m");
    assert_eq!(world.layer_info_at(&after, "depth").await?, staged);
    assert!(matches!(
        world.layer_info_at(&after, "missing").await,
        Err(Error::NoLayer(name)) if name == "missing"
    ));

    // This array still carries the original type and units.
    let cell = Window::new(Zone::new(1)?, Level::Km1, 0, 0, 1, 1)?;
    assert!(matches!(
        world.read_at(&after, "depth", cell).await,
        Err(Error::Incompatible(path)) if path == ARRAY
    ));
    Ok(())
}

#[tokio::test]
async fn layer_attributes_alone_do_not_identify_a_v3_group() -> Result<()> {
    let (_, store) = setup().await?;
    let key = "layers/depth/zarr.json";
    let mut layer: Value = serde_json::from_slice(&store.get(key, &ByteRange::ALL).await?)?;
    layer["zarr_format"] = 2.into();
    store.set(key, layer.to_string().into()).await?;
    assert!(matches!(
        World::layer_info_in(&store, "depth").await,
        Err(Error::Incompatible(path)) if path == key
    ));
    let window = Window::new(Zone::new(1)?, Level::Km1, 18_399, 799, 1, 1)?;
    let patch = Patch {
        layer: "depth",
        window,
        values: &[1.],
    };
    assert!(matches!(
        World::read_in(&store, "depth", window).await,
        Err(Error::Incompatible(path)) if path == key
    ));
    assert!(matches!(
        World::stage(&store, &[patch]).await,
        Err(Error::Incompatible(path)) if path == key
    ));
    assert!(!store.exists(CHUNK).await?);
    Ok(())
}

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
