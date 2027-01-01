//! Exercise the GeoTIFF reader with small, reproducible TIFF files.
#![cfg(feature = "geotiff")]

#[path = "support/geotiff.rs"]
mod geotiff;

use std::{
    cell::Cell,
    io::{self, Cursor, Read, Seek, SeekFrom},
};

use geotiff::{STEP, fixture};
use grid62::{
    Error, GeoTiff, GeoTiffError, GeoTiffInfo, GeoTiffReader,
    Level::{self, M1, M10, M25, M50, M100},
    NoDataPolicy, Window, World, Zone, icechunk,
};
use tiff::{
    encoder::{
        DirectoryEncoder, TiffEncoder, TiffKindStandard,
        compression::{CompressionAlgorithm, Deflate, Lzw},
    },
    tags::Tag,
};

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
fn geographic_edges_resolve_exact_ties_and_adjacent_floats() -> Result<()> {
    // Pixel (1, 1) starts at the TIFF tiepoint. In the last case the
    // rounded northern edge minus one step does not recover this latitude.
    for (step, lat) in [(0.1, 60.), (0.01, 60.), (1. / 3600., 60.), (0.5, 0.2)] {
        let lon = 12_f64;
        let file = fixture(4326, 1, step, lat, [1., 2., 3., 4.])?;
        let eager = GeoTiff::read(file.clone())?;
        let mut stream = GeoTiffReader::new(file, 8)?;
        let [west, south, east, north] = eager.bounds();
        for (x, y, expected) in [
            (lon, lat, Some(4.)),
            (lon.next_down(), lat, Some(3.)),
            (lon.next_up(), lat, Some(4.)),
            (lon, lat.next_up(), Some(2.)),
            (lon, lat.next_down(), Some(4.)),
            (lon.next_down(), lat.next_up(), Some(1.)),
            (west, north, Some(1.)),
            (west.next_down(), north, None),
            (west, north.next_up(), None),
            (east.next_down(), south.next_up(), Some(4.)),
            (east, lat, None),
            (lon, south, None),
        ] {
            assert_eq!(eager.sample(x, y), expected, "{step} at ({x}, {y})");
            assert_eq!(stream.sample(x, y)?, expected, "{step} at ({x}, {y})");
        }
    }
    Ok(())
}

#[test]
fn reject_unknown_registration_and_invalid_scales() -> Result<()> {
    for (registration, step) in [(99, STEP), (1, 0.), (1, f64::NAN)] {
        let file = fixture(4326, registration, step, 60., [0.; 4])?;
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
    let repo = icechunk::Repository::create(storage).execute().await?;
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
    let repo = icechunk::Repository::create(storage).execute().await?;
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
    let repo = icechunk::Repository::create(storage).execute().await?;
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
    let keys = [
        1u16, 1, 0, 3, 1024, 0, 1, 2, 1025, 0, 1, 1, 2048, 0, 1, 4326,
    ];
    tiled_at(
        [cols, rows],
        [11.85, 60.0078125, step],
        &keys,
        1,
        broken_second,
    )
}

fn tiled_at(
    [cols, rows]: [u32; 2],
    [west, north, step]: [f64; 3],
    keys: &[u16],
    compression: u16,
    broken_second: bool,
) -> Result<Cursor<Vec<u8>>> {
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
        tags.write_tag(Tag::Compression, compression)?;
        tags.write_tag(Tag::GeoKeyDirectoryTag, keys)?;
        tags.write_tag(Tag::ModelPixelScaleTag, &[step, step, 0.][..])?;
        tags.write_tag(Tag::ModelTiepointTag, &[0f64, 0., 0., west, north, 0.][..])?;
        tags.finish()?;
    }
    bytes.set_position(0);
    Ok(bytes)
}

fn land_cover(row: u32, col: u32) -> u8 {
    ((row / 4 + col / 3) % 6) as u8
}

// NewSubfileType and the shape of another image in a file.
type Header = (u32, [u32; 2]);

fn write_header(
    mut image: DirectoryEncoder<'_, &mut Cursor<Vec<u8>>, TiffKindStandard>,
    kind: u32,
    [cols, rows]: [u32; 2],
) -> Result<u32> {
    let offset = u32::try_from(image.write_data(&[0u8][..])?)?;
    image.write_tag(Tag::NewSubfileType, kind)?;
    image.write_tag(Tag::ImageWidth, cols)?;
    image.write_tag(Tag::ImageLength, rows)?;
    image.write_tag(Tag::BitsPerSample, 1u16)?;
    image.write_tag(Tag::PhotometricInterpretation, 4u16)?;
    image.write_tag(Tag::StripOffsets, offset)?;
    image.write_tag(Tag::StripByteCounts, 1u32)?;
    Ok(image.finish_with_offsets()?.offset)
}

