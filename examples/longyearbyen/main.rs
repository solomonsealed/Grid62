//! Compare two real, externally prepared Svalbard elevation crops.
//! See README.md for input attribution, registration and limitations.

use std::{
    env,
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::Path,
};

use grid62::{
    GeoTiffReader, Level, Window, World, Zone,
    icechunk::{self, Repository},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const LAYER: &str = "elevation";
const LEVEL: Level = Level::M20;

// This deliberately small example expects complete observations on both dates.
// A patch import would otherwise retain an old height in a later survey gap.
fn crop(path: &Path) -> Result<GeoTiffReader<BufReader<File>>> {
    let mut reader = GeoTiffReader::new(BufReader::new(File::open(path)?), 1 << 20)?;
    if reader.shape() != [256, 256]
        || reader
            .bounds()
            .into_iter()
            .zip([15.50, 78.04, 15.60, 78.06])
            .any(|(a, b)| (a - b).abs() > 1e-8)
    {
        return Err("expected the 256 × 256 crop in the Longyearbyen guide".into());
    }
    let mut pixels = vec![0.; 256 * 256];
    reader.read_window(0..256, 0..256, &mut pixels)?;
    if pixels.iter().any(|v| !v.is_finite()) {
        return Err("expected a fully observed crop on each date".into());
    }
    Ok(reader)
}

fn site() -> Result<Window> {
    // EPSG:32633, outer edges E 511800..513600 and N 8663100..8664900.
    Ok(Window::new(Zone::new(33)?, LEVEL, 36_755, 20_590, 90, 90)?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [inputs, output] = args.as_slice() else {
        return Err("usage: longyearbyen INPUT_DIRECTORY NEW_OUTPUT_DIRECTORY".into());
    };
    let inputs = Path::new(inputs);
    let mut first = crop(&inputs.join("crop-DEM_1990.tif"))?;
    let mut second = crop(&inputs.join("crop-DEM_2009_ref.tif"))?;
    let output = Path::new(output);
    fs::create_dir(output)?;
    let storage = icechunk::new_local_filesystem_storage(&output.join("icechunk")).await?;
    let repo = Repository::create(None, storage.clone(), Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer(LAYER, LEVEL, "m").await?;
    let before = world.write_geotiff(LAYER, LEVEL, &mut first).await?;
    let after = world.write_geotiff(LAYER, LEVEL, &mut second).await?;
    drop(world);

    let world = World::open(Repository::open(None, storage, Default::default()).await?).await?;
    let window = site()?;
    let a = world.read_at(&before, LAYER, window).await?;
    let b = world.read_at(&after, LAYER, window).await?;
    if a.iter().chain(&b).any(|h| !h.is_finite()) {
        return Err("missing sample in the comparison area".into());
    }
    let transform = window.transform();
    let [dx, _, west, _, dy, north] = transform;
    let mut table = BufWriter::new(File::create_new(output.join("samples.tsv"))?);
    writeln!(table, "easting\tnorthing\t1990_m\t2009_m\tdifference_m")?;
    for (i, (&earlier, &later)) in a.iter().zip(&b).enumerate() {
        let x = west + dx * ((i % window.cols()) as f64 + 0.5);
        let y = north + dy * ((i / window.cols()) as f64 + 0.5);
        let dz = f64::from(later) - f64::from(earlier);
        writeln!(table, "{x}\t{y}\t{earlier}\t{later}\t{dz}")?;
    }
    table.flush()?;
    let metadata = serde_json::json!({
        "expected_source": "Norwegian Polar Institute via GlacioHack/xdem-data, Longyearbyen",
        "expected_revision": "b09c2758d6204a73bbea8eecac776dc500517144",
        "license": "https://creativecommons.org/licenses/by/4.0/",
        "processing": "cropped and resampled by nearest neighbour via EPSG:4326",
        "vertical_reference": "not independently verified",
        "layer": LAYER, "units": "m", "epsg": 32633,
        "transform": transform, "shape": [window.rows(), window.cols()],
        "1990": before.to_string(), "2009": after.to_string()
    });
    serde_json::to_writer_pretty(File::create_new(output.join("snapshots.json"))?, &metadata)?;
    println!("1990 snapshot {before}, 2009 snapshot {after}");
    println!(
        "Compared {} centres. First pair {:.3} m and {:.3} m.",
        a.len(),
        a[0],
        b[0]
    );
    Ok(())
}

#[test]
fn comparison_matches_the_independent_reference_extent() -> Result<()> {
    let window = site()?;
    assert_eq!(
        window.transform(),
        [20., 0., 511_800., 0., -20., 8_664_900.]
    );
    assert_eq!([window.rows(), window.cols()], [90; 2]);
    Ok(())
}
