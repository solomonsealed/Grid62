//! Count Grid62 operations for one future, independently of committed keys.
//! Run the workload with the command in examples/measure.md.

mod viewport;

use std::{cell::Cell, time::Instant};

use icechunk::{Repository, repository::VersionInfo};

use crate::{
    Level::{Km1, M1, M5, M10, M100, M500},
    MosaicGrid, Patch, Reduction, Result, SnapshotId, Window, World, XyzTile, Zone,
};
use viewport::LAYER;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Counts {
    pub loads: usize,
    pub decodes: usize,
    pub encodes: usize,
    pub deletes: usize,
    pub metadata_reads: usize,
    pub metadata_writes: usize,
    pub projections: usize,
}

tokio::task_local! {
    static CURRENT: Cell<Counts>;
}

// Only the future inside scope contributes. Other tests can run in parallel.
pub(super) fn record(update: impl FnOnce(&mut Counts)) {
    let _ = CURRENT.try_with(|cell| {
        let mut counts = cell.get();
        update(&mut counts);
        cell.set(counts);
    });
}

async fn measure<T>(
    label: &str,
    operation: impl Future<Output = Result<T>>,
) -> Result<(T, Counts)> {
    CURRENT
        .scope(Cell::default(), async {
            let start = Instant::now();
            let value = operation.await?;
            let counts = CURRENT.with(Cell::get);
            println!("{label:<20} {:>10.2?} {counts:?}", start.elapsed());
            Ok((value, counts))
        })
        .await
}

async fn sample(
    world: &World,
    id: &SnapshotId,
    layer: &str,
    grid: &MosaicGrid,
) -> Result<Vec<f32>> {
    world.at(id).await?.sample(layer, grid).await
}

async fn write(
    world: &World,
    label: &str,
    operation: impl Future<Output = Result<SnapshotId>>,
    expected_keys: usize,
) -> Result<Counts> {
    let from = world.latest().await?;
    let (to, counts) = measure(label, operation).await?;
    // A no-op has no transaction. Exclude the diff itself from the counters.
    let keys = if from == to {
        0
    } else {
        let diff = world
            .repository()
            .diff(&VersionInfo::SnapshotId(from), &VersionInfo::SnapshotId(to))
            .await?;
        diff.updated_chunks
            .values()
            .map(|indices| indices.len())
            .sum()
    };
    println!("  changed_chunk_keys={keys}");
    assert_eq!(keys, expected_keys, "{label}");
    Ok(counts)
}

type TestResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> TestResult<World> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(storage).execute().await?;
    Ok(World::create(repo).await?)
}

#[tokio::test]
async fn distinguish_missing_chunks_and_deletions() -> TestResult<()> {
    let world = world().await?;
    world.create_layer("z", M1, "m").await?;
    let w = Window::new(Zone::new(32)?, M1, 0, 0, 1, 1)?;
    let first = write(&world, "Fill", world.write("z", w, &[0.]), 1).await?;
    assert_eq!((first.loads, first.decodes, first.encodes), (1, 0, 1));
    let same = write(&world, "Fill again", world.write("z", w, &[0.]), 0).await?;
    assert_eq!((same.loads, same.decodes, same.encodes), (1, 1, 0));
    let clear = write(&world, "Clear", world.write("z", w, &[f32::NAN]), 1).await?;
    assert_eq!(
        (clear.loads, clear.decodes, clear.encodes, clear.deletes),
        (1, 1, 0, 1)
    );
    let empty = write(&world, "Clear again", world.write("z", w, &[f32::NAN]), 0).await?;
    assert_eq!((empty.loads, empty.encodes, empty.deletes), (1, 0, 0));
    assert_eq!((clear.metadata_reads, clear.metadata_writes), (3, 0));
    Ok(())
}

#[tokio::test]
async fn few_centres_of_a_tile_are_projected() -> TestResult<()> {
    let world = world().await?;
    // Without data there is nothing to load or decode.
    let id = world.create_layer("z", M1, "m").await?;
    let native = [1., 0., 500_000., 0., -1., 5_300_000.];
    for (label, grid, most) in [
        ("UTM", MosaicGrid::new(32632, native, [256; 2])?, 100),
        (
            "Degrees",
            MosaicGrid::geographic([9., 47.998, 9.003, 48.], [256; 2])?,
            1000,
        ),
        ("Zoom 16", XyzTile::new(16, 34_406, 22_800)?.grid()?, 2000),
        // This tile crosses 12°E. All centres next to it are projected.
        (
            "Two zones",
            XyzTile::new(16, 34_952, 22_800)?.grid()?,
            15_000,
        ),
    ] {
        let (_, counts) = measure(label, sample(&world, &id, "z", &grid)).await?;
        // Without lines, 65,536 centres take one projection each or two.
        assert!(counts.projections < most, "{label}: {counts:?}");
    }
    Ok(())
}