// Store blocks of 128 × 128 uint8 pixels as the tiles of an image, or as the
// strips of one that is 128 pixels wide. A block without bytes gets offset 0 and
// size 0, as GDAL marks those that it leaves out. The image can hold another one
// in its SubIFDs, and more can follow it.
fn write_blocks(
    [cols, rows]: [u32; 2],
    strips: bool,
    tags: &[(Tag, u16)],
    nodata: Option<&str>,
    blocks: &[Vec<u8>],
    held: Option<Header>,
    more: &[Header],
) -> Result<Cursor<Vec<u8>>> {
    let keys = [
        1u16, 1, 0, 3, 1024, 0, 1, 2, 1025, 0, 1, 1, 2048, 0, 1, 4326,
    ];
    let mut bytes = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut bytes)?;
        let held = match held {
            Some((kind, shape)) => Some(write_header(encoder.extra_directory()?, kind, shape)?),
            None => None,
        };
        let mut image = encoder.image_directory()?;
        if let Some(offset) = held {
            image.write_tag(Tag::SubIfd, offset)?;
        }
        let (mut offsets, mut sizes) = (Vec::new(), Vec::new());
        for block in blocks {
            let offset = match block.len() {
                0 => 0,
                _ => image.write_data(&block[..])?,
            };
            offsets.push(u32::try_from(offset)?);
            sizes.push(u32::try_from(block.len())?);
        }
        image.write_tag(Tag::ImageWidth, cols)?;
        image.write_tag(Tag::ImageLength, rows)?;
        image.write_tag(Tag::BitsPerSample, 8u16)?;
        image.write_tag(Tag::PhotometricInterpretation, 1u16)?;
        if strips {
            image.write_tag(Tag::RowsPerStrip, 128u32)?;
            image.write_tag(Tag::StripOffsets, &offsets[..])?;
            image.write_tag(Tag::StripByteCounts, &sizes[..])?;
        } else {
            image.write_tag(Tag::TileWidth, 128u32)?;
            image.write_tag(Tag::TileLength, 128u32)?;
            image.write_tag(Tag::TileOffsets, &offsets[..])?;
            image.write_tag(Tag::TileByteCounts, &sizes[..])?;
        }
        for &(tag, value) in tags {
            image.write_tag(tag, value)?;
        }
        if let Some(nodata) = nodata {
            image.write_tag(Tag::GdalNodata, nodata)?;
        }
        image.write_tag(Tag::GeoKeyDirectoryTag, &keys[..])?;
        image.write_tag(Tag::ModelPixelScaleTag, &[STEP, STEP, 0.][..])?;
        image.write_tag(
            Tag::ModelTiepointTag,
            &[0f64, 0., 0., 11.85, 60.0078125, 0.][..],
        )?;
        image.finish()?;
        for &(kind, shape) in more {
            write_header(encoder.image_directory()?, kind, shape)?;
        }
    }
    bytes.set_position(0);
    Ok(bytes)
}

// The centre of a pixel in a file from `write_blocks`.
fn centre(row: u32, col: u32) -> (f64, f64) {
    (
        11.85 + (f64::from(col) + 0.5) * STEP,
        60.0078125 - (f64::from(row) + 0.5) * STEP,
    )
}

// Land cover in tiles, each compressed with LZW. Their padding holds 99, which is
// no class.
fn lzw_tiled(cols: u32, rows: u32, predictor: u16) -> Result<Cursor<Vec<u8>>> {
    let mut tiles = Vec::new();
    for (top, left) in (0..rows)
        .step_by(128)
        .flat_map(|top| (0..cols).step_by(128).map(move |left| (top, left)))
    {
        let mut tile = Vec::new();
        for row in top..top + 128 {
            let mut before = 0;
            for col in left..left + 128 {
                let class = if row < rows && col < cols {
                    land_cover(row, col)
                } else {
                    99
                };
                // Predictor 2 stores the difference from the pixel before.
                tile.push(class.wrapping_sub(before));
                if predictor == 2 {
                    before = class;
                }
            }
        }
        let mut packed = Vec::new();
        Lzw.write_to(&mut packed, &tile)?;
        tiles.push(packed);
    }
    let tags = [(Tag::Compression, 5), (Tag::Predictor, predictor)];
    write_blocks([cols, rows], false, &tags, None, &tiles, None, &[])
}

// `tiff` 0.11 fails on many valid LZW tiles if it reads them row by row. Both
// readers have to decode a tile in one read, whether it is cut off by the right
// edge, goes into a wider image, or is wider than the image.
#[test]
fn lzw_tiles_decode_without_their_padding() -> Result<()> {
    const ROWS: u32 = 140;
    for (cols, predictor) in [(300, 1), (300, 2), (100, 1), (90, 2)] {
        let file = lzw_tiled(cols, ROWS, predictor)?;
        // The smallest cache that is accepted.
        let mut reader = GeoTiffReader::new(file.clone(), cols.min(128) as usize * 128)?;
        let mut pixels = vec![f32::NAN; (ROWS * cols) as usize];
        reader.read_window(0..ROWS, 0..cols, &mut pixels)?;
        let image = GeoTiff::read(file)?;
        for (row, col) in (0..ROWS).flat_map(|row| (0..cols).map(move |col| (row, col))) {
            let class = f32::from(land_cover(row, col));
            assert_eq!(pixels[(row * cols + col) as usize], class);
            let (lon, lat) = centre(row, col);
            assert_eq!(image.sample(lon, lat), Some(class));
        }
    }
    Ok(())
}

