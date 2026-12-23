//! Control points use PROJ's inverse UTM and UPS transforms on cell centres.

use grid62::{Error, Level::M100, MosaicGrid, Window, World, Zone};
use icechunk::{Repository, Store, new_in_memory_storage};
use std::sync::Arc;
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> Result<World> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M100, "m").await?;
    Ok(world)
}

fn cell(zone: u8, row: usize, col: usize) -> Result<Window> {
    Ok(Window::new(Zone::new(zone)?, M100, row, col, 1, 1)?)
}

const SEAM: [f64; 4] = [11.99, 59.995, 12.01, 60.005];

#[tokio::test]
async fn pinned_import_cannot_overwrite_an_intervening_commit() -> Result<()> {
    use icechunk::session::SessionErrorKind;

    let world = world().await?;
    let base = world.latest().await?;
    let import = world.begin_import().await?;
    let no_op = world.begin_import().await?;
    assert_eq!(import.base(), &base);

    let target = cell(32, 27_447, 5672)?;
    let newer = world.write("height", target, &[42.]).await?;
    let result = import
        .write_from("height", SEAM, M100, |_, _| Some(7.))
        .await;
    assert!(matches!(result, Err(Error::Session(error))
        if matches!(error.kind, SessionErrorKind::Conflict { .. })));

    // Skipping every cell returns the original base without moving the branch.
    assert_eq!(
        no_op.write_from("height", SEAM, M100, |_, _| None).await?,
        base
    );
    assert_eq!(world.latest().await?, newer);
    assert_eq!(world.read("height", target).await?, [42.]);
    Ok(())
}

#[tokio::test]
async fn one_commit_samples_both_grids_and_stops_at_five_kilometres() -> Result<()> {
    let world = world().await?;
    let base = world.latest().await?;
    let bounds = [11.8, 59.99, 12.2, 60.01];
    let id = world
        .write_from("height", bounds, M100, |lon, lat| {
            assert!((11.8..=12.2).contains(&lon) && (59.99..=60.01).contains(&lat));
            Some(lon as f32)
        })
        .await?;
    assert_eq!(
        world.repository().lookup_snapshot(&id).await?.parent_id,
        Some(base.clone())
    );

    let left = cell(32, 27_447, 5672)?;
    let right = cell(33, 27_447, 2327)?;
    for (w, lon) in [(left, 11.999234), (right, 12.000766)] {
        assert!(world.read_at(&base, "height", w).await?[0].is_nan());
        assert!((world.read_at(&id, "height", w).await?[0] - lon).abs() < 1e-6);
    }
    // 12.088747° and 12.090537° are both inside the source but straddle the 5 km limit.
    let edge = Window::new(left.zone(), M100, 27_447, 5722, 1, 2)?;
    let values = world.read("height", edge).await?;
    assert!(values[0].is_finite() && values[1].is_nan());

    // A patch lying wholly inside zone 32 still updates zone 33's overlap.
    world
        .write_from("height", [11.99, 59.995, 11.9999, 60.005], M100, |_, _| {
            Some(7.)
        })
        .await?;
    assert_eq!(world.read("height", left).await?, [7.]);
    assert_eq!(world.read("height", cell(33, 27_447, 2326)?).await?, [7.]);
    Ok(())
}

#[tokio::test]
async fn date_line_and_equator_keep_their_orientation() -> Result<()> {
    let world = world().await?;
    let bounds = [179.998, -0.002, -179.998, 0.002];
    world
        .write_from("height", bounds, M100, |lon, lat| {
            assert!(lon.abs() >= 179.998);
            Some((lon.signum() + 10.0 * lat.signum()) as f32)
        })
        .await?;
    for (zone, col, expected) in [(1, 660, [9., -11.]), (60, 7339, [11., -9.])] {
        let w = Window::new(Zone::new(zone)?, M100, 93_999, col, 2, 1)?;
        assert_eq!(world.read("height", w).await?, expected);
    }
    Ok(())
}

