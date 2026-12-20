//! Sample known cell addresses across UTM and UPS boundaries.

use grid62::{Error, GridError, Level::Km1, Patch, SnapshotId, Window, World, Zone, icechunk};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn survey() -> Result<World> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("depth", Km1, "m").await?;
    Ok(world)
}

// Reference rows and columns below were computed independently with PROJ.
// Each number marks the value expected at a particular destination centre.
async fn seed(world: &World, cells: &[(u8, usize, usize, f32)]) -> Result<SnapshotId> {
    let mut patches = Vec::new();
    for &(zone, row, col, ref value) in cells {
        patches.push(Patch {
            layer: "depth",
            window: Window::new(Zone::new(zone)?, Km1, row, col, 1, 1)?,
            values: std::slice::from_ref(value),
        });
    }
    Ok(world.update(&patches).await?)
}

#[tokio::test]
async fn primary_zone_wins_in_the_overlap_at_a_fixed_snapshot() -> Result<()> {
    let world = survey().await?;
    let bounds = [11.8, 59.95, 12.2, 60.05];
    assert!(matches!(
        Window::at_level(bounds, Km1),
        Err(GridError::MultipleZones)
    ));
    let id = seed(
        &world,
        &[
            (32, 2742, 558, 1.),
            (32, 2742, 562, 2.),
            (33, 2742, 232, 3.),
            (33, 2742, 237, 4.),
            (33, 2742, 241, 5.),
            (32, 2747, 558, 6.),
            (32, 2747, 562, 7.),
            (33, 2747, 232, 8.),
            (33, 2747, 237, 9.),
            (33, 2747, 241, 10.),
            // Zone 32 holds a conflicting value at exactly 12°E.
            (32, 2742, 567, 99.),
        ],
    )
    .await?;
    seed(&world, &[(32, 2742, 558, 11.), (33, 2742, 232, f32::NAN)]).await?;
    let past = world.mosaic_at(&id, "depth", bounds, Km1, [2, 5]).await?;
    assert_eq!(past, [1., 2., 3., 4., 5., 6., 7., 8., 9., 10.]);
    let latest = world.mosaic("depth", bounds, Km1, [2, 5]).await?;
    assert_eq!(latest[0], 11.);
    assert!(latest[2].is_nan());
    Ok(())
}

#[tokio::test]
async fn date_line_wraps_and_rows_cross_the_equator() -> Result<()> {
    let world = survey().await?;
    seed(
        &world,
        &[
            (60, 9394, 717, 1.),
            (60, 9394, 728, 2.),
            (1, 9394, 71, 3.),
            (1, 9394, 82, 4.),
            (60, 9405, 717, 5.),
            (60, 9405, 728, 6.),
            (1, 9405, 71, 7.),
            (1, 9405, 82, 8.),
        ],
    )
    .await?;
    let image = world
        .mosaic("depth", [179.8, -0.1, -179.8, 0.1], Km1, [2, 4])
        .await?;
    assert_eq!(image, [1., 2., 3., 4., 5., 6., 7., 8.]);
    Ok(())
}

#[tokio::test]
async fn north_and_south_caps_meet_their_respective_strips() -> Result<()> {
    let world = survey().await?;
    seed(
        &world,
        &[
            (61, 2653, 2045, 1.),
            (61, 2665, 2046, 2.),
            (31, 82, 411, 3.),
            (31, 18270, 419, 4.),
            (31, 18281, 419, 5.),
            (62, 900, 2076, 6.),
        ],
    )
    .await?;
    for (lat, expected) in [(84., [1., 2., 3.]), (-80., [4., 5., 6.])] {
        let bounds = [3.99, lat - 0.15, 4.01, lat + 0.15];
        assert_eq!(world.mosaic("depth", bounds, Km1, [3, 1]).await?, expected);
    }
    Ok(())
}

#[tokio::test]
async fn output_tiles_include_the_last_row_and_column() -> Result<()> {
    let world = survey().await?;
    seed(&world, &[(1, 9394, 71, 7.)]).await?;
    let image = world
        .mosaic(
            "depth",
            [-179.9501, 0.0499, -179.9499, 0.0501],
            Km1,
            [257, 259],
        )
        .await?;
    assert_eq!(image, vec![7.; 257 * 259]);
    Ok(())
}

#[tokio::test]
async fn invalid_and_oversized_requests_fail_before_allocating() -> Result<()> {
    let world = survey().await?;
    let bounds = [-180., -90., 180., 90.];
    for shape in [[1, (1 << 28) + 1], [usize::MAX, 2]] {
        assert!(matches!(
            world.mosaic("depth", bounds, Km1, shape).await,
            Err(Error::TooLarge)
        ));
    }
    assert!(matches!(
        world.mosaic("depth", bounds, Km1, [0, 2]).await,
        Err(Error::Grid(GridError::InvalidWindow))
    ));
    assert!(matches!(
        world.mosaic("depth", [0., -91., 1., 0.], Km1, [1, 1]).await,
        Err(Error::Grid(GridError::InvalidBounds))
    ));
    Ok(())
}
