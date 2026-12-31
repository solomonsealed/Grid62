//! Sample known cell addresses across UTM and UPS boundaries.

use grid62::{
    DataType, Error, GridError,
    Level::{Km1, M500},
    MosaicGrid, Patch, Reduction, SnapshotId, View, Window, World, Zone, icechunk,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn survey() -> Result<World> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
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

async fn newest(world: &World) -> Result<View> {
    Ok(world.at(&world.latest().await?).await?)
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
    let past = world
        .at(&id)
        .await?
        .sample("depth", &MosaicGrid::geographic(bounds, [2, 5])?)
        .await?;
    assert_eq!(past, [1., 2., 3., 4., 5., 6., 7., 8., 9., 10.]);
    let latest = newest(&world)
        .await?
        .sample("depth", &MosaicGrid::geographic(bounds, [2, 5])?)
        .await?;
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
    let image = newest(&world)
        .await?
        .sample(
            "depth",
            &MosaicGrid::geographic([179.8, -0.1, -179.8, 0.1], [2, 4])?,
        )
        .await?;
    assert_eq!(image, [1., 2., 3., 4., 5., 6., 7., 8.]);
    Ok(())
}

#[tokio::test]
async fn a_seam_distinguishes_zones_missing_chunks_and_snapshots() -> Result<()> {
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let world = survey().await?;
    // Both zones use chunk (9, 0).
    let bounds = [179.9999, 0., -179.9999, 0.001];
    let shape = [1, 1024];
    let before = seed(&world, &[(60, 9399, 733, 0.), (1, 9399, 66, 7.)]).await?;
    seed(&world, &[(1, 9399, 66, f32::NAN)]).await?;
    let latest = newest(&world)
        .await?
        .sample("depth", &MosaicGrid::geographic(bounds, shape)?)
        .await?;
    assert_eq!(latest[..512], [0.; 512]);
    assert!(latest[512..].iter().all(|x| x.is_nan()));

    let session = world.repository().writable_session("main").await?;
    let store = icechunk::Store::from_session(Arc::new(RwLock::new(session))).await;
    let key = "01/depth/1km/depth/c/9/0";
    store
        .set(key, zstd::bulk::compress(&[0; 4], 1)?.into())
        .await?;
    store
        .session()
        .write()
        .await
        .commit("Truncate eastern chunk")
        .execute()
        .await?;
    assert!(matches!(
        newest(&world).await?.sample("depth", &MosaicGrid::geographic(bounds, shape)?).await,
        Err(Error::Incompatible(path)) if path == key
    ));
    let past = world
        .at(&before)
        .await?
        .sample("depth", &MosaicGrid::geographic(bounds, shape)?)
        .await?;
    assert_eq!(past[..512], [0.; 512]);
    assert_eq!(past[512..], [7.; 512]);
    Ok(())
}

#[tokio::test]
async fn rotated_rows_read_different_cells_in_one_integer_chunk() -> Result<()> {
    let world = survey().await?;
    world
        .create_layer_with_type("cover", Km1, "1", DataType::Int16)
        .await?;
    let cells = Window::new(Zone::new(56)?, Km1, 13150, 400, 2, 2)?;
    world
        .write("cover", cells, &[0., -100., f32::NAN, 32767.])
        .await?;

    // Columns advance south and rows advance west.
    let transform = [0., -1000., 502000., -1000. / 256., 0., 6250000.];
    let grid = MosaicGrid::new(32756, transform, [2, 512])?;
    let values = newest(&world).await?.sample("cover", &grid).await?;
    assert_eq!(values[..256], [-100.; 256]);
    assert_eq!(values[256..512], [32767.; 256]);
    assert_eq!(values[512..768], [0.; 256]);
    assert!(values[768..].iter().all(|x| x.is_nan()));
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
        assert_eq!(
            newest(&world)
                .await?
                .sample("depth", &MosaicGrid::geographic(bounds, [3, 1])?)
                .await?,
            expected
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_large_output_is_read_in_parts() -> Result<()> {
    let world = survey().await?;
    seed(
        &world,
        &[(60, 9399, 733, 1.), (1, 9399, 66, 2.), (60, 9400, 733, 3.)],
    )
    .await?;
    // More than 2²⁰ cells take four parts here. The smallest has two rows and columns.
    let [rows, cols] = [258, 4098];
    let grid = MosaicGrid::geographic([179.9999, -0.001, -179.9999, 0.001], [rows, cols])?;
    let image = newest(&world).await?.sample("depth", &grid).await?;
    assert_eq!(image.len(), rows * cols);
    for (i, value) in image.into_iter().enumerate() {
        match (i / cols < rows / 2, i % cols < cols / 2) {
            (true, true) => assert_eq!(value, 1.),
            (true, false) => assert_eq!(value, 2.),
            (false, true) => assert_eq!(value, 3.),
            (false, false) => assert!(value.is_nan()),
        }
    }
    Ok(())
}

#[test]
fn invalid_and_oversized_grids_are_refused() {
    let bounds = [-180., -90., 180., 90.];
    for shape in [[1, (1 << 28) + 1], [usize::MAX, 2]] {
        assert!(matches!(
            MosaicGrid::geographic(bounds, shape),
            Err(Error::TooLarge)
        ));
    }
    assert!(matches!(
        MosaicGrid::geographic(bounds, [0, 2]),
        Err(Error::Grid(GridError::InvalidWindow))
    ));
    assert!(matches!(
        MosaicGrid::geographic([0., -91., 1., 0.], [1, 1]),
        Err(Error::Grid(GridError::InvalidBounds))
    ));
}

// Zones 32 and 33 both cover 12°E at 60°N. The thousands digits of every
// height name the zone it came from.
async fn heights() -> Result<(World, SnapshotId)> {
    let world = survey().await?;
    world.create_layer("height", M500, "m").await?;
    for (zone, col) in [(32_u16, 1122), (33, 454)] {
        let area = Window::new(Zone::new(zone as u8)?, M500, 5476, col, 32, 24)?;
        let values: Vec<_> = (0..32 * 24).map(|i| f32::from(zone * 1000 + i)).collect();
        world.write("height", area, &values).await?;
    }
    let source = world.latest().await?;
    Ok((world, source))
}

#[tokio::test]
async fn overview_mosaics_follow_primary_zones_and_name_their_source() -> Result<()> {
    let (world, source) = heights().await?;
    let world = std::sync::Arc::new(world);
    let grid = MosaicGrid::new(4326, [0.025, 0., 11.9, 0., -0.025, 60.05], [4, 8])?;
    assert!(matches!(
        world
            .at(&source)
            .await?
            .sample_overview("height", Km1, &grid)
            .await,
        Err(Error::NoLevel(_, Km1))
    ));
    let built = world.rebuild_overviews("height", Reduction::Mean).await?;
    // A later native edit leaves the overview and its source unchanged.
    let edit = Window::new(Zone::new(32)?, M500, 5490, 1126, 2, 2)?;
    let edited = world.write("height", edit, &[-1.; 4]).await?;

    let plan = grid.plan(Km1)?;
    for id in [built, edited.clone()] {
        let view = world.at(&id).await?;
        let overview = view.sample_overview("height", Km1, &grid).await?;
        assert_eq!(
            (overview.source, overview.reduction),
            (source.clone(), Reduction::Mean)
        );
        for (i, (&(lon, lat), value)) in plan.centres().iter().zip(&overview.values).enumerate() {
            let cell = Window::at_point(lon, lat, Km1)?;
            let expected = view.read_overview("height", cell).await?;
            assert_eq!(expected.values, [*value]);
            let zone = if i % 8 < 4 { 32. } else { 33. };
            assert_eq!((value / 1000.).floor(), zone);
        }
        let planned = view.sample_overview("height", Km1, &plan).await?;
        assert_eq!(planned.source, source);
        assert_eq!(planned.values, overview.values);
    }

    // Neither kind of read accepts the cells of the other.
    let native = grid.plan(M500)?;
    let view = world.at(&edited).await?;
    assert_eq!(
        view.sample("height", &grid).await?,
        view.sample("height", &native).await?
    );
    assert!(matches!(
        view.sample("height", &plan).await,
        Err(Error::NoLevel(_, Km1))
    ));
    for result in [
        view.sample_overview("height", M500, &grid).await,
        view.sample_overview("height", M500, &native).await,
    ] {
        assert!(matches!(result, Err(Error::NoLevel(_, M500))));
    }
    assert!(matches!(
        view.sample_overview("height", Km1, &native).await,
        Err(Error::PlanLevel {
            plan: M500,
            level: Km1
        })
    ));

    let task = tokio::spawn(async move {
        world
            .at(&edited)
            .await?
            .sample_overview("height", Km1, &grid)
            .await
    });
    assert_eq!(task.await??.source, source);
    Ok(())
}

#[tokio::test]
async fn zones_from_different_overview_builds_never_mix() -> Result<()> {
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let (world, source) = heights().await?;
    let built = world.rebuild_overviews("height", Reduction::Mean).await?;
    // The first 300 columns lie in zone 32.
    let transform = |west| [0.0001, 0., west, 0., -0.01, 60.005];
    let both = MosaicGrid::new(4326, transform(11.97), [1, 400])?;
    let west = MosaicGrid::new(4326, transform(11.97), [1, 300])?;
    let east = MosaicGrid::new(4326, transform(12.), [1, 100])?;
    let whole = world
        .at(&built)
        .await?
        .sample_overview("height", Km1, &both)
        .await?;
    assert_eq!(whole.source, source);

    let key = "33/height/1km/zarr.json";
    for (origin, method, reduction) in [
        (&built, "mean", Reduction::Mean),
        (&source, "mode", Reduction::Mode),
    ] {
        let session = world.repository().writable_session("main").await?;
        let store = icechunk::Store::from_session(Arc::new(RwLock::new(session))).await;
        let group = format!(
            r#"{{"zarr_format":3,"node_type":"group","attributes":{{"grid62:overview":{{"source":"{origin}","reduction":"{method}"}}}}}}"#
        );
        store.set(key, group.into()).await?;
        let id = store
            .session()
            .write()
            .await
            .commit("Replace the record of one zone")
            .execute()
            .await?;
        let view = world.at(&id).await?;
        let read = |grid| view.sample_overview("height", Km1, grid);
        assert!(matches!(read(&both).await, Err(Error::Incompatible(path)) if path == key));
        let plan = both.plan(Km1)?;
        assert!(matches!(
            view.sample_overview("height", Km1, &plan).await,
            Err(Error::Incompatible(path)) if path == key
        ));
        assert!(matches!(
            view.overview_status("height").await,
            Err(Error::Incompatible(path)) if path == key
        ));
        // Each zone alone still says which build it came from.
        let (west, east) = (read(&west).await?, read(&east).await?);
        assert_eq!((&west.source, west.reduction), (&source, Reduction::Mean));
        assert_eq!((&east.source, east.reduction), (origin, reduction));
        assert_eq!([west.values, east.values].concat(), whole.values);
    }
    Ok(())
}
