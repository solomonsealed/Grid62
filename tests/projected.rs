//! Projected output centres checked against independent PROJ (cs2cs) controls.

use grid62::{Error, GridError, Level::Km1, MosaicGrid, Patch, Window, World, Zone, icechunk};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn survey(cells: &[(u8, usize, usize, f32)]) -> Result<World> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", Km1, "m").await?;
    let mut patches = Vec::new();
    for &(zone, row, col, ref value) in cells {
        patches.push(Patch {
            layer: "height",
            window: Window::new(Zone::new(zone)?, Km1, row, col, 1, 1)?,
            values: std::slice::from_ref(value),
        });
    }
    world.update(&patches).await?;
    Ok(world)
}

#[tokio::test]
async fn web_mercator_uses_primary_zones_at_one_snapshot() -> Result<()> {
    // Centres (1332834, 8399738) and (1338834, 8399738) are at 11.97305°E
    // and 12.02695°E near 60°N. Both points lie in the 5 km overlap.
    let world = survey(&[
        (32, 2744, 565, 1.),
        (33, 2744, 234, 2.),
        (32, 2744, 568, 99.), // Conflicting western copy of the eastern point.
    ])
    .await?;
    let grid = MosaicGrid::new(3857, [6000., 0., 1329834., 0., -6000., 8402738.], [1, 2])?;
    let original = world.latest().await?;
    let east = Window::new(Zone::new(33)?, Km1, 2744, 234, 1, 1)?;
    world.write("height", east, &[f32::NAN]).await?;
    let past = world.mosaic_on_at(&original, "height", Km1, &grid).await?;
    assert_eq!(past, [1., 2.]);
    let current = world.mosaic_on("height", Km1, &grid).await?;
    assert_eq!(current[0], 1.);
    assert!(current[1].is_nan());
    Ok(())
}

#[tokio::test]
async fn geographic_and_utm_outputs_cross_the_date_line_and_equator() -> Result<()> {
    let world = survey(&[
        (60, 9399, 733, 1.),
        (1, 9399, 66, 2.),
        (60, 9400, 733, 3.),
        (1, 9400, 66, 4.),
    ])
    .await?;
    let bounds = [179.99, -0.01, -179.99, 0.01];
    let expected = world.mosaic("height", bounds, Km1, [2, 2]).await?;
    assert_eq!(expected, [1., 2., 3., 4.]);
    // In zone 60 the centres at E 833500 and 834500 m straddle 180°.
    // The eastern column maps to zone 1 at E 166542.89 m.
    for grid in [
        MosaicGrid::new(4326, [0.01, 0., 179.99, 0., -0.01, 0.01], [2, 2])?,
        MosaicGrid::new(32660, [1000., 0., 833000., 0., -1000., 1000.], [2, 2])?,
    ] {
        assert_eq!(world.mosaic_on("height", Km1, &grid).await?, expected);
    }
    Ok(())
}

#[tokio::test]
async fn rotated_southern_utm_uses_standard_false_northing() -> Result<()> {
    // E 501500 m, N 6249500 m in EPSG:32756 is Grid62 northing -3750500 m.
    // Increasing column moves south and increasing row moves west.
    let world = survey(&[
        (56, 13150, 400, 1.),
        (56, 13150, 401, 2.),
        (56, 13151, 400, 3.),
        (56, 13151, 401, 4.),
    ])
    .await?;
    let transform = [0., -1000., 502000., -1000., 0., 6250000.];
    let grid = MosaicGrid::new(32756, transform, [2, 2])?;
    assert_eq!(grid.epsg(), 32756);
    assert_eq!(grid.transform(), transform);
    assert_eq!(grid.shape(), [2, 2]);
    assert_eq!(
        world.mosaic_on("height", Km1, &grid).await?,
        [2., 4., 1., 3.]
    );
    Ok(())
}

#[tokio::test]
async fn ups_output_switches_source_on_each_side_of_the_polar_limits() -> Result<()> {
    // The two rows straddle 84°N (84.0144, 83.9875) and 80°S (-79.9888, -80.0156).
    let world = survey(&[
        (61, 2663, 2046, 1.),
        (31, 73, 411, 2.),
        (31, 18280, 419, 3.),
        (62, 891, 2077, 4.),
    ])
    .await?;
    for (epsg, x, y, expected) in [
        (5041, 2046000., 1338000., [1., 2.]),
        (5042, 2077000., 3113000., [3., 4.]),
    ] {
        let grid = MosaicGrid::new(epsg, [1000., 0., x, 0., -3000., y], [2, 1])?;
        assert_eq!(world.mosaic_on("height", Km1, &grid).await?, expected);
    }
    Ok(())
}

#[test]
fn invalid_targets_fail_before_reading() {
    let affine = [1., 0., 0., 0., -1., 1.];
    assert!(matches!(
        MosaicGrid::new(32661, affine, [1, 1]),
        Err(Error::Grid(GridError::UnsupportedCrs(32661)))
    ));
    for transform in [
        [1., 2., 0., 2., 4., 0.],
        [1., 0., f64::NAN, 0., -1., 1.],
        [1., 0., 0., 0., -1., 92.],
    ] {
        assert!(matches!(
            MosaicGrid::new(4326, transform, [1, 1]),
            Err(Error::Grid(GridError::InvalidTransform))
        ));
    }
    assert!(matches!(
        MosaicGrid::new(3857, affine, [0, 1]),
        Err(Error::Grid(GridError::InvalidWindow))
    ));
    for shape in [[1, (1 << 28) + 1], [usize::MAX, 2]] {
        assert!(matches!(
            MosaicGrid::new(3857, affine, shape),
            Err(Error::TooLarge)
        ));
    }
}
