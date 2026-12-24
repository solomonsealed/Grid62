//! Import the Sierra Nevada excerpt described in README.md and render both zones.

mod hillshade;

use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use grid62::{GeoTiff, Level, MosaicGrid, Reduction, Window, World, Zone, icechunk};

const BOUNDS: [f64; 4] = [-120.30, 38.50, -119.70, 38.80];
const LAYER: &str = "elevation";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output] = args.as_slice() else {
        return Err("usage: survey <sierra.tif> <new output directory>".into());
    };
    let dem = GeoTiff::read(BufReader::new(File::open(input)?))?;
    if dem
        .bounds()
        .into_iter()
        .zip(BOUNDS)
        .any(|(a, b)| (a - b).abs() > 1e-8)
    {
        return Err("expected the Sierra Nevada excerpt described in README.md".into());
    }

    // Require a new directory so running this example never overwrites a survey.
    let output = Path::new(output);
    fs::create_dir(output)?;
    let storage = icechunk::new_local_filesystem_storage(&output.join("icechunk")).await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer(LAYER, Level::M50, "m").await?;
    let original = world
        .write_from(LAYER, dem.bounds(), Level::M50, |lon, lat| {
            dem.sample(lon, lat)
        })
        .await?;
    println!("Survey snapshot {original}");

    // Control points calculated independently with PROJ. Each tuple contains
    // the UTM zone, column and WGS 84 centre of a 50 m cell in row 102367.
    for (zone, col, lon, lat) in [
        (10, 12_873, -120.1999358011, 38.6496999495),
        (11, 3_127, -119.7994902867, 38.6497136958),
    ] {
        let cell = Window::new(Zone::new(zone)?, Level::M50, 102_367, col, 1, 1)?;
        let height = dem.sample(lon, lat).ok_or("missing reference elevation")?;
        assert_eq!(world.read_at(&original, LAYER, cell).await?, [height]);
        println!("Zone {zone}, row 102367, column {col} = {height:.3} m");
    }

    // Stay just inside the sampled footprint so edge pixels have neighbours.
    let bounds = [-120.299, 38.501, -119.701, 38.799];
    let shape = [600, 940];
    let cells = world
        .at(&original)
        .await?
        .sample(LAYER, &MosaicGrid::geographic(bounds, shape)?)
        .await?;
    // Local metres per degree at the midpoint (38.65°N).
    let spacing = [
        (bounds[2] - bounds[0]) * 87_052.0 / shape[1] as f64,
        (bounds[3] - bounds[1]) * 111_009.0 / shape[0] as f64,
    ];
    hillshade::render(&output.join("relief.ppm"), &cells, shape, spacing)?;

    let built = world.rebuild_overviews(LAYER, Reduction::Mean).await?;
    let zone = Zone::new(10)?;
    let parent = Window::new(zone, Level::M100, 102_367 / 2, 12_873 / 2, 1, 1)?;
    let overview = world.read_overview_at(&built, LAYER, parent).await?;
    assert_eq!(overview.source, original);
    println!("100 m mean = {:.3} m", overview.values[0]);

    // Apply a synthetic correction outside the overlap. The saved survey and
    // its overview remain available even after the branch moves forward.
    let cell = Window::new(zone, Level::M50, 102_367, 12_873, 1, 1)?;
    let before = world.read_at(&original, LAYER, cell).await?[0];
    let edited = world.write(LAYER, cell, &[before + 0.5]).await?;
    let old = world.read_at(&original, LAYER, cell).await?[0];
    let new = world.read_at(&edited, LAYER, cell).await?[0];
    assert_eq!((old, new), (before, before + 0.5));
    println!("Edited snapshot {edited}");
    println!("Zone 10 correction from {old:.3} m to {new:.3} m");
    Ok(())
}
