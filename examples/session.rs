//! Commit a survey record and two raster edits with a single Icechunk writer.

use std::sync::Arc;

use grid62::{DataType, Level, Patch, Window, World, Zone, icechunk};
use tokio::sync::RwLock;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", Level::M1, "m").await?;
    let before = world
        .create_layer_with_type("cover", Level::M1, "1", DataType::UInt8)
        .await?;

    // An early return drops the only handle to the uncommitted session.
    let session = world.repository().writable_session("main").await?;
    let store = icechunk::Store::from_session(Arc::new(RwLock::new(session))).await;
    let window = Window::new(Zone::new(10)?, Level::M1, 4_120_999, 450_999, 1, 2)?;
    let patches = [
        Patch {
            layer: "height",
            window,
            values: &[42.5, 43.],
        },
        Patch {
            layer: "cover",
            window,
            values: &[1., 2.],
        },
    ];
    World::stage(&store, &patches).await?;
    let survey = r#"{"zarr_format":3,"node_type":"group","attributes":{"flight":7}}"#;
    store.set("survey/zarr.json", survey.into()).await?;

    assert_eq!(World::read_in(&store, "height", window).await?, [42.5, 43.]);
    assert_eq!(world.latest().await?, before);
    let after = store
        .session()
        .write()
        .await
        .commit("Flight 7")
        .execute()
        .await?;
    assert_eq!(world.read_at(&after, "cover", window).await?, [1., 2.]);
    println!("Published height, cover and survey together in {after}");
    Ok(())
}