// A file of 100 × 100 pixels in a UTM zone or in degrees.
#[cfg(feature = "geotiff")]
fn survey(epsg: u16, [west, north, step]: [f64; 3]) -> TestResult<std::io::Cursor<Vec<u8>>> {
    use tiff::{
        encoder::{TiffEncoder, colortype::Gray8},
        tags::Tag,
    };
    // The model type and the key of the CRS.
    let (model, key) = if epsg == 4326 { (2, 2048) } else { (1, 3072) };
    let keys = [
        1, 1, 0, 3, 1024, 0, 1, model, 1025, 0, 1, 1, key, 0, 1, epsg,
    ];
    let mut file = std::io::Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut file)?;
    let mut image = encoder.new_image::<Gray8>(100, 100)?;
    let tags = image.encoder();
    tags.write_tag(Tag::GeoKeyDirectoryTag, &keys[..])?;
    tags.write_tag(Tag::ModelPixelScaleTag, &[step, step, 0.][..])?;
    tags.write_tag(Tag::ModelTiepointTag, &[0., 0., 0., west, north, 0.][..])?;
    image.write_data(&[1; 10_000])?;
    file.set_position(0);
    Ok(file)
}

#[cfg(feature = "geotiff")]
#[tokio::test]
async fn few_cells_of_an_import_are_projected() -> TestResult<()> {
    for (label, epsg, origin) in [
        ("Import degrees", 4326, [9.1, 48.01, 0.000_1]),
        ("Import from zone 32", 32632, [898_000., 5_330_000., 10.]),
    ] {
        let world = world().await?;
        world.create_layer("z", M1, "m").await?;
        let mut file = crate::GeoTiffReader::new(survey(epsg, origin)?, 1 << 20)?;
        let (_, counts) = measure(label, world.write_geotiff("z", M1, &mut file)).await?;
        // Without lines, each of about a million cells takes one projection or two.
        assert!(counts.projections < 30_000, "{label}: {counts:?}");
        let raster = crate::GeoTiff::read(survey(epsg, origin)?)?;
        let (_, eager) = measure(label, world.write_raster("z", M1, &raster)).await?;
        assert_eq!(eager.projections, counts.projections, "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn low_zoom_tiles_load_fewer_chunks_from_an_overview() -> TestResult<()> {
    let world = world().await?;
    world.create_layer("z", M1, "m").await?;
    // A load counts whether or not the chunk holds data, so an empty layer
    // gives the same numbers as full coverage.
    let id = world.rebuild_overviews("z", Reduction::Mean).await?;
    let mut loads = Vec::new();
    for (zoom, x, y, level) in [
        (8, 41, 89, M100),
        (10, 164, 357, M100),
        (12, 656, 1429, M10),
    ] {
        let tile = XyzTile::new(zoom, x, y)?;
        assert_eq!(tile.overview_level(M1), Some(level));
        let grid = tile.grid()?;
        let read = sample(&world, &id, "z", &grid);
        let (_, native) = measure(&format!("Zoom {zoom}, 1m"), read).await?;
        let read = async {
            world
                .at(&id)
                .await?
                .sample_overview("z", level, &grid)
                .await
        };
        let (_, stored) = measure(&format!("Zoom {zoom}, {level}"), read).await?;
        loads.push([native.loads, stored.loads]);
    }
    assert_eq!(loads, [[11_305, 4], [740, 1], [49, 4]]);
    Ok(())
}

#[tokio::test]
#[ignore = "opt-in in-memory workload, see examples/measure.md"]
async fn operation_counts() -> TestResult<()> {
    let world = world().await?;
    world.create_layer("z", M1, "m").await?;
    let bounds = [9.001, 0.001, 9.002, 0.002];
    let import = |v| world.write_from("z", bounds, M1, move |_, _| Some(v));
    import(1.).await?;
    write(&world, "Changed import", import(2.), 1).await?;
    let before = world.latest().await?;
    let same = write(&world, "Repeat import", import(2.), 0).await?;
    assert_eq!(same.encodes, 0);
    assert_eq!(world.latest().await?, before);

    let zone = Zone::new(32)?;
    // Populate both chunks before measuring eight distinct one-cell edits.
    let row = 9_399_800;
    world
        .write("z", Window::new(zone, M1, row, 401_150, 1, 1)?, &[2.])
        .await?;
    for (label, stride, value, keys) in [
        ("Adjacent edits", 0, 3., 1),
        ("Alternating edits", 1000, 4., 2),
    ] {
        let mut patches = Vec::new();
        for i in 0..8 {
            let col = 400_150 + i + (i % 2) * stride;
            patches.push(Patch {
                layer: "z",
                window: Window::new(zone, M1, row, col, 1, 1)?,
                values: std::slice::from_ref(&value),
            });
        }
        let counts = write(&world, label, world.update(&patches), keys).await?;
        assert_eq!([counts.loads, counts.decodes, counts.encodes], [keys; 3]);
        // Root, layer and array, each checked once for all patches.
        assert_eq!(counts.metadata_reads, 3);
        for p in patches {
            assert_eq!(world.read("z", p.window).await?, [value]);
        }
    }

    // The two projected grids traverse the same 512 × 512 values in different orders.
    let dense = Window::new(zone, M1, 9_399_488, 400_000, 512, 512)?;
    let slope: Vec<_> = (0..512 * 512).map(|i| i as f32).collect();
    let id = world.write("z", dense, &slope).await?;
    let grid = MosaicGrid::new(32632, dense.transform(), [512; 2])?;
    let (values, _) = measure("Dense grid", sample(&world, &id, "z", &grid)).await?;
    assert_eq!(values, slope);
    let rotated = MosaicGrid::new(32632, [0., -1., 500_512., -1., 0., 512.], [512; 2])?;
    let (values, _) = measure("Rotated grid", sample(&world, &id, "z", &rotated)).await?;
    for (i, v) in values.into_iter().enumerate() {
        assert_eq!(v, slope[(i % 512) * 512 + 511 - i / 512]);
    }

    world.create_layer("seam", Km1, "m").await?;
    let grid = XyzTile::new(0, 0, 0)?.grid()?;
    let id = world.latest().await?;
    let (values, sparse) = measure("Empty XYZ z0", sample(&world, &id, "seam", &grid)).await?;
    assert!(values.iter().all(|v| v.is_nan()));
    assert_eq!(sparse.decodes, 0);

    // Two tiles on each side of the date line. Both zones address chunk (9, 0).
    for (zone, col, value) in [(60, 733, 0.), (1, 66, 7.)] {
        let cell = Window::new(Zone::new(zone)?, Km1, 9399, col, 1, 1)?;
        world.write("seam", cell, &[value]).await?;
    }
    let grid = MosaicGrid::geographic([179.9999, 0., -179.9999, 0.001], [1, 1024])?;
    let id = world.latest().await?;
    let (values, _) = measure("Date line", sample(&world, &id, "seam", &grid)).await?;
    assert_eq!(values[..512], [0.; 512]);
    assert_eq!(values[512..], [7.; 512]);

    world.create_layer("coast", M500, "m").await?;
    let block = Window::new(zone, M500, 10, 10, 2, 2)?;
    world.write("coast", block, &[1., 2., 3., 4.]).await?;
    world.rebuild_overviews("coast", Reduction::Mean).await?;
    let edit = world.write("coast", block, &[5., 2., 3., 4.]).await?;
    write(
        &world,
        "Refresh",
        world.refresh_overviews("coast", Reduction::Mean),
        1,
    )
    .await?;
    let parent = Window::new(zone, Km1, 5, 5, 1, 1)?;
    let overview = world
        .read_overview_at(&world.latest().await?, "coast", parent)
        .await?;
    assert_eq!(overview.values, [3.5]);
    assert_eq!(overview.source, edit);
    Ok(())
}

// The same reads and saves as in examples/viewport, which counts what reaches storage.
#[tokio::test]
#[ignore = "opt-in in-memory workload, see examples/viewport/README.md"]
async fn viewport_operation_counts() -> TestResult<()> {
    let world = world().await?;
    let view = world.at(&viewport::survey(&world, 256).await?).await?;
    let read = view.read(LAYER, viewport::window(256)?);
    let (_, window) = measure("Window", read).await?;
    let grid = viewport::grid(M1, 256)?;
    let (_, mosaic) = measure("Mosaic", view.sample(LAYER, &grid)).await?;
    let grid = viewport::grid(M5, 256)?;
    let read = view.sample_overview(LAYER, M5, &grid);
    let (_, overview) = measure("Overview", read).await?;
    let edit = world.write(LAYER, viewport::cell()?, &[300.]);
    let edit = write(&world, "Edit", edit, 1).await?;
    let refresh = world.refresh_overviews(LAYER, Reduction::Mean);
    let refresh = write(&world, "Refresh", refresh, 5).await?;
    let counts = [window, mosaic, overview, edit, refresh].map(|c| [c.loads, c.decodes, c.encodes]);
    assert_eq!(
        counts,
        [[4, 3, 0], [4, 4, 0], [4, 4, 0], [1, 1, 1], [12, 11, 5]]
    );
    Ok(())
}
