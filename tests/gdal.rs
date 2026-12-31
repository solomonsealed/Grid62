//! Errors for unsupported GeoTIFFs name the cause and a GDAL command that works.
#![cfg(feature = "geotiff")]

use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    process,
};

use grid62::{
    GeoTiff, GeoTiffError, GeoTiffInfo, GeoTiffReader, Level::M10, Window, World, Zone, icechunk,
};
use tiff::{
    TiffResult,
    decoder::DecodingSampleType,
    encoder::{
        DirectoryEncoder, TiffEncoder, TiffKindStandard, TiffValue,
        colortype::{ColorType, Gray8, Gray64Float, GrayI8, GrayI32, RGB8, RGBA8},
    },
    tags::Tag,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Tags<'a, 'b> = DirectoryEncoder<'a, &'b mut Cursor<Vec<u8>>, TiffKindStandard>;

// Coefficients of x = a·col + b·row + west and y = d·col + e·row + north.
type Affine = [f64; 6];
const NORTH_UP: Affine = [10., 0., 500_000., 0., -10., 6_650_030.];

const TO_FLOAT32: &str = "gdalwarp -r near -ot Float32 -dstnodata nan ";

struct Input {
    file: Vec<u8>,
    // How the diagnosis and the command in the error must start.
    found: &'static str,
    command: &'static str,
    // What the converted file must contain, and where.
    values: [f32; 12],
    affine: Affine,
}

fn keys(epsg: u16, registration: u16) -> [u16; 16] {
    [
        1,
        1,
        0,
        3,
        1024,
        0,
        1,
        1,
        1025,
        0,
        1,
        registration,
        3072,
        0,
        1,
        epsg,
    ]
}

// Write four columns and three rows in EPSG:32633. A matrix takes the place of
// the usual pixel scale and tiepoint, and `edit` can replace any other tag.
fn encode<C: ColorType>(
    samples: &[C::Inner],
    matrix: Option<Affine>,
    edit: impl FnOnce(&mut Tags) -> TiffResult<()>,
) -> Result<Vec<u8>>
where
    [C::Inner]: TiffValue,
{
    let mut file = Cursor::new(Vec::new());
    let mut encoder = TiffEncoder::new(&mut file)?;
    let mut image = encoder.new_image::<C>(4, 3)?;
    let tags = image.encoder();
    tags.write_tag(Tag::GeoKeyDirectoryTag, &keys(32633, 1)[..])?;
    if let Some([a, b, west, d, e, north]) = matrix {
        let matrix = [
            a, b, 0., west, d, e, 0., north, 0., 0., 0., 0., 0., 0., 0., 1.,
        ];
        tags.write_tag(Tag::ModelTransformationTag, &matrix[..])?;
    } else {
        let corner = [0., 0., 0., 500_000., 6_650_030., 0.];
        tags.write_tag(Tag::ModelPixelScaleTag, &[10., 10., 0.][..])?;
        tags.write_tag(Tag::ModelTiepointTag, &corner[..])?;
    }
    edit(tags)?;
    image.write_data(samples)?;
    Ok(file.into_inner())
}

fn inputs() -> Result<Vec<Input>> {
    let codes: [u8; 12] = std::array::from_fn(|i| i as u8 + 1);
    let plain = Input {
        file: Vec::new(),
        found: "",
        command: "",
        values: codes.map(f32::from),
        affine: NORTH_UP,
    };

    let colours: Vec<u8> = codes.iter().flat_map(|&code| [code, 100, 200]).collect();
    // The alpha band hides the sixth pixel, which holds 0.
    let mut veiled: Vec<u8> = codes
        .iter()
        .flat_map(|&code| [code, 100, 200, 255])
        .collect();
    veiled[20..24].fill(0);
    let mut seen = plain.values;
    seen[5] = f32::NAN;
    // The no-data code is below the range of Float32.
    let mut heights = codes.map(|code| f64::from(code) * 100.1);
    heights[5] = f64::MIN;
    let mut rounded = heights.map(|height| height as f32);
    rounded[5] = f32::NAN;
    let mut counts = codes.map(i32::from);
    counts[0] = 16_777_217;
    let signed = codes.map(|code| 6 - code as i8);
    let south_up = [10., 0., 500_000., 0., 10., 6_650_000.];
    // The smallest angle of a 3-4-5 triangle.
    let rotated = [8., 6., 500_000., 6., -8., 6_650_024.];

    Ok(vec![
        Input {
            file: encode::<RGB8>(&colours, None, |_| Ok(()))?,
            found: "3 bands",
            command: "gdal_translate -b 1 ",
            ..plain
        },
        Input {
            file: encode::<RGBA8>(&veiled, None, |tags| {
                tags.write_tag(Tag::ExtraSamples, 2_u16)
            })?,
            found: "an alpha band that can hide pixels",
            command: "gdalwarp -r near -ot Float32 -dstnodata nan input.tif masked.tif && gdal_translate -b 1 ",
            values: seen,
            ..plain
        },
        Input {
            file: encode::<Gray8>(&codes, None, |tags| {
                tags.write_tag(Tag::PhotometricInterpretation, 3_u16)?;
                tags.write_tag(Tag::ColorMap, &[0_u16; 768][..])
            })?,
            found: "a colour table",
            command: "gdal_translate -co PHOTOMETRIC=MINISBLACK ",
            ..plain
        },
        Input {
            file: encode::<Gray8>(&codes, None, |tags| {
                tags.write_tag(Tag::PhotometricInterpretation, 0_u16)
            })?,
            found: "WhiteIsZero samples",
            command: "gdal_translate -co PHOTOMETRIC=MINISBLACK ",
            ..plain
        },
        Input {
            file: encode::<Gray8>(&codes, None, |tags| {
                // The tiepoint is the first pixel's centre.
                let centre = [0., 0., 0., 500_005., 6_650_025., 0.];
                tags.write_tag(Tag::ModelTiepointTag, &centre[..])?;
                tags.write_tag(Tag::GeoKeyDirectoryTag, &keys(32633, 2)[..])
            })?,
            found: "PixelIsPoint",
            command: "gdal_translate -mo AREA_OR_POINT=Area ",
            ..plain
        },
        Input {
            file: encode::<Gray64Float>(&heights, None, |tags| {
                tags.write_tag(Tag::GdalNodata, "-1.7976931348623157e+308")
            })?,
            found: "64-bit floating-point samples",
            command: TO_FLOAT32,
            values: rounded,
            ..plain
        },
        Input {
            file: encode::<GrayI32>(&counts, None, |_| Ok(()))?,
            found: "32-bit signed integer samples",
            command: TO_FLOAT32,
            values: counts.map(|count| count as f32),
            ..plain
        },
        Input {
            file: encode::<GrayI8>(&signed, None, |_| Ok(()))?,
            found: "8-bit signed integer samples",
            command: TO_FLOAT32,
            values: signed.map(f32::from),
            ..plain
        },
        Input {
            file: encode::<Gray8>(&codes, Some(NORTH_UP), |_| Ok(()))?,
            found: "a ModelTransformationTag",
            command: "gdal_translate -co TILED=YES ",
            ..plain
        },
        Input {
            file: encode::<Gray8>(&codes, Some(south_up), |_| Ok(()))?,
            found: "rows from south to north",
            command: TO_FLOAT32,
            affine: south_up,
            ..plain
        },
        Input {
            file: encode::<Gray8>(&codes, Some(rotated), |_| Ok(()))?,
            found: "a rotated grid",
            command: TO_FLOAT32,
            affine: rotated,
            ..plain
        },
        Input {
            file: encode::<Gray8>(&codes, None, |tags| {
                tags.write_tag(Tag::GeoKeyDirectoryTag, &keys(25833, 1)[..])
            })?,
            found: "EPSG:25833",
            command: "gdalwarp -t_srs EPSG:4326 -r near -ot Float32 -dstnodata nan ",
            ..plain
        },
    ])
}

#[test]
fn errors_say_what_was_found_and_how_to_convert_it() -> Result<()> {
    let mut lossy = Vec::new();
    for input in inputs()? {
        let file = Cursor::new(&input.file);
        for error in [
            GeoTiff::read(file.clone()).unwrap_err(),
            GeoTiffReader::new(file, 1 << 10).err().unwrap(),
        ] {
            let GeoTiffError::NeedsConversion(text) = error else {
                panic!("{error}");
            };
            assert!(
                text.starts_with(&format!("found {}, expected ", input.found)),
                "{text}"
            );
            assert!(text.contains(&format!(" run {}", input.command)), "{text}");
            assert!(text.ends_with(".tif output.tif"), "{text}");
            if text.contains("repeats or drops") || text.contains("seven digits") {
                lossy.push(input.found);
            }
        }
    }
    lossy.dedup();
    let warned = [
        "64-bit floating-point samples",
        "32-bit signed integer samples",
        "a rotated grid",
        "EPSG:25833",
    ];
    assert_eq!(lossy, warned);
    Ok(())
}

#[test]
fn errors_offer_no_command_where_gdal_would_misplace_pixels() -> Result<()> {
    let flipped = encode::<Gray8>(&[1; 12], None, |tags| {
        tags.write_tag(Tag::Orientation, 4_u16)
    })?;
    let east_to_west = [-10., 0., 500_040., 0., -10., 6_650_030.];
    let mirrored = encode::<Gray8>(&[1; 12], Some(east_to_west), |_| Ok(()))?;
    for (file, found) in [
        (flipped, "found TIFF orientation 4, expected 1"),
        (mirrored, "found columns from east to west, expected"),
    ] {
        let text = GeoTiff::read(Cursor::new(file)).unwrap_err().to_string();
        assert!(text.contains(found) && !text.contains(" run "), "{text}");
    }
    Ok(())
}

#[test]
fn inspection_describes_samples_that_an_import_refuses() -> Result<()> {
    let file = encode::<Gray64Float>(&[1.5; 12], None, |_| Ok(()))?;
    let info = GeoTiffInfo::read(Cursor::new(&file))?;
    assert_eq!(info.sample_type, Some(DecodingSampleType::F64));
    assert_eq!(info.transform, NORTH_UP);
    assert!(GeoTiff::read(Cursor::new(&file)).is_err());
    Ok(())
}

fn shell(dir: &Path, command: &str) -> Result<()> {
    let run = process::Command::new("sh")
        .args(["-c", command])
        .current_dir(dir)
        .output()?;
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{command}: {stderr}");
    Ok(())
}

fn scratch(name: &str) -> Result<PathBuf> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

// The command at the end of the error for an unsupported file.
fn advice(file: &[u8]) -> Result<String> {
    let error = GeoTiff::read(Cursor::new(file)).unwrap_err().to_string();
    let start = error.find(" gdal").ok_or(error.as_str())?;
    Ok(error[start..].into())
}

// Run a command on `input.tif`, compare each converted pixel with the source
// at the same place, and import the result.
async fn convert(dir: &Path, input: &Input, command: &str) -> Result<()> {
    fs::write(dir.join("input.tif"), &input.file)?;
    shell(dir, command)?;
    let output = fs::read(dir.join("output.tif"))?;
    // gdalwarp does not replace an existing file.
    fs::remove_file(dir.join("output.tif"))?;
    if command.contains(" masked.tif") {
        fs::remove_file(dir.join("masked.tif"))?;
    }

    let mut survey = GeoTiffReader::new(Cursor::new(output), 1 << 20)?;
    let [rows, cols] = survey.shape();
    let [dx, _, west, _, dy, north] = survey.info().transform;
    let mut pixels = vec![0.; (rows * cols) as usize];
    survey.read_window(0..rows, 0..cols, &mut pixels)?;
    let projector = Zone::new(33)?.projector()?;
    let [a, b, left, d, e, top] = input.affine;
    for (row, line) in pixels.chunks(cols as usize).enumerate() {
        for (col, &pixel) in line.iter().enumerate() {
            let mut x = west + (col as f64 + 0.5) * dx;
            let mut y = north + (row as f64 + 0.5) * dy;
            if survey.info().epsg == 4326 {
                (x, y) = projector.project(x, y)?;
            }
            let (x, y) = (x - left, y - top);
            let source_col = (e * x - b * y) / (a * e - b * d);
            let source_row = (a * y - d * x) / (a * e - b * d);
            let inside = (0. ..4.).contains(&source_col) && (0. ..3.).contains(&source_row);
            let expected = if inside {
                input.values[source_row as usize * 4 + source_col as usize]
            } else {
                f32::NAN
            };
            assert!(
                pixel == expected || pixel.is_nan() && expected.is_nan(),
                "{command}: {pixel} instead of {expected} at row {row}, column {col}"
            );
        }
    }

    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M10, "m").await?;
    world.write_geotiff("height", M10, &mut survey).await?;
    let area = Window::new(Zone::new(33)?, M10, 274_990, 39_990, 20, 20)?;
    let mut cells = world.read("height", area).await?;
    cells.retain(|cell| !cell.is_nan());
    assert!(cells.len() > 8 && cells.iter().all(|cell| input.values.contains(cell)));
    Ok(())
}