#[tokio::test]
async fn cap_transitions_include_every_adjacent_strip() -> Result<()> {
    let world = world().await?;
    let north = [11.99, 83.995, 12.01, 84.005];
    world
        .write_from("height", north, M100, |_, _| Some(1.))
        .await?;
    for w in [
        cell(32, 709, 4350)?,
        cell(33, 709, 3650)?,
        cell(61, 26_521, 21_386)?,
    ] {
        assert_eq!(world.read("height", w).await?, [1.]);
    }
    let south = [2.99, -80.005, 3.01, -79.995];
    world
        .write_from("height", south, M100, |_, _| Some(2.))
        .await?;
    for w in [cell(31, 182_815, 4000)?, cell(62, 8885, 20_582)?] {
        assert_eq!(world.read("height", w).await?, [2.]);
    }
    Ok(())
}

#[tokio::test]
async fn skipped_cells_keep_their_values_and_nan_clears_them() -> Result<()> {
    let world = world().await?;
    let id = world
        .write_from("height", SEAM, M100, |_, _| Some(5.))
        .await?;
    assert_eq!(
        world.write_from("height", SEAM, M100, |_, _| None).await?,
        id
    );
    assert_eq!(
        world
            .write_from("height", SEAM, M100, |_, _| Some(5.))
            .await?,
        id
    );
    world
        .write_from("height", SEAM, M100, |lon, _| {
            (lon < 12.).then_some(f32::NAN)
        })
        .await?;
    for (zone, col) in [(32, 5672), (33, 2326)] {
        let pair = Window::new(Zone::new(zone)?, M100, 27_447, col, 1, 2)?;
        let values = world.read("height", pair).await?;
        assert!(values[0].is_nan());
        assert_eq!(values[1], 5.);
    }
    Ok(())
}

#[tokio::test]
async fn second_zone_failure_cannot_publish_the_first_zone() -> Result<()> {
    let world = world().await?;
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    store
        .set("33/height/100m/height/c/27/2", "corrupt".into())
        .await?;
    let id = store
        .session()
        .write()
        .await
        .commit("Corrupt second zone")
        .execute()
        .await?;
    let mut samples = 0;
    let result = world
        .write_from("height", SEAM, M100, |_, _| {
            samples += 1;
            Some(4.)
        })
        .await;
    assert!(matches!(result, Err(Error::Codec(_))));
    assert!(samples > 0);
    assert_eq!(world.latest().await?, id);
    assert!(world.read("height", cell(32, 27_447, 5672)?).await?[0].is_nan());
    Ok(())
}

#[tokio::test]
async fn oversized_requests_fail_before_sampling() -> Result<()> {
    let world = world().await?;
    let base = world.latest().await?;
    let result = world
        .write_from("height", [-180., -90., 180., 90.], M100, |_, _| {
            panic!("no sampling expected")
        })
        .await;
    assert!(matches!(result, Err(Error::TooLarge)));
    assert_eq!(world.latest().await?, base);
    Ok(())
}

#[tokio::test]
async fn sampled_quadrants_survive_a_cross_zone_mosaic() -> Result<()> {
    let world = world().await?;
    for (lon, lat) in [(12., 60.), (180., 0.), (3., 84.), (3., -80.)] {
        // Straddle a UTM edge, the date line and equator, and each polar cap.
        let west = lon - 0.10;
        let east = if lon == 180. { -179.90 } else { lon + 0.10 };
        let bounds = [west, lat - 0.02, east, lat + 0.02];
        let id = world
            .write_from("height", bounds, M100, |x, y| {
                let right = (lon == 180. && x < 0.) || x >= lon;
                let row = if y < lat { 3. } else { 1. };
                Some(if right { row + 1. } else { row })
            })
            .await?;
        let mosaic = world
            .at(&id)
            .await?
            .sample("height", &MosaicGrid::geographic(bounds, [2, 2])?)
            .await?;
        assert_eq!(mosaic, [1., 2., 3., 4.], "{bounds:?}");
    }
    Ok(())
}