// Some writers store 0 as the size of the only strip. GDAL reads it all the same.
#[test]
fn a_strip_with_an_offset_and_no_size_is_there() -> Result<()> {
    let tags = [(Tag::Compression, 1)];
    let file = write_blocks(
        [128, 100],
        true,
        &tags,
        None,
        &[vec![7; 128 * 100]],
        None,
        &[],
    )?;
    let mut bytes = file.into_inner();
    // StripByteCounts, one LONG.
    let entry = [23, 1, 4, 0, 1, 0, 0, 0];
    let at = bytes.windows(8).position(|tag| tag == entry).unwrap() + 8;
    assert_eq!(bytes[at..at + 4], 12800u32.to_le_bytes());
    bytes[at..at + 4].fill(0);

    let mut reader = GeoTiffReader::new(Cursor::new(bytes.clone()), 128 * 100)?;
    let mut pixels = vec![0.; 128 * 100];
    reader.read_window(0..100, 0..128, &mut pixels)?;
    assert_eq!(pixels, [7.; 128 * 100]);
    let (lon, lat) = centre(99, 127);
    assert_eq!(
        GeoTiff::read(Cursor::new(bytes))?.sample(lon, lat),
        Some(7.)
    );
    Ok(())
}

// A sparse file stores no block that is empty. GDAL 3.13.4 reads such a block as
// the no-data value, or as the nearest one that the samples can hold, and as 0 if
// the file declares none. It leaves out blocks of measured zeros too.
#[test]
fn blocks_left_out_of_a_sparse_file_read_as_in_gdal() -> Result<()> {
    let height = vec![7; 128 * 128];
    let mut packed = Vec::new();
    Deflate::default().write_to(&mut packed, &height)?;
    for (nodata, empty) in [
        (None, Some(0.)),
        (Some("255"), None),
        (Some("0"), None),
        (Some("-9999"), Some(0.)),
        (Some("254.7"), Some(255.)),
    ] {
        for (compression, stored) in [(1, &height), (8, &packed)] {
            for (shape, strips) in [([300, 128], false), ([128, 300], true)] {
                let blocks = [stored.clone(), Vec::new(), Vec::new()];
                let tags = [(Tag::Compression, compression)];
                let file = write_blocks(shape, strips, &tags, nodata, &blocks, None, &[])?;
                let [cols, rows] = shape;
                let mut reader = GeoTiffReader::new(file.clone(), 128 * 128)?;
                let mut pixels = vec![0.; (rows * cols) as usize];
                reader.read_window(0..rows, 0..cols, &mut pixels)?;
                let image = GeoTiff::read(file)?;
                for (row, col) in (0..rows).flat_map(|row| (0..cols).map(move |col| (row, col))) {
                    let expected = if row < 128 && col < 128 {
                        Some(7.)
                    } else {
                        empty
                    };
                    let streamed = pixels[(row * cols + col) as usize];
                    assert_eq!((!streamed.is_nan()).then_some(streamed), expected);
                    let (lon, lat) = centre(row, col);
                    assert_eq!(image.sample(lon, lat), expected);
                }
            }
        }
    }
    Ok(())
}

// GDAL hides pixels with a mask of the size of the image, wherever it is among the
// images of the file. Overviews and their masks hide none, and GDAL skips images
// that are damaged.
#[test]
fn refuse_a_mask_inside_the_file_but_not_overviews() -> Result<()> {
    const SHAPE: [u32; 2] = [128, 128];
    const HALF: [u32; 2] = [64, 64];
    let write = |nodata, held, more: &[Header]| {
        let tags = [(Tag::Compression, 1)];
        write_blocks(
            SHAPE,
            false,
            &tags,
            nodata,
            &[vec![7; 128 * 128]],
            held,
            more,
        )
    };
    let overviews = [(1, HALF), (5, HALF), (4, HALF), (0, SHAPE)];
    let whole = write(None, Some((5, HALF)), &overviews)?;
    let mut cut = whole.clone();
    let len = cut.get_ref().len();
    cut.get_mut().truncate(len - 20);
    for file in [whole, cut] {
        let (lon, lat) = centre(5, 5);
        assert_eq!(GeoTiff::read(file.clone())?.sample(lon, lat), Some(7.));
        let mut reader = GeoTiffReader::new(file, 128 * 128)?;
        assert_eq!(reader.sample(lon, lat)?, Some(7.));
    }

    let plain = "found a mask that can hide pixels, expected no-data values. \
        To write no-data in place of hidden pixels, run gdalwarp -r near -ot Float32 \
        -dstnodata nan -co TILED=YES -co COMPRESS=DEFLATE input.tif output.tif";
    // gdalwarp ignores the mask if it knows of a no-data value in the source.
    let both = "found a mask that can hide pixels, expected no-data values. \
        To write no-data in place of hidden pixels, run gdalwarp -srcnodata none -r near \
        -ot Float32 -dstnodata nan input.tif masked.tif && gdal_translate -a_nodata 255 \
        -co TILED=YES -co COMPRESS=DEFLATE masked.tif output.tif";
    for (file, expected) in [
        (write(None, None, &[(4, SHAPE)])?, plain),
        (write(None, None, &[(1, HALF), (4, SHAPE)])?, plain),
        (write(None, Some((4, SHAPE)), &[])?, plain),
        (write(Some("255"), None, &[(4, SHAPE)])?, both),
    ] {
        let eager = GeoTiff::read(file.clone()).err();
        let stream = GeoTiffReader::new(file.clone(), 128 * 128).err();
        for error in [eager, stream] {
            let Some(GeoTiffError::NeedsConversion(message)) = error else {
                panic!("{error:?}");
            };
            assert_eq!(message, expected);
        }
        // The header can still be inspected.
        assert_eq!(GeoTiffInfo::read(file)?.shape, SHAPE);
    }
    Ok(())
}

