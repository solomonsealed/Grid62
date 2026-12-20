//! Exercise the GeoTIFF reader with small, reproducible TIFF files.
#![cfg(feature = "geotiff")]

#[path = "support/geotiff.rs"]
mod geotiff;

use geotiff::{STEP, fixture};
use grid62::{GeoTiff, GeoTiffError, Level::M100, Window, World, Zone, icechunk};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[test]
fn sample_pixel_centres_and_outer_edges() -> Result<()> {
    let raster = GeoTiff::read(fixture(4326, 1, STEP, 60., [1., 2., -9999., f32::NAN])?)?;
    let [west, south, east, north] = raster.bounds();
    assert_eq!(
        [west, south, east, north],
        [12. - STEP, 60. - STEP, 12. + STEP, 60. + STEP]
    );
    assert_eq!(raster.sample(west, north), Some(1.));
    assert_eq!(raster.sample(12. - STEP / 2., 60. + STEP / 2.), Some(1.));
    assert_eq!(raster.sample(12. + STEP / 2., 60. + STEP / 2.), Some(2.));
    assert_eq!(raster.sample(east, north), None);
    assert_eq!(raster.sample(west, south), None);
    assert_eq!(raster.sample(west, 60.), None);
    assert_eq!(raster.sample(12., 60.), None);
    Ok(())
}

#[test]
fn reject_foreign_crs_point_registration_and_invalid_scales() -> Result<()> {
    for (crs, registration, step) in [
        (4269, 1, STEP),
        (4326, 2, STEP),
        (4326, 1, 0.),
        (4326, 1, f64::NAN),
    ] {
        let file = fixture(crs, registration, step, 60., [0.; 4])?;
        assert!(matches!(
            GeoTiff::read(file),
            Err(GeoTiffError::Unsupported(_))
        ));
    }
    Ok(())
}

#[tokio::test]
async fn import_both_zone_copies_and_skip_missing_pixels() -> Result<()> {
    let raster = GeoTiff::read(fixture(4326, 1, STEP, 60., [5., -9999., 5., -9999.])?)?;
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M100, "m").await?;
    let pair = Window::new(Zone::new(33)?, M100, 27447, 2326, 1, 2)?;
    let before = world.write("height", pair, &[1., 2.]).await?;
    let id = world
        .write_from("height", raster.bounds(), M100, |lon, lat| {
            raster.sample(lon, lat)
        })
        .await?;
    assert_eq!(
        world.repository().lookup_snapshot(&id).await?.parent_id,
        Some(before)
    );
    assert_eq!(world.read_at(&id, "height", pair).await?, [5., 2.]);
    let left = Window::new(Zone::new(32)?, M100, 27447, 5672, 1, 1)?;
    assert_eq!(world.read_at(&id, "height", left).await?, [5.]);
    Ok(())
}
