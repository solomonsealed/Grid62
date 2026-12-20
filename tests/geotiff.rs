//! Exercise the GeoTIFF reader with small, reproducible TIFF files.
#![cfg(feature = "geotiff")]

#[path = "support/geotiff.rs"]
mod geotiff;

use std::io::Cursor;

use geotiff::{STEP, fixture};
use grid62::{
    Error, GeoTiff, GeoTiffError, GeoTiffReader,
    Level::{M1, M100},
    NoDataPolicy, Window, World, Zone, icechunk,
};
use tiff::{encoder::TiffEncoder, tags::Tag};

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
            GeoTiffReader::new(file.clone(), 8),
            Err(GeoTiffError::Unsupported(_))
        ));
        assert!(matches!(
            GeoTiff::read(file),
            Err(GeoTiffError::Unsupported(_))
        ));
    }
    Ok(())
}

#[test]
fn one_strip_budget_reads_windows_larger_than_the_cache() -> Result<()> {
    let file = fixture(4326, 1, STEP, 60., [1., 2., -9999., f32::NAN])?;
    assert!(matches!(
        GeoTiffReader::new(file.clone(), 7),
        Err(GeoTiffError::CacheTooSmall {
            required: 8,
            available: 7
        })
    ));
    let mut reader = GeoTiffReader::new(file, 8)?;
    assert_eq!(reader.shape(), [2, 2]);
    let mut output = [0.; 4];
    reader.read_window(0..2, 0..2, &mut output)?;
    assert_eq!(output[..2], [1., 2.]);
    assert!(output[2].is_nan() && output[3].is_nan());
    let [west, south, east, north] = reader.bounds();
    assert_eq!(reader.sample(west, north)?, Some(1.));
    assert_eq!(reader.sample(west, south)?, None);
    assert_eq!(reader.sample(east, north)?, None);
    assert_eq!(reader.sample(west, 60.)?, None);
    for (rows, cols) in [(0..1, 0..2), (0..2, 1..3), (0..0, 0..0)] {
        assert!(matches!(
            reader.read_window(rows, cols, &mut output),
            Err(GeoTiffError::InvalidWindow)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn import_both_zone_copies_and_skip_missing_pixels() -> Result<()> {
    let file = fixture(4326, 1, STEP, 60., [5., -9999., 6., f32::NAN])?;
    let raster = GeoTiff::read(file.clone())?;
    let mut reader = GeoTiffReader::new(file, 8)?;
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

    world.create_layer("stream", M100, "m").await?;
    let before = world.write("stream", pair, &[1., 2.]).await?;
    let streamed = world.write_geotiff("stream", M100, &mut reader).await?;
    assert_eq!(
        world
            .repository()
            .lookup_snapshot(&streamed)
            .await?
            .parent_id,
        Some(before)
    );
    for w in [left, pair] {
        let area = Window::new(w.zone(), M100, w.row() - 24, w.col() - 16, 48, 32)?;
        let eager = world.read_at(&id, "height", area).await?;
        let actual = world.read_at(&streamed, "stream", area).await?;
        assert!(eager.contains(&6.));
        assert!(
            actual
                .iter()
                .zip(eager)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }
    assert_eq!(
        world.write_geotiff("stream", M100, &mut reader).await?,
        streamed
    );
    Ok(())
}

#[tokio::test]
async fn replacement_reports_lost_and_regained_coverage_in_both_zones() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M100, "m").await?;

    // The follow-up covers only the central quarter of the first survey.
    let old = fixture(4326, 1, STEP * 2., 60., [0., 7., f32::NAN, 10.])?;
    let mut first = GeoTiffReader::new(old, 8)?;
    let before = world.write_geotiff("height", M100, &mut first).await?;
    let gaps = fixture(4326, 1, STEP, 60., [-9999., f32::NAN, -9999., 10.])?;
    let mut second = GeoTiffReader::new(gaps, 8)?;
    // Patches keep the old samples. Replacing the same area clears both
    // declared no-data and NaN, including at the measured zero.
    assert_eq!(
        world.write_geotiff("height", M100, &mut second).await?,
        before
    );
    let lost = world
        .write_geotiff_with_policy("height", M100, &mut second, NoDataPolicy::Clear)
        .await?;
    assert_eq!(
        world
            .write_geotiff_with_policy("height", M100, &mut second, NoDataPolicy::Clear)
            .await?,
        lost
    );
    let filled = fixture(4326, 1, STEP, 60., [0., 9., f32::NAN, 10.])?;
    let mut third = GeoTiffReader::new(filled, 8)?;
    let regained = world
        .write_geotiff_with_policy("height", M100, &mut third, NoDataPolicy::Clear)
        .await?;

    // Four centres around the intersection of 12°E and 60°N. The southwest
    // sample was missing on every date. The southeast stayed at 10 m.
    for (id, col) in [(32, 5672), (33, 2326)] {
        let zone = Zone::new(id)?;
        let area = Window::new(zone, M100, 27447, col, 2, 2)?;
        let losses = world.cell_changes(&before, &lost, "height", area).await?;
        let gains = world.cell_changes(&lost, &regained, "height", area).await?;
        assert_eq!(losses.len(), 2);
        assert_eq!(gains.len(), 2);
        for (i, (a, b)) in [(0., 0.), (7., 9.)].into_iter().enumerate() {
            let loss = losses[i];
            let gain = gains[i];
            assert_eq!((loss.row, loss.col), (27447, col + i));
            assert_eq!((gain.row, gain.col), (loss.row, loss.col));
            assert_eq!(
                (loss.before, loss.after, loss.delta()),
                (Some(a), None, None)
            );
            assert_eq!(
                (gain.before, gain.after, gain.delta()),
                (None, Some(b), None)
            );
        }
        // Move two rows north to stay above 60°N in both rotated UTM grids.
        let outside = Window::new(zone, M100, 27445, col - 10, 1, 1)?;
        for snapshot in [&before, &lost, &regained] {
            assert_eq!(world.read_at(snapshot, "height", outside).await?, [0.]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn replacement_excludes_centres_on_the_south_edge() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M100, "m").await?;
    let pair = Window::new(Zone::new(32)?, M100, 27446, 5672, 2, 1)?;
    world.write("height", pair, &[5., 6.]).await?;

    // Place the outer edge exactly on the southern cell centre. The
    // geographic writer visits it, but it has no containing TIFF pixel.
    let projected = proj4rs::Proj::from_proj_string("+proj=utm +zone=32 +datum=WGS84")?;
    let geographic = proj4rs::Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
    let (_, lat) = proj4rs::adaptors::transform_xy(&projected, &geographic, 667250., 6655250.)?;
    let south = lat.to_degrees();
    let file = fixture(4326, 1, STEP, south + STEP, [f32::NAN; 4])?;
    let mut reader = GeoTiffReader::new(file, 8)?;
    assert_eq!(reader.bounds()[1], south);
    world
        .write_geotiff_with_policy("height", M100, &mut reader, NoDataPolicy::Clear)
        .await?;
    let values = world.read("height", pair).await?;
    assert!(values[0].is_nan());
    assert_eq!(values[1], 6.);
    Ok(())
}

// Every 128 × 128 tile references the same byte ramp. This keeps the test
// file small even when the logical raster exceeds the eager reader's limit.
fn tiled(cols: u32, rows: u32, step: f64, broken_second: bool) -> Result<Cursor<Vec<u8>>> {
    let mut bytes = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut bytes)?;
        let mut tags = encoder.image_directory()?;
        let ramp: Vec<u8> = (0..128 * 128).map(|i| (i / 128 + i % 128) as u8).collect();
        let offset = u32::try_from(tags.write_data(&ramp[..])?)?;
        let count = (cols.div_ceil(128) * rows.div_ceil(128)) as usize;
        let mut offsets = vec![offset; count];
        if broken_second {
            offsets[1] = u32::MAX;
            // At the zone 32 control point below, row 3 + column 76 = 79.
            tags.write_tag(Tag::GdalNodata, "79")?;
        }
        tags.write_tag(Tag::ImageWidth, cols)?;
        tags.write_tag(Tag::ImageLength, rows)?;
        tags.write_tag(Tag::BitsPerSample, 8u16)?;
        tags.write_tag(Tag::PhotometricInterpretation, 1u16)?;
        tags.write_tag(Tag::TileWidth, 128u32)?;
        tags.write_tag(Tag::TileLength, 128u32)?;
        tags.write_tag(Tag::TileOffsets, &offsets[..])?;
        tags.write_tag(Tag::TileByteCounts, &vec![128 * 128u32; count][..])?;
        let keys = [
            1u16, 1, 0, 3, 1024, 0, 1, 2, 1025, 0, 1, 1, 2048, 0, 1, 4326,
        ];
        tags.write_tag(Tag::GeoKeyDirectoryTag, &keys[..])?;
        tags.write_tag(Tag::ModelPixelScaleTag, &[step, step, 0.][..])?;
        tags.write_tag(
            Tag::ModelTiepointTag,
            &[0f64, 0., 0., 11.85, 60.0078125, 0.][..],
        )?;
        tags.finish()?;
    }
    bytes.set_position(0);
    Ok(bytes)
}

#[tokio::test]
async fn large_input_and_projected_extent_use_tiled_reads() -> Result<()> {
    let file = tiled(8193, 8193, 1. / 8192., false)?;
    assert!(matches!(
        GeoTiff::read(file.clone()),
        Err(GeoTiffError::Unsupported(_))
    ));
    let mut reader = GeoTiffReader::new(file, 128 * 128)?;
    let mut pixels = [0.; 6];
    // Cross four tiles including the one-column strip at the right edge.
    reader.read_window(126..129, 8191..8193, &mut pixels)?;
    assert_eq!(pixels, [253., 126., 254., 127., 127., 0.]);

    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    // At one metre the bounds exceed 2²⁸ candidates. Stop at layer lookup
    // to test planning without actually visiting billions of cells.
    assert!(matches!(
        world.write_geotiff("missing", M1, &mut reader).await,
        Err(Error::NoLayer(_))
    ));
    Ok(())
}

#[tokio::test]
async fn unreadable_tile_in_second_zone_cannot_publish_the_first() -> Result<()> {
    // Tile 2 starts at 12.10°E, beyond zone 32's overlap at this latitude.
    let file = tiled(144, 8, 1. / 512., true)?;
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M100, "m").await?;
    let left = Window::new(Zone::new(32)?, M100, 27447, 5672, 1, 1)?;
    let before = world.write("height", left, &[777.]).await?;
    for policy in [NoDataPolicy::Preserve, NoDataPolicy::Clear] {
        let mut reader = GeoTiffReader::new(file.clone(), 128 * 128)?;
        assert_eq!(reader.sample(11.999233698, 60.000417415)?, None);
        assert!(matches!(
            world
                .write_geotiff_with_policy("height", M100, &mut reader, policy)
                .await,
            Err(Error::GeoTiff(GeoTiffError::Decode(_)))
        ));
        assert_eq!(world.latest().await?, before);
        assert_eq!(world.read_at(&before, "height", left).await?, [777.]);
    }
    Ok(())
}