#[test]
fn geographic_extents_may_pass_the_map_edges_by_rounding_alone() -> Result<()> {
    let keys = [
        1u16, 1, 0, 3, 1024, 0, 1, 2, 1025, 0, 1, 1, 2048, 0, 1, 4326,
    ];
    let read = |shape, origin| GeoTiff::read(tiled_at(shape, origin, &keys, 1, false).unwrap());
    let step = 360. / 169.;
    assert!(-180. + 169. * step > 180.);
    let world = read([169, 80], [-180., 90., step])?;
    assert_eq!([world.bounds()[0], world.bounds()[2]], [-180., 180.]);
    assert_eq!(world.sample(180_f64.next_down(), 90.), Some(40.));
    let step = (90. - 31.8) / 25.;
    assert!(-31.8 - 25. * step < -90.);
    let south = read([10, 25], [0., -31.8, step])?;
    assert_eq!(south.bounds()[1], -90.);
    assert_eq!(south.sample(0., (-90_f64).next_up()), Some(24.));
    for origin in [[-179.999, 0., 1.], [-180.001, 0., 1.], [-180., 90.001, 1.]] {
        assert!(read([360, 10], origin).is_err());
    }
    Ok(())
}

// Count the bytes that a reader takes from a file.
struct Counted<'a> {
    file: Cursor<Vec<u8>>,
    bytes: &'a Cell<usize>,
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.bytes.set(self.bytes.get() + n);
        Ok(n)
    }
}

impl Seek for Counted<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

#[test]
fn one_tile_cache_reads_each_intersecting_tile_once() -> Result<()> {
    let bytes = Cell::new(0);
    let file = Counted {
        file: tiled(256, 128, STEP, false)?,
        bytes: &bytes,
    };
    let tile_bytes = 128 * 128;
    let mut reader = GeoTiffReader::new(file, tile_bytes)?;
    // Ignore header reads. Each uncompressed uint8 tile is exactly 16 KiB.
    bytes.set(0);
    let mut output = vec![f32::NAN; 256 * 128];
    reader.read_window(0..128, 0..256, &mut output)?;
    assert_eq!(bytes.get(), 2 * tile_bytes);
    for (i, value) in output.into_iter().enumerate() {
        assert_eq!(value, (i / 256 + i % 128) as f32);
    }
    // A point and a cropped window can reuse the last cached tile.
    let [west, _, _, north] = reader.bounds();
    assert_eq!(
        reader.sample(west + 129.5 * STEP, north - 2.5 * STEP)?,
        Some(3.)
    );
    let mut crop = [0.; 4];
    reader.read_window(126..128, 254..256, &mut crop)?;
    assert_eq!(crop, [252., 253., 253., 254.]);
    assert_eq!(bytes.get(), 2 * tile_bytes);
    Ok(())
}

// One row in each strip, as GDAL writes a row of more than 4 kB by default.
fn striped(cols: u32, rows: u32) -> Result<Cursor<Vec<u8>>> {
    let mut file = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut file)?;
        let mut image = encoder.new_image::<tiff::encoder::colortype::Gray8>(cols, rows)?;
        image.rows_per_strip(1)?;
        let tags = image.encoder();
        tags.write_tag(Tag::GeoKeyDirectoryTag, &projected_keys(32632)[..])?;
        tags.write_tag(Tag::ModelPixelScaleTag, &[1_f64, 1., 0.][..])?;
        let corner = [0_f64, 0., 0., 500_000., 5_299_500., 0.];
        tags.write_tag(Tag::ModelTiepointTag, &corner[..])?;
        let pixels: Vec<u8> = (0..cols * rows).map(|i| (i % 251) as u8).collect();
        image.write_data(&pixels)?;
    }
    file.set_position(0);
    Ok(file)
}

#[tokio::test]
async fn an_import_reads_each_strip_once_if_the_cache_holds_a_chunk_of_rows() -> Result<()> {
    let (cols, rows) = (2500, 300);
    let image = (cols * rows) as usize;
    for (budget, times) in [(image, 1), (image / 2, 3)] {
        let storage = icechunk::new_in_memory_storage().await?;
        let repo = icechunk::Repository::create(storage).execute().await?;
        let world = World::create(repo).await?;
        world
            .create_layer_with_type("cover", M1, "1", grid62::DataType::UInt8)
            .await?;
        let bytes = Cell::new(0);
        let file = striped(cols, rows)?;
        let file = Counted {
            file,
            bytes: &bytes,
        };
        let mut reader = GeoTiffReader::new(file, budget)?;
        bytes.set(0);
        // The raster covers three chunks side by side.
        world.write_geotiff("cover", M1, &mut reader).await?;
        assert_eq!(bytes.get(), times * image, "budget {budget}");
    }
    Ok(())
}

