//! Import a small GeoTIFF with Grid62 and read Icechunk snapshots through zarrs.

#[path = "../tests/support/geotiff.rs"]
mod geotiff;
mod history;
mod sparse;

use std::{env, fs, path::PathBuf, sync::Arc};

use grid62::{
    GeoTiff,
    Level::Km1,
    OverviewStatus, World,
    icechunk::{self, Repository, repository::VersionInfo},
};
use serde_json::json;
use zarrs::array::Array;
use zarrs_icechunk::AsyncIcechunkStore;

#[tokio::test]
async fn read_both_zones_across_the_equator() -> Result<(), Box<dyn std::error::Error>> {
    // The four pixels meet at 12°E on the equator, inside the overlap of 32 and 33.
    let source = GeoTiff::read(geotiff::fixture(
        4326,
        1,
        geotiff::STEP,
        0.,
        [12.5, -8., 37., -9999.],
    )?)?;
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    let empty = world.create_layer("height", Km1, "m").await?;
    let imported = world
        .write_from("height", source.bounds(), Km1, |lon, lat| {
            source.sample(lon, lat)
        })
        .await?;

    // Reopen both snapshots after the import. Read only through the Icechunk
    // adapter and zarrs, including key selection, decoding and fill handling.
    for (snapshot, populated) in [(empty, false), (imported, true)] {
        let session = world
            .repository()
            .readonly_session(&VersionInfo::SnapshotId(snapshot))
            .await?;
        let store = Arc::new(AsyncIcechunkStore::new(session));

        // PROJ projects (12°E, 0°) to eastings 833978.56 and 166021.44 m.
        // The 1 km cells immediately west of the boundary have these centres.
        for (zone, x) in [(32, 833_500.), (33, 165_500.)] {
            let path = format!("/{zone}/height/1km/height");
            let array = Array::async_open(store.clone(), &path).await?;
            let attrs = array.attributes();
            assert_eq!(array.shape(), &[18_400, 800]);
            assert_eq!(attrs["proj:code"], format!("EPSG:326{zone}"));
            assert_eq!(attrs["units"], "m");
            assert_eq!(attrs["spatial:dimensions"], json!(["y", "x"]));
            assert_eq!(json!(array.dimension_names()), attrs["spatial:dimensions"]);
            assert_eq!(attrs["spatial:registration"], "pixel");

            // Use the published affine transform to locate a 2×2 window.
            // The top row is 500 m north of the equator and the next is 500 m south.
            let [dx, rx, west, ry, dy, north]: [f64; 6] =
                serde_json::from_value(attrs["spatial:transform"].clone())?;
            assert_eq!(
                [dx, rx, west, ry, dy, north],
                [1000., 0., 100_000., 0., -1000., 9_400_000.]
            );
            let col = ((x - west) / dx).floor() as u64;
            let row = ((500. - north) / dy).floor() as u64;
            assert_eq!(west + (col as f64 + 0.5) * dx, x);
            assert_eq!(north + (row as f64 + 1.5) * dy, -500.);

            if populated {
                let values: Vec<f32> = array
                    .async_retrieve_array_subset(&[row..row + 2, col..col + 2])
                    .await?;
                assert_eq!(&values[..3], &[12.5, -8., 37.]);
                assert!(values[3].is_nan());
            } else {
                // zarrs_icechunk 0.5.1 propagates missing keys as errors on
                // partial reads. A whole-chunk read lets zarrs apply the fill.
                let values: Vec<f32> = array
                    .async_retrieve_chunk(&[row / 1000, col / 1000])
                    .await?;
                assert_eq!(values.len(), 1_000_000);
                assert!(values.iter().all(|v| v.is_nan()));
            }
        }
    }
    Ok(())
}

// Set GRID62_HISTORY_DIR to the path of a history from the `older` package to
// continue that as well.
#[tokio::test]
async fn histories_read_and_update() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(dir) = env::var_os("GRID62_HISTORY_DIR").map(PathBuf::from) {
        let snapshots = serde_json::from_slice(&fs::read(dir.join("history.json"))?)?;
        let storage = icechunk::new_local_filesystem_storage(&dir.join("icechunk")).await?;
        let repo = Repository::open(storage).execute().await?;
        let world = World::open(repo).await?;
        // An edit followed the overviews that the older release stored.
        let view = world.at(&world.latest().await?).await?;
        let status = view.overview_status("height").await?;
        assert_eq!(status, OverviewStatus::Stale);
        history::check(&world, &snapshots).await?;
    }
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    let snapshots = history::publish(&world).await?;
    history::check(&world, &snapshots).await?;
    history::extend(&world).await
}
