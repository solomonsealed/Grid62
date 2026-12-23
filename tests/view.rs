//! A view keeps reading its own snapshot.

use grid62::{
    DataType,
    Level::{Km1, M500},
    MosaicGrid, Reduction, View, Window, World, Zone, icechunk,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const LAYER: &str = "height";

// The answers of all six methods.
async fn answers(view: &View, area: Window, grid: &MosaicGrid) -> Result<String> {
    let coarse = Window::new(area.zone(), Km1, area.row() / 2, area.col() / 2, 2, 2)?;
    let overview = view.read_overview(LAYER, coarse).await?;
    let sampled = view.sample_overview(LAYER, Km1, grid).await?;
    Ok(format!(
        "{:?} {:?} {:?} {overview:?} {:?} {sampled:?}",
        view.layer_info(LAYER).await?,
        view.stored_chunks(LAYER, Window::at_chunk(area.zone(), M500, [5, 1])?)
            .await?,
        view.read(LAYER, area).await?,
        view.sample(LAYER, grid).await?,
    ))
}

#[tokio::test]
async fn a_view_stays_the_same_while_main_moves_on() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer(LAYER, M500, "m").await?;
    // The grid lies inside the area, near 60°N 12°E.
    let area = Window::new(Zone::new(32)?, M500, 5476, 1118, 8, 8)?;
    let grid = MosaicGrid::new(32632, [500., 0., 659_500., 0., -500., 6_661_500.], [4, 4])?;
    world.write(LAYER, area, &[1.; 64]).await?;
    let id = world.rebuild_overviews(LAYER, Reduction::Mean).await?;

    let view = world.at(&id).await?;
    assert_eq!(*view.id(), id);
    let before = answers(&view, area, &grid).await?;

    // Change every answer, and add a layer that the view does not know.
    world.write(LAYER, area, &[f32::NAN; 64]).await?;
    let area2 = Window::new(area.zone(), M500, 5476, 1000, 1, 1)?;
    world.write(LAYER, area2, &[2.]).await?;
    world.rebuild_overviews(LAYER, Reduction::Mode).await?;
    world
        .create_layer_with_type("cover", Km1, "1", DataType::UInt8)
        .await?;

    // Another task can go on with a copy after the world is gone.
    let copy = view.clone();
    let latest = world.at(&world.latest().await?).await?;
    drop(world);
    assert!(view.layer_info("cover").await.is_err());
    assert!(latest.layer_info("cover").await.is_ok());
    assert_eq!(answers(&view, area, &grid).await?, before);
    assert_ne!(answers(&latest, area, &grid).await?, before);
    let read = tokio::spawn(async move { copy.read(LAYER, area).await });
    assert_eq!(read.await??, [1.; 64]);
    assert_eq!(view.sample(LAYER, &grid).await?, [1.; 16]);
    Ok(())
}