#[test]
fn the_cache_keeps_as_many_strips_as_the_budget_holds() -> Result<()> {
    let (cols, rows) = (300, 40);
    for kept in [1, 2, 7] {
        let bytes = Cell::new(0);
        let file = striped(cols, rows)?;
        let file = Counted {
            file,
            bytes: &bytes,
        };
        let mut reader = GeoTiffReader::new(file, kept as usize * 300 + 299)?;
        // Jump around the file, now and then back to a strip that may still be there.
        let mut n = 1_u32;
        let mut pixel = [0.];
        for _ in 0..3000 {
            n = n.wrapping_mul(2_654_435_761).wrapping_add(12_345);
            let (row, col) = (
                (n >> 16) % if n >> 31 == 0 { 9 } else { rows },
                (n >> 8) % cols,
            );
            reader.read_window(row..row + 1, col..col + 1, &mut pixel)?;
            assert_eq!(pixel[0], ((row * cols + col) % 251) as f32);
        }
        // What fits is not read again, and one strip more does not fit.
        let mut pixels = vec![0.; (cols * (kept + 1)) as usize];
        let (fits, all) = ((cols * kept) as usize, pixels.len());
        reader.read_window(20..20 + kept, 0..cols, &mut pixels[..fits])?;
        bytes.set(0);
        reader.read_window(20..20 + kept, 0..cols, &mut pixels[..fits])?;
        assert_eq!(bytes.get(), 0);
        reader.read_window(20..21 + kept, 0..cols, &mut pixels)?;
        reader.read_window(20..21 + kept, 0..cols, &mut pixels)?;
        assert!(
            bytes.get() > 300 && bytes.get() <= 2 * all,
            "{}",
            bytes.get()
        );
    }
    Ok(())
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
    let repo = icechunk::Repository::create(storage).execute().await?;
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
    let repo = icechunk::Repository::create(storage).execute().await?;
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

fn projected_keys(epsg: u16) -> [u16; 20] {
    [
        1, 1, 0, 4, 1024, 0, 1, 1, 1025, 0, 1, 1, 3072, 0, 1, epsg, 3076, 0, 1, 9001,
    ]
}

fn projected(epsg: u16, origin: [f64; 3]) -> Result<Cursor<Vec<u8>>> {
    tiled_at([2, 2], origin, &projected_keys(epsg), 1, false)
}

#[test]
fn inspect_before_decode_and_reject_unsupported_metadata() -> Result<()> {
    let origin = [667_200., 6_655_300., 100.];
    let foreign = projected(25833, origin)?;
    let info = GeoTiffInfo::read(foreign.clone())?;
    assert_eq!(info.epsg, 25833);
    assert_eq!(info.shape, [2, 2]);
    assert_eq!(info.transform, [100., 0., 667_200., 0., -100., 6_655_300.]);
    assert_eq!(info.registration, 1);
    assert_eq!(
        info.sample_type,
        Some(tiff::decoder::DecodingSampleType::U8)
    );
    assert_eq!(info.compression, 1);
    assert!(info.nodata.is_none());

    let zstd = tiled_at([2, 2], origin, &projected_keys(32632), 50000, false)?;
    assert_eq!(GeoTiffInfo::read(zstd.clone())?.compression, 50000);
    assert!(matches!(
        GeoTiffReader::new(zstd.clone(), 4),
        Err(GeoTiffError::UnsupportedCompression(50000))
    ));
    assert!(matches!(
        GeoTiff::read(zstd),
        Err(GeoTiffError::UnsupportedCompression(50000))
    ));

    let mut feet = projected_keys(32632);
    feet[19] = 9002;
    let mut conflicting = projected_keys(32632).to_vec();
    conflicting[3] += 1;
    conflicting.extend([2048, 0, 1, 4258]); // ETRS89 base CRS
    let mut duplicate = projected_keys(32632).to_vec();
    duplicate[3] += 1;
    duplicate.extend([3072, 0, 1, 32633]);
    for file in [foreign, projected(32700, origin)?] {
        assert!(matches!(
            GeoTiff::read(file),
            Err(GeoTiffError::NeedsConversion(_))
        ));
    }
    for file in [
        tiled_at([2, 2], origin, &feet, 1, false)?,
        tiled_at([2, 2], origin, &conflicting, 1, false)?,
        tiled_at([2, 2], origin, &duplicate, 1, false)?,
        projected(32732, [667_200., -100., 10.])?,
        projected(32632, [500_000., 9_400_000., 100.])?,
    ] {
        assert!(matches!(
            GeoTiffReader::new(file.clone(), 4),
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
fn projected_outer_edges_and_internal_ties() -> Result<()> {
    let file = projected(32632, [667_200., 6_655_300., 100.])?;
    let mut stream = GeoTiffReader::new(file.clone(), 4)?;
    let eager = GeoTiff::read(file)?;
    // Reference points from cs2cs +proj=utm +zone=32 +datum=WGS84
    // +to +proj=longlat +datum=WGS84 -f %.14f.
    for (lon, lat, expected) in [
        (11.99837910707542, 60.00088610416342, Some(0.)), // NW corner
        (12.00195994534153, 60.00080470313985, None),     // east
        (11.99821668159932, 59.99909271108314, None),     // south
        (12.00008826515345, 59.99994872079442, Some(2.)), // 667300, 6655200
        (11.99923369819411, 60.00041741516804, Some(0.)), // first centre
        (12., 60., Some(0.)),
        (f64::NAN, 60., None),
    ] {
        assert_eq!(stream.sample(lon, lat)?, expected, "{lon}, {lat}");
        assert_eq!(eager.sample(lon, lat), expected, "{lon}, {lat}");
    }
    Ok(())
}

#[test]
fn projected_envelopes_follow_curved_edges_and_wrap_the_date_line() -> Result<()> {
    let curved = GeoTiff::read(projected(32632, [300_000., 6_600_000., 200_000.])?)?;
    // At the central meridian the northern edge is over 5 km farther
    // north than either corner. This point is one metre inside the edge.
    assert_eq!(curved.sample(9., 59.53834014855997), Some(1.));
    let [west, _, _, north] = curved.bounds();
    assert_eq!(curved.sample(west, north), None);

    let wrap = GeoTiff::read(projected(32660, [833_900., 300., 100.])?)?;
    assert!(wrap.bounds()[2] < wrap.bounds()[0]);
    assert_eq!(wrap.sample(179.9999, 0.0025), Some(0.));
    assert_eq!(wrap.sample(-179.9995, 0.0025), Some(1.));
    assert_eq!(wrap.sample(0., 0.0025), None);
    Ok(())
}

#[tokio::test]
async fn projected_partial_tiles_fill_overlap_and_southern_storage() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M100, "m").await?;
    let before = world.latest().await?;
    let file = projected(32632, [667_200., 6_655_300., 100.])?;
    let mut reader = GeoTiffReader::new(file, 4)?;
    let both = world.write_geotiff("height", M100, &mut reader).await?;
    assert_eq!(
        world.repository().lookup_snapshot(&both).await?.parent_id,
        Some(before)
    );
    for (zone, col) in [(32, 5672), (33, 2326)] {
        let window = Window::new(Zone::new(zone)?, M100, 27447, col, 2, 2)?;
        assert_eq!(
            world.read_at(&both, "height", window).await?,
            [0., 1., 1., 2.]
        );
    }

    // PROJ gives 317209.828 E, 7759886.902 N in 57S. The same centre in
    // storage uses the signed northing, with no 10,000,000 m offset.
    let file = projected(32757, [317_100., 7_760_000., 100.])?;
    let mut reader = GeoTiffReader::new(file.clone(), 4)?;
    assert_eq!(reader.info().epsg, 32757);
    assert_eq!(reader.sample(157.25, -20.25)?, Some(2.));
    assert_eq!(GeoTiff::read(file)?.sample(157.25, -20.25), Some(2.));
    let southern = world.write_geotiff("height", M100, &mut reader).await?;
    let window = Window::new(Zone::new(57)?, M100, 116400, 2171, 2, 2)?;
    assert_eq!(
        world.read_at(&southern, "height", window).await?,
        [0., 1., 1., 2.]
    );
    Ok(())
}

// Number the pixels, except for one in seven that holds the missing code. The CRS is a
// UTM zone or EPSG:4326.
fn numbered(
    epsg: u16,
    [west, north, step]: [f64; 3],
    [rows, cols]: [u32; 2],
    nodata: Option<&str>,
) -> Result<Cursor<Vec<u8>>> {
    let pixels: Vec<f32> = (0..rows * cols)
        .map(|i| if i % 7 == 3 { -9999. } else { i as f32 })
        .collect();
    let mut file = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut file)?;
        let mut image = encoder.new_image::<tiff::encoder::colortype::Gray32Float>(cols, rows)?;
        let tags = image.encoder();
        let degrees = [
            1_u16, 1, 0, 3, 1024, 0, 1, 2, 1025, 0, 1, 1, 2048, 0, 1, 4326,
        ];
        if epsg == 4326 {
            tags.write_tag(Tag::GeoKeyDirectoryTag, &degrees[..])?;
        } else {
            tags.write_tag(Tag::GeoKeyDirectoryTag, &projected_keys(epsg)[..])?;
        }
        tags.write_tag(Tag::ModelPixelScaleTag, &[step, step, 0.][..])?;
        tags.write_tag(Tag::ModelTiepointTag, &[0_f64, 0., 0., west, north, 0.][..])?;
        if let Some(code) = nodata {
            tags.write_tag(Tag::GdalNodata, code)?;
        }
        image.write_data(&pixels)?;
    }
    file.set_position(0);
    Ok(file)
}

// Both kinds of GeoTIFF import skip the projections for cells in the source's own zone,
// and for most others. The geographic writer still projects every cell, so all of them
// must select the same pixels.
async fn compare_with_geographic_sampling(
    epsg: u16,
    origin: [f64; 3],
    shape: [u32; 2],
    level: Level,
    policy: NoDataPolicy,
) -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    let tagged = numbered(epsg, origin, shape, Some("-9999"))?;
    let mut reader = GeoTiffReader::new(tagged.clone(), 1 << 20)?;
    let source = GeoTiff::read(tagged)?;
    let codes = GeoTiff::read(numbered(epsg, origin, shape, None)?)?;
    let sample = |lon, lat| {
        if matches!(policy, NoDataPolicy::Preserve) {
            return source.sample(lon, lat);
        }
        let code = codes.sample(lon, lat)?;
        Some(if code == -9999. { f32::NAN } else { code })
    };
    let bounds = source.bounds();
    let mut results = Vec::new();
    for name in ["reader", "raster", "geographic"] {
        world.create_layer(name, level, "m").await?;
        let before = world
            .write_from(name, bounds, level, |_, _| Some(-1.))
            .await?;
        let clear = matches!(policy, NoDataPolicy::Clear);
        let after = match name {
            "reader" => {
                world
                    .write_geotiff_with_policy(name, level, &mut reader, policy)
                    .await?
            }
            // A decoded image only preserves. This one holds the code as a value.
            "raster" if clear => world.write_raster(name, level, &codes).await?,
            "raster" => world.write_raster(name, level, &source).await?,
            _ => world.write_from(name, bounds, level, sample).await?,
        };
        let windows = world.changed_windows(&before, &after, name).await?;
        assert!(!windows.is_empty());
        let mut cells = Vec::new();
        for &window in &windows {
            let values = world.read_at(&after, name, window).await?;
            let valid = |v: f32| !v.is_nan() && v != -9999.;
            cells.extend(values.into_iter().map(|v| valid(v).then_some(v)));
        }
        results.push((windows, cells));
    }
    assert!(results[0] == results[2], "reader, EPSG:{epsg} {origin:?}");
    assert!(results[1] == results[2], "raster, EPSG:{epsg} {origin:?}");
    Ok(())
}