#[tokio::test]
#[ignore = "runs gdal_translate and gdalwarp"]
async fn suggested_commands_make_each_input_importable() -> Result<()> {
    let dir = scratch("advice")?;
    for input in inputs()? {
        convert(&dir, &input, &advice(&input.file)?).await?;
    }

    // The test encoder cannot write these, so GDAL makes them. The masks hide the
    // last pixel, and the no-data value the first.
    let codes: [u8; 12] = std::array::from_fn(|i| i as u8 + 1);
    let mut veiled: Vec<u8> = codes.iter().flat_map(|&code| [code, 0, 0, 255]).collect();
    veiled[47] = 0;
    for (name, file) in [
        ("plain.tif", encode::<Gray8>(&codes, None, |_| Ok(()))?),
        ("veiled.tif", encode::<RGBA8>(&veiled, None, |_| Ok(()))?),
    ] {
        fs::write(dir.join(name), file)?;
    }
    let mask = "-b 1 -mask 4 --config GDAL_TIFF_INTERNAL_MASK YES";
    for (options, source, found, gaps) in [
        ("-co COMPRESS=ZSTD", "plain", "compression 50000", &[][..]),
        ("-co NBITS=4", "plain", "4-bit samples", &[]),
        (mask, "veiled", "a mask that can hide pixels", &[11]),
        (
            &format!("{mask} -a_nodata 1"),
            "veiled",
            "a mask that can hide pixels",
            &[0, 11],
        ),
    ] {
        shell(
            &dir,
            &format!("gdal_translate {options} {source}.tif made.tif"),
        )?;
        let file = fs::read(dir.join("made.tif"))?;
        let error = GeoTiff::read(Cursor::new(&file)).unwrap_err().to_string();
        assert!(error.contains(found), "{error}");
        let mut values = codes.map(f32::from);
        for &gap in gaps {
            values[gap] = f32::NAN;
        }
        let input = Input {
            file,
            found: "",
            command: "",
            values,
            affine: NORTH_UP,
        };
        convert(&dir, &input, &advice(&input.file)?).await?;
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "runs gdal_translate and gdalwarp"]
async fn gaps_stay_missing_after_a_conversion_from_float64() -> Result<()> {
    let dir = scratch("float64")?;
    let is_float64 = |input: &Input| input.found.starts_with("64-bit floating-point");
    let input = inputs()?.into_iter().find(is_float64).unwrap();
    // Without -dstnodata, the tag and the missing pixel can differ.
    for tool in ["gdal_translate", "gdalwarp"] {
        let command = format!("{tool} -ot Float32 input.tif output.tif");
        convert(&dir, &input, &command).await?;
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}
