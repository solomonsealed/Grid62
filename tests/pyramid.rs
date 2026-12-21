//! Stored overviews retain the source snapshot and propagate changes across levels.

use grid62::{
    DataType, Error,
    Level::{Km1, M100, M500},
    Reduction, Window, World, Zone,
};
use icechunk::{Repository, new_in_memory_storage};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> Result<World> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    Ok(World::create(repo).await?)
}

#[tokio::test]
async fn rebuild_propagates_edits_and_deleted_chunks_without_changing_history() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", M100, "m").await?;
    let zone = Zone::new(10)?;
    // Two native chunks meet at column 4000. Their reduced blocks share a chunk.
    let fine = Window::new(zone, M100, 41_200, 3990, 5, 20)?;
    let middle = Window::new(zone, M500, 8240, 798, 1, 4)?;
    let coarse = Window::new(zone, Km1, 4120, 399, 1, 2)?;
    let mut row = [10.; 20];
    row[10..].fill(20.);
    let original = world.write("height", fine, &row.repeat(5)).await?;
    let first = world.rebuild_overviews("height", Reduction::Mean).await?;
    let blocks = world.read_overview_at(&first, "height", middle).await?;
    assert_eq!(blocks.values, [10., 10., 20., 20.]);

    // Clear the entire left chunk and change the two blocks on the right.
    row[..10].fill(f32::NAN);
    row[10..15].fill(31.);
    row[15..].fill(41.);
    let edited = world.write("height", fine, &row.repeat(5)).await?;
    let prior = world.read_overview_at(&edited, "height", coarse).await?;
    assert_eq!(prior.source, original);
    let second = world.rebuild_overviews("height", Reduction::Mean).await?;
    let blocks = world.read_overview_at(&second, "height", middle).await?;
    assert!(blocks.values[..2].iter().all(|v| v.is_nan()));
    assert_eq!(blocks.values[2..], [31., 41.]);

    // Only the north half of each kilometre was populated, exactly the threshold.
    let current = world.read_overview_at(&second, "height", coarse).await?;
    assert_eq!(current.source, edited);
    assert_eq!(current.reduction, Reduction::Mean);
    assert!(current.values[0].is_nan());
    assert_eq!(current.values[1], 36.);
    let past = world.read_overview_at(&first, "height", coarse).await?;
    assert_eq!(past.source, original);
    assert_eq!(past.values, [10., 20.]);
    Ok(())
}

#[tokio::test]
async fn mean_weights_valid_quadrants_equally_despite_uneven_coverage() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", M100, "m").await?;
    let zone = Zone::new(10)?;
    let fine = Window::new(zone, M100, 0, 0, 10, 10)?;
    let mut rows = [[f32::NAN; 10]; 10];
    // Northwest barely qualifies with 13 measured zeros. Northeast is full.
    rows[0][..5].fill(0.);
    rows[1][..5].fill(0.);
    rows[2][..3].fill(0.);
    for row in &mut rows[..5] {
        row[5..].fill(10.);
    }
    let cells = rows.as_flattened();
    let observed = cells.iter().copied().filter(|v| !v.is_nan());
    let count = observed.clone().count();
    assert_eq!(count, 38);
    assert_eq!(observed.sum::<f32>() / count as f32, 250. / 38.);

    world.write("height", fine, cells).await?;
    let id = world.rebuild_overviews("height", Reduction::Mean).await?;
    let middle = Window::new(zone, M500, 0, 0, 2, 2)?;
    let quadrants = world.read_overview_at(&id, "height", middle).await?;
    assert_eq!(quadrants.values[..2], [0., 10.]);
    assert!(quadrants.values[2..].iter().all(|v| v.is_nan()));
    let coarse = Window::new(zone, Km1, 0, 0, 1, 1)?;
    assert_eq!(
        world.read_overview_at(&id, "height", coarse).await?.values,
        [5.]
    );
    Ok(())
}

#[tokio::test]
async fn mode_respects_integer_fill_and_native_access_stays_separate() -> Result<()> {
    let world = world().await?;
    world
        .create_layer_with_type("cover", M500, "1", DataType::UInt8)
        .await?;
    let zone = Zone::new(33)?;
    let fine = Window::new(zone, M500, 36_798, 1596, 2, 4)?;
    let coarse = Window::new(zone, Km1, 18_399, 798, 1, 2)?;
    let n = f32::NAN;
    let source = world
        .write("cover", fine, &[1., 2., 4., n, 2., 1., n, n])
        .await?;
    let head = world.rebuild_overviews("cover", Reduction::Mode).await?;
    let classes = world.read_overview_at(&head, "cover", coarse).await?;
    assert_eq!(classes.source, source);
    assert_eq!(classes.reduction, Reduction::Mode);
    assert_eq!(classes.values[0], 2.);
    assert!(classes.values[1].is_nan());
    assert!(matches!(
        world.read("cover", coarse).await,
        Err(Error::NoLevel(..))
    ));
    assert!(matches!(
        world.write("cover", coarse, &[0.; 2]).await,
        Err(Error::NoLevel(..))
    ));
    assert_eq!(world.latest().await?, head);
    world.write("cover", fine, &[n; 8]).await?;
    let cleared = world.rebuild_overviews("cover", Reduction::Mode).await?;
    let values = world
        .read_overview_at(&cleared, "cover", coarse)
        .await?
        .values;
    assert!(values.iter().all(|v| v.is_nan()));
    Ok(())
}