#[tokio::test]
async fn shared_zones_match_geographic_sampling_at_any_offset() -> Result<()> {
    let compare = compare_with_geographic_sampling;
    let origin = [512_345.678, 5_283_119.431, 37.3];
    compare(32632, origin, [50, 90], M25, NoDataPolicy::Clear).await?;
    let origin = [512_345.678, 5_283_119.431, 137.3];
    compare(32732, origin, [50, 90], M100, NoDataPolicy::Preserve).await?;
    // Every cell centre falls on a corner shared by four pixels.
    let origin = [499_950., 5_299_950., 100.];
    compare(32732, origin, [30, 40], M100, NoDataPolicy::Clear).await
}

#[tokio::test]
async fn shared_zones_match_geographic_sampling_past_the_overlap() -> Result<()> {
    let compare = compare_with_geographic_sampling;
    // At 60° the strip ends 167 km from its meridian and the overlap 172 km.
    let origin = [655_012.5, 6_660_037.5, 100.];
    compare(32632, origin, [40, 250], M100, NoDataPolicy::Clear).await?;
    let origin = [655_012.5, 3_350_037.5, 100.];
    compare(32732, origin, [40, 250], M100, NoDataPolicy::Preserve).await
}

#[tokio::test]
async fn shared_zones_match_geographic_sampling_at_grid_limits() -> Result<()> {
    let compare = compare_with_geographic_sampling;
    // Cross the date line, just north of the equator.
    let origin = [825_000., 3_000., 100.];
    compare(32660, origin, [30, 160], M100, NoDataPolicy::Clear).await?;
    // Cross the central meridian, just south of 84°N.
    let origin = [470_000., 9_328_000., 250.];
    compare(32633, origin, [40, 240], M100, NoDataPolicy::Clear).await
}

