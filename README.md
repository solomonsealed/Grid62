# Grid62

Grid62 is a Rust library for maps made of numbers, such as ground heights or
land cover. It works in metres anywhere on Earth and keeps every version you
save.

## Overview

A map like this is called a raster. It is a grid of cells with one value in
each.

- **Cells have a fixed size in metres**, from 10 cm to 1 km. A 1 m cell is the
  same size in Nairobi as in Oslo.
- **You look up places by longitude and latitude.** Grid62 picks the right map
  projection and finds the cells.
- **Every change is saved as a snapshot.** Correct a height today and you can
  still read last week's map exactly as it was.
- **Small changes stay small.** Cells are stored in chunks of 1,000 × 1,000,
  and an edit writes only the chunks it changes.
- **The format is open.** Your data is [Zarr](https://zarr.dev/) in an
  [Icechunk](https://icechunk.io/) repository, on your disk or on S3. Python
  can read it without Grid62.

## Why Grid62?

### What is UTM?

Longitude and latitude are angles, not distances. One degree of longitude is
111 km wide at the equator, 56 km in Oslo and nothing at the poles. If you
space a grid in degrees, its cells get narrower as you move away from the
equator, and every slope, area and volume needs a correction.

UTM (Universal Transverse Mercator) avoids this by using many small maps
instead of one big one. It cuts the world into 60 zones, each 6° wide, and
flattens each zone on its own. A position is then a number of metres east and
a number of metres north. Because the zones are narrow, distances in them are
off by at most 1 m per kilometre.

The areas around the poles have two maps of their own, called UPS (Universal
Polar Stereographic). That makes 62 maps, which gives Grid62 its name.

![World map with the 60 UTM zones numbered from west to east, Seattle in zone 10, and the two polar caps 61 and 62](docs/zones.svg)

### When is UTM a good choice?

UTM fits well when you

- measure things on the ground, such as heights, slopes, areas or volumes
- have data that already uses it, such as Sentinel-2 images and many drone
  and lidar surveys
- have sites in different parts of the world and want the same cell size at
  each one

Something simpler is enough when you

- study whole continents in cells larger than 1 km (use a grid in degrees)
- only need a background for a web map (use existing map tiles)
- have one small site and never need an older version (use a GeoTIFF file)

### What does Grid62 add?

UTM zones do not line up with each other, so a site on a boundary ends up on
two separate maps. Grid62 lets each zone reach 5 km into its neighbours. It
saves both sides in one step and reads them back as one picture.

In this picture from the [Sierra Nevada example](examples/survey/README.md),
the left half is stored in zone 10 and the right half in zone 11.

![Shaded relief of the Sierra Nevada with no visible seam between UTM zones 10 and 11](docs/sierra.jpg)

### Use cases

- **Measure change.** Survey a quarry, building site or landslide twice and
  work out [how much ground was added and removed](examples/volume/README.md).
- **Show what a decision was based on.** Keep the snapshot ID with your report
  and anyone can reopen the
  [heights as they were that day](examples/history/README.md).
- **Follow slow change.** Compare maps made years apart, such as
  [Svalbard in 1990 and 2009](examples/longyearbyen/README.md).
- **Take back a bad survey.** Withdraw a flight and
  [restore the measurements it replaced](examples/lineage/README.md).
- **Redraw only what changed.** After a correction, find the
  [map tiles that need an update](examples/impact/README.md).

## Quick start

You need [Rust](https://rustup.rs/) 1.93 or later. Create a project, then add
Grid62 and the async runtime Tokio.

```sh
cargo new terrain
cd terrain
cargo add grid62
cargo add tokio --features macros,rt-multi-thread
```

Replace `src/main.rs` with this program. It stores heights for part of
Seattle, corrects one of them and reads both versions.

```rust,no_run
use grid62::{
    Level, Window, World,
    icechunk::{Repository, new_local_filesystem_storage},
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Create a repository in a new folder called "heights".
    let storage = new_local_filesystem_storage("heights".as_ref()).await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;

    // A layer holds one kind of value, here heights in metres in 1 m cells.
    world.create_layer("elevation", Level::M1, "m").await?;

    // Set an area to 42 m. Its bounds are west, south, east and north in degrees.
    let area = Window::around([-122.309, 47.656, -122.306, 47.658])?;
    let survey = vec![42.0; area.rows() * area.cols()];
    let first = world.write("elevation", area, &survey).await?;

    // Correct the cell at one point. Each write returns the ID of its snapshot.
    let cell = Window::at_point(-122.3075, 47.657, Level::M1)?;
    let second = world.write("elevation", cell, &[42.5]).await?;

    // Read that cell from both snapshots.
    let before = world.read_at(&first, "elevation", cell).await?;
    let after = world.read_at(&second, "elevation", cell).await?;
    println!("{} m before, {} m after", before[0], after[0]);
    Ok(())
}
```

`cargo run` prints

```text
42 m before, 42.5 m after
```

The data stays in the `heights` folder, so a second run stops with an error. To
continue with saved data, open the repository instead of creating it. Its
layers are already there.

```rust,ignore
let repo = Repository::open(None, storage, Default::default()).await?;
let world = World::open(repo).await?;
```

### Load a GeoTIFF

Most rasters come as GeoTIFF files. Run `cargo add grid62 --features geotiff`
to turn on the reader. This function adds a file to the `elevation` layer.

```rust,no_run
use std::{fs::File, io::BufReader};

use grid62::{GeoTiffReader, Level, World};

async fn load(world: &World, path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let file = BufReader::new(File::open(path)?);
    // Keep at most 64 MB of decoded pixels in memory.
    let mut survey = GeoTiffReader::new(file, 64 << 20)?;
    world
        .write_geotiff("elevation", Level::M1, &mut survey)
        .await?;
    Ok(())
}
```

`Level::M1` is the layer's cell size. When you create a layer, choose a size
close to that of your file.

Files can use longitude and latitude (EPSG:4326) or WGS 84 UTM. For most
others, the error message gives you the [GDAL](https://gdal.org/) command that
converts them.

### Use it without writing Rust

The [command line tool](https://github.com/solomonsealed/Grid62/blob/main/cli/README.md)
loads GeoTIFFs, compares surveys and exports maps you can open in QGIS.
[Download it](https://github.com/solomonsealed/Grid62/releases/latest) for
Linux and Windows (x86-64) or macOS (Apple silicon), or install it with Cargo.

```sh
cargo install --locked --git https://github.com/solomonsealed/Grid62 grid62-cli
grid62 --help
```

## What else you can do

| Task | Start with |
| --- | --- |
| Read an area that spans several zones | [`World::mosaic`][mosaic] |
| Save several edits or layers in one snapshot | [`World::update`][update] |
| See what changed between two snapshots | [`World::changed_windows`][changed_windows], [example](examples/changes.rs) |
| Store coarser copies for zooming out | [`World::rebuild_overviews`][rebuild_overviews], [guide](docs/guide.md#store-coarser-views) |
| Draw tiles for a web map | [`World::tile_rgba_at`][tile_rgba_at], [example](examples/xyz.rs) |
| Store your own data in the same snapshot | [`World::stage`][stage], [example](examples/session.rs) |
| Keep the data on S3 or Cloudflare R2 | [Example](https://github.com/solomonsealed/Grid62/blob/main/cloud/README.md) |
| Read the data in Python | [Guide](docs/guide.md#read-from-python) |

[mosaic]: https://docs.rs/grid62/latest/grid62/struct.World.html#method.mosaic
[update]: https://docs.rs/grid62/latest/grid62/struct.World.html#method.update
[changed_windows]: https://docs.rs/grid62/latest/grid62/struct.World.html#method.changed_windows
[rebuild_overviews]: https://docs.rs/grid62/latest/grid62/struct.World.html#method.rebuild_overviews
[tile_rgba_at]: https://docs.rs/grid62/latest/grid62/struct.World.html#method.tile_rgba_at
[stage]: https://docs.rs/grid62/latest/grid62/struct.World.html#method.stage

## Good to know

- **Save one change at a time.** Grid62 doesn't merge simultaneous saves yet.
  On S3, the second save fails with an error and you can repeat it. In a local
  folder, one of the two can be lost without an error, so let your programs
  take turns. Reading is always safe.
- **Count each place once.** Neighbouring zones both store the overlap between
  them. For totals across a boundary, read a mosaic and add up its cells.
- **Check the height reference.** Grid62 stores heights as you supply them.
  Before you compare two surveys, make sure both use the same vertical datum.
- **Grid62 uses Icechunk 2.2.2.** If you need a later release, you can
  [choose it yourself](docs/guide.md#use-a-newer-icechunk-release).

## Documentation

- [Guide](docs/guide.md) to every feature, with code
- [API reference](https://docs.rs/grid62)
- [Storage format](SPEC.md), for reading the data with other tools
- [Release notes](CHANGELOG.md)

## Contributing

Report problems and suggest features in the
[issues](https://github.com/solomonsealed/Grid62/issues). The
[contributing guide](https://github.com/solomonsealed/Grid62/blob/main/CONTRIBUTING.md)
lists the checks to run before you open a pull request.

## License

[Apache-2.0](LICENSE). See [NOTICE](NOTICE) for attribution.