#[tokio::test]
async fn files_in_degrees_match_geographic_sampling() -> Result<()> {
    let compare = compare_with_geographic_sampling;
    // Pixels of about 4 and 90 m.
    let origin = [9.012_34, 48.056_78, 0.000_05];
    compare(4326, origin, [260, 300], M25, NoDataPolicy::Clear).await?;
    let origin = [-70.512_3, -33.456_7, 0.000_8];
    compare(4326, origin, [30, 40], M10, NoDataPolicy::Preserve).await?;
    // Past the overlap on both sides of 12°E.
    let origin = [11.9, 48.05, 0.001];
    compare(4326, origin, [60, 220], M50, NoDataPolicy::Clear).await?;
    // Across the equator, where a zone ends too.
    let origin = [5.98, 0.03, 0.000_3];
    compare(4326, origin, [200, 130], M25, NoDataPolicy::Clear).await
}

#[tokio::test]
async fn files_in_degrees_match_geographic_sampling_at_grid_limits() -> Result<()> {
    let compare = compare_with_geographic_sampling;
    // Up to the date line from both sides. Each fills the overlap of the other zone too.
    let origin = [179.7, 60., 0.002];
    compare(4326, origin, [50, 150], M100, NoDataPolicy::Clear).await?;
    let origin = [-180., -16.5, 0.001];
    compare(4326, origin, [90, 110], M100, NoDataPolicy::Preserve).await?;
    // Up to 84°N.
    let origin = [14.2, 84., 0.003];
    compare(4326, origin, [60, 300], M100, NoDataPolicy::Clear).await
}

// The cells lie in the zones next to that of the file, most of them far from it.
#[tokio::test]
async fn files_from_another_zone_match_geographic_sampling() -> Result<()> {
    let compare = compare_with_geographic_sampling;
    let origin = [880_012.3, 5_330_045.6, 37.3];
    compare(32632, origin, [80, 90], M10, NoDataPolicy::Clear).await?;
    let origin = [120_003.2, 6_650_017.9, 7.1];
    compare(32733, origin, [200, 210], M25, NoDataPolicy::Preserve).await?;
    // Across the date line, from zone 60 into zone 1.
    let origin = [832_000., 1_505_000., 53.7];
    compare(32660, origin, [60, 200], M50, NoDataPolicy::Clear).await
}

// One 100 m pixel over zone 32, row 27447, column 5672.
fn tagged_pixel<C: tiff::encoder::colortype::ColorType>(
    value: C::Inner,
    nodata: &str,
) -> Result<Cursor<Vec<u8>>>
where
    [C::Inner]: tiff::encoder::TiffValue,
{
    let mut file = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut file)?;
        let mut image = encoder.new_image::<C>(1, 1)?;
        let tags = image.encoder();
        tags.write_tag(Tag::GeoKeyDirectoryTag, &projected_keys(32632)[..])?;
        tags.write_tag(Tag::ModelPixelScaleTag, &[100_f64, 100., 0.][..])?;
        tags.write_tag(
            Tag::ModelTiepointTag,
            &[0_f64, 0., 0., 667_200., 6_655_300., 0.][..],
        )?;
        tags.write_tag(Tag::GdalNodata, nodata)?;
        image.write_data(&[value])?;
    }
    file.set_position(0);
    Ok(file)
}

#[test]
fn reject_nodata_that_rounds_to_an_integer_sample() -> Result<()> {
    use tiff::encoder::colortype::{Gray8, Gray16, GrayI16};

    for file in [
        tagged_pixel::<Gray8>(0, "1e-50")?,
        tagged_pixel::<Gray8>(254, "254.000001")?,
        tagged_pixel::<Gray16>(65535, "65535.00000000000000001")?,
        tagged_pixel::<GrayI16>(-32768, "-32768.000001")?,
        tagged_pixel::<GrayI16>(0, "-1e-400")?,
    ] {
        for error in [
            GeoTiffInfo::read(file.clone()).unwrap_err(),
            GeoTiff::read(file.clone()).unwrap_err(),
            GeoTiffReader::new(file, 4).err().unwrap(),
        ] {
            assert!(
                matches!(error, GeoTiffError::Unsupported(reason) if reason.contains("GDAL_NODATA"))
            );
        }
    }
    Ok(())
}

#[test]
fn preserve_exact_integer_and_float_nodata_semantics() -> Result<()> {
    use tiff::encoder::colortype::{Gray8, Gray16, Gray32Float, GrayI16};

    for (file, expected) in [
        (tagged_pixel::<Gray8>(254, "2.54e2")?, None),
        (tagged_pixel::<Gray8>(0, "-0.0e-400")?, None),
        (tagged_pixel::<Gray16>(65535, "655350E-1")?, None),
        (tagged_pixel::<GrayI16>(-32768, "-32768.0")?, None),
        (tagged_pixel::<Gray8>(0, "-9999")?, Some(0.)),
        (tagged_pixel::<Gray8>(254, "254.125")?, Some(254.)),
        (tagged_pixel::<Gray16>(0, "NaN")?, Some(0.)),
        (tagged_pixel::<Gray32Float>(254., "254.000001")?, None),
    ] {
        let eager = GeoTiff::read(file.clone())?;
        let mut stream = GeoTiffReader::new(file, 4)?;
        let (lon, lat) = (11.99923369819411, 60.00041741516804);
        assert_eq!(eager.sample(lon, lat), expected);
        assert_eq!(stream.sample(lon, lat)?, expected);
    }
    Ok(())
}

#[test]
fn nodata_past_the_float32_range_matches_its_largest_value_and_infinity() -> Result<()> {
    use tiff::encoder::colortype::{Gray32Float, GrayI16};

    const BELOW: &str = "-1.7976931348623157e+308";
    const LOWEST: &str = "-3.4028234663852886e+38";
    let float = tagged_pixel::<Gray32Float>;
    let inf = f32::INFINITY;
    for (file, expected) in [
        // A tag and pixel that GDAL can pair when it converts Float64 rasters.
        (float(-inf, BELOW)?, None),
        (float(f32::MIN, BELOW)?, None),
        (float(-inf, LOWEST)?, None),
        (float(f32::MIN, LOWEST)?, None),
        (float(f32::MAX, "1.7976931348623157e+308")?, None),
        // Anything else is a measurement.
        (float(f32::MIN.next_up(), BELOW)?, Some(f32::MIN.next_up())),
        (float(f32::MAX, BELOW)?, Some(f32::MAX)),
        (float(f32::MIN, "-9999")?, Some(f32::MIN)),
        (float(-inf, "nan")?, Some(-inf)),
        (tagged_pixel::<GrayI16>(-32768, BELOW)?, Some(-32768.)),
    ] {
        let eager = GeoTiff::read(file.clone())?;
        let mut stream = GeoTiffReader::new(file, 4)?;
        let (lon, lat) = (11.99923369819411, 60.00041741516804);
        assert_eq!(eager.sample(lon, lat), expected, "{:?}", eager.info());
        assert_eq!(stream.sample(lon, lat)?, expected);
        let mut window = [0.];
        stream.read_window(0..1, 0..1, &mut window)?;
        assert_eq!((!window[0].is_nan()).then_some(window[0]), expected);
    }
    Ok(())
}

#[tokio::test]
async fn ambiguous_nodata_cannot_clear_an_existing_observation() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M100, "m").await?;
    let cell = Window::new(Zone::new(32)?, M100, 27447, 5672, 1, 1)?;
    let before = world.write("height", cell, &[42.]).await?;
    let file = tagged_pixel::<tiff::encoder::colortype::Gray8>(0, "1e-50")?;
    let result = async {
        let mut source = GeoTiffReader::new(file, 4)?;
        world
            .write_geotiff_with_policy("height", M100, &mut source, NoDataPolicy::Clear)
            .await
    }
    .await;
    assert!(matches!(
        result,
        Err(Error::GeoTiff(GeoTiffError::Unsupported(_)))
    ));
    assert_eq!(world.latest().await?, before);
    assert_eq!(world.read("height", cell).await?, [42.]);
    Ok(())
}
