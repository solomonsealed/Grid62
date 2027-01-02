# Grid62 guide

New to Grid62? Begin with the [quick start](../README.md#quick-start). Unless
a section says otherwise, its code runs in an async function that has a `World`
called `world`.

- [Repositories and snapshots](#repositories-and-snapshots)
- [Layers, windows and edits](#layers-windows-and-edits)
- [Draw a road across a zone boundary](#draw-a-road-across-a-zone-boundary)
- [Trace a point through time](#trace-a-point-through-time)
- [Map a survey correction](#map-a-survey-correction)
- [Read a projected mosaic](#read-a-projected-mosaic)
- [Store coarser views](#store-coarser-views)
- [Measure a small update](#measure-a-small-update)
- [Import a GeoTIFF](#import-a-geotiff)
- [Read from Python](#read-from-python)

## Repositories and snapshots

Grid62 re-exports the version of Icechunk it uses as `grid62::icechunk`.
To work with a local checkout, use `cargo add --path /path/to/grid62`.

This example assumes an async function with an empty `icechunk::Repository` called `repo`.

```rust
use grid62::{Level, Window, World};

let world = World::create(repo).await?;
world.create_layer("elevation", Level::M1, "m").await?;

// Bounds are west, south, east, north in WGS 84 degrees.
let area = Window::around([-122.309, 47.656, -122.306, 47.658])?;
let values = vec![42.0; area.rows() * area.cols()];
let snapshot = world.write("elevation", area, &values).await?;
let saved = world.read_at(&snapshot, "elevation", area).await?;
assert_eq!(saved, values);
```

Use `World::open(repo)` to reopen an existing Grid62 repository.
`World::read` reads the current tip of `main`. For a consistent view of several
layers, call `World::latest` once and pass that ID to each `read_at`.
Use `world.layer_info_at(&snapshot, "elevation").await?` to check one layer's
native cell size, storage type and units at that snapshot. If you already
have an Icechunk store, use `World::layer_info_in(&store, "elevation").await?`.

Try the [private S3 and R2 example](https://github.com/solomonsealed/Grid62/blob/main/cloud/README.md) to create a repository,
reopen it and verify an edit. It also runs locally against a disposable
Moto server with dummy credentials.

When you read or save a chunk on object storage, Icechunk puts the names of
the zone and layer and the position of the chunk into the `User-Agent` header.
The access logs of the bucket therefore show which areas a program uses.

Window reads, mosaics and tiles request up to 16 chunks at a time and decode
them one by one. On top of the returned values, allow for 16 compressed
chunks and one decoded chunk of up to 4 MB. To cancel a read, drop its future.
Its [requests stop](../examples/viewport/README.md#cancelled-reads) as well.

A mosaic also holds the addresses of up to 2²⁰ cells. They take 8 MB, or up to
70 MB if nearly every cell lies in another chunk. A mosaic with more cells is read
in parts. It keeps up to 16 decoded chunks, because the next part needs most of
them again.

Edits and imports request up to 16 stored chunks ahead of the one they change.
They compress and upload up to 8 changed ones at a time. On top of your values,
allow for 24 compressed chunks, for 9 decoded ones of up to 4 MB, and for 3 MB in
each of 8 compressors. An edit of a single chunk needs one of each. If you drop
the future before the commit, its requests and uploads stop. Builds of
[overviews](#store-coarser-views) work in the same way and need 8 MB more.

### Choose another Icechunk release

Grid62 uses Icechunk 2.6 by default. If your application needs another 2.x
release, from 2.5 on, turn off Grid62's default features and add that
release yourself.

```sh
cargo add grid62 --no-default-features
cargo add icechunk@~2.5.0 --no-default-features --features object-store-s3
```

Icechunk 2.5 and 2.6 compile only with one of the features `object-store-s3`,
`object-store-gcs`, `object-store-azure` or `object-store-http`, even for a
local repository.

### Upgrade from Grid62 0.1

Repositories open without a migration, and programs with Grid62 0.1.3 can
still read and update them. Your code needs these changes:

- Use Rust 1.95 or later.
- Open repositories the way Icechunk 2.6 does. Replace
  `Repository::create(None, storage, Default::default(), None, true)` with
  `Repository::create(storage).execute()`, and
  `Repository::open(None, storage, Default::default())` with
  `Repository::open(storage).execute()`. Other settings have methods such as
  `config`, which go before `execute`.
- Sample mosaics from a view of one snapshot. `World::at(&id)` opens it, and
  `world.latest().await?` returns the newest ID. The level now comes from the
  layer. In the table, `view` is `world.at(&id).await?`.

  | Grid62 0.1 | Now |
  | --- | --- |
  | `world.mosaic(layer, bounds, level, shape)`<br>`world.mosaic_at(&id, layer, bounds, level, shape)` | `view.sample(layer, &MosaicGrid::geographic(bounds, shape)?)` |
  | `world.mosaic_on(layer, level, &grid)`<br>`world.mosaic_on_at(&id, layer, level, &grid)` | `view.sample(layer, &grid)` |
  | `world.mosaic_from_plan_at(&id, layer, &plan)` | `view.sample(layer, &plan)` |
  | `world.mosaic_overview_on_at(&id, layer, level, &grid)` | `view.sample_overview(layer, level, &grid)` |
  | `world.mosaic_overview_from_plan_at(&id, layer, &plan)` | `view.sample_overview(layer, level, &plan)` |

  The values are the same. A plan for another cell size still returns
  `Error::NoLevel` for native cells. For an overview it now returns
  `Error::PlanLevel`.
- `World::tile_rgba_at` is gone. Sample `&tile.grid()?` with `View::sample` and
  copy `render` from the [XYZ example](../examples/xyz.rs) to colour the cells.

- Add a `_` arm where you `match` a `Reduction` or a `NoDataPolicy`. Later
  releases can add more of them. `Reduction::name` returns `"mean"` or `"mode"`.

If your `Cargo.toml` names Icechunk, change its version to 2.6 as well. The
feature `icechunk-2-2` is now called `icechunk-2-6`.

### Publish rasters and application data together

From a source checkout, run `cargo run --locked --example session`. The
[session example](../examples/session.rs) publishes height, land cover and a
survey record in one Icechunk snapshot. It uses `World::stage(&store, &patches)`
and writes the record to `survey/zarr.json` in the same store. Before
commit, `World::read_in(&store, "height", window)` sees the staged heights
while readers of `main` still see the previous survey.

Save the session with `World::commit(&store, message)` after all operations
succeed. If a write fails, some patches may still be staged. Drop all
handles to the session without committing, or call
`store.session().write().await.discard_changes()?` to clear all pending
changes, including your application data. For a batch of raster edits alone,
`World::update` handles the commit for you.

### Save from several programs

Tasks and programs can save to one repository at the same time, and reading
never has to wait. What happens to a save depends on what the others changed
since it began.

| Call | Others changed other chunks | Others changed the same chunk |
| --- | --- | --- |
| `write`, `update` | Both changes are kept | The edit is applied again on top. The later save decides a cell that both changed. |
| `create_layer` | Both changes are kept | A second layer of the same name returns `AlreadyExists` |
| `rebuild_overviews`, `refresh_overviews` | Both changes are kept | The next refresh covers their edits. If they built the same overviews, the call starts over. |
| `write_from`, `write_geotiff` | Both changes are kept | Error, nothing is saved |
| `World::commit` on your own session | Both changes are kept | Error, nothing is saved |
| `begin_import` | Error, nothing is saved | Error, nothing is saved |

`Error::is_conflict` recognizes these errors. Repeat the whole operation then.

- **New values that depend on current ones.** To raise a cell by half a metre,
  read and write it in one session and save that with `World::commit`. Its
  [documentation](https://docs.rs/grid62/latest/grid62/struct.World.html#method.commit)
  has an example. Only chunks that you write are checked. If you read one
  chunk to compute another, a simultaneous change to the first goes unnoticed.
- **Values that stay the same.** Only chunks with a changed value are saved. If
  you write an area and someone else edits a part of it where your values were
  already stored, their edit stays. The snapshot you get back then holds it too.
- **Speed.** All saves share one history, so they finish one after another. On
  object storage, expect a few per second in total. Put many edits into one
  `update`. A program that saves again and again should pause for about 300 ms
  after each save there, or a save of another program can take over a minute.
- **Lost connections.** If the connection breaks during a save, Grid62 checks
  whether it worked. If that fails too, you get an error although the save may
  be in the history. Look there before you repeat an edit.
- **Local folders.** Programs take turns by locking the file `grid62.lock` in
  the repository. The lock ends when a program exits or crashes, but the file
  stays. Do not delete it while programs save. Changes made with Icechunk
  directly do not use the lock, including tags, branches and resets. Neither
  does Grid62 0.1.3 or earlier. Some network drives have no file locks. In
  these cases, let your programs take turns, or one of two saves can be lost
  without an error.
- **Object storage.** The store must support conditional writes, as Amazon S3
  and Cloudflare R2 do. Keep them turned on in Icechunk's settings.

## Layers, windows and edits

- **Views.** `World::at(&id)` opens one snapshot for any number of reads. Later
  saves never change what the view returns. For a single window,
  `World::read` and `World::read_at` are shorter.
- **Mosaics.** `View::sample(layer, &grid)` reads a grid across zones.
  `MosaicGrid::geographic(bounds, [rows, columns])` makes one in longitude and
  latitude. Each output cell samples the nearest value in the primary zone of
  its centre. A centre on the edge between two cells
  [takes the southern or eastern one](../SPEC.md#cell-addresses). Missing cells
  stay NaN.
- **Coordinates.** Use `Window::around` for one-metre cells, `Window::at_level`
  for other resolutions from 10 cm to 1 km, or `Window::new` for row and column
  indexes. The 60 UTM strips have signed northings across the equator. Two UPS
  grids cover the poles.
- **Chunks.** `Window::chunks` splits a window along storage chunk boundaries.
  Each part names its chunk, the cells to take from it and their place in the
  window. `Window::at_chunk` returns a whole chunk's footprint to outline on a
  map. Both use grid arithmetic alone and need no store.
  `World::stored_chunks_at` lists the chunks present at a snapshot, for
  coverage maps and gap filling. It reads Icechunk metadata alone.
- **Values.** `create_layer` stores float32. For integer storage, use
  `create_layer_with_type("cover", Level::M1, "1", DataType::UInt8)`,
  `DataType::Int16` or `DataType::UInt16`. All layers accept and return `f32`
  values. Integer layers reject fractions, reserved fill codes and values
  outside their [range](../SPEC.md#cell-values). NaN clears a cell and marks
  missing data on read. Rows run north to south, columns west to east.
  A single read can return up to 2²⁸ cells.
- **Edits.** `World::update` commits a slice of `Patch` values together across
  layers and zones. Edits apply in order. Only intersecting chunks change.
  Rewriting equal values returns the current snapshot without a commit.

A single window must fit its centre zone, including 5 km of overlap.
Use `World::write` for already aligned cells. Use `World::write_from` to
sample a geographic source into every affected zone in one commit. This
example writes a constant value on both sides of 12°E.

```rust
let bounds = [11.99, 59.995, 12.01, 60.005];
world.write_from("elevation", bounds, Level::M1, |_, _| Some(42.0)).await?;
```

The callback receives longitude and latitude in degrees. Return `None` to
preserve an existing value and `Some(f32::NAN)` to clear it.

The [storage specification](../SPEC.md) describes what a Zarr reader sees.
Grid62 uses its own format marker and does not open existing `icechunk-utm`
or Geography Art repositories.

## Draw a road across a zone boundary

Build one projector from the window's zone. This road crosses 12°E into
zone 33. Both vertices stay in zone 32 coordinates so the line follows
the raster through the overlap.

```rust
use grid62::Window;

let window = Window::around([11.98, 59.99, 12.01, 60.01])?;
let projector = window.zone().projector()?;
let [dx, _, west, _, dy, north] = window.transform();
for (lon, lat) in [(11.99, 60.0), (12.01, 60.0)] {
    let (x, y) = projector.project(lon, lat)?;
    let (col, row) = ((x - west) / dx, (y - north) / dy);
    println!("Vertex at column {col}, row {row}");
}
```

These fractional coordinates start at the window's northwest corner.
For map picking, `projector.unproject(x, y)?` converts metres back to
longitude and latitude in degrees. UTM northings are negative south of the
equator. Polar windows use UPS.

## Trace a point through time

Which height would a reviewer have seen on May 20? The [history example](../examples/history/README.md)
reads eight synthetic publications from pinned snapshots and plots the
height at one location. A correction revises the same flight from 3.50 m
to 3.00 m. Withdrawing it reveals an earlier survey. A gap breaks the line.

```sh
cargo run --locked --example history -- demo my-history
```

Open `my-history/history.svg` in a browser. The JSON beside it records the
source, revision, acquisition date and snapshot for each observation.
In Rust, `Window::at_point(lon, lat, level)?` selects one cell in the
point's primary zone. Reuse it with `World::read_at` across snapshots at
the same native resolution.

## Map a survey correction

Run `cargo run --example changes` to compare two synthetic elevation surveys
in memory. The [example](../examples/changes.rs) prints the difference in metres
at each one-metre cell, with north at the top.

```text
     .     .     .     .     .     .     .
     .   new  +0.5  +0.5     .     .     .
     .     .  +0.5  +1.0  -0.5     .     .
     .     .     .  -0.5  -0.5  lost     .
     .     .     .     .     .     .     .
```

Seven heights changed. One cell gained coverage and one lost it. A dot
means unchanged. Summing height differences times projected cell area over
shared coverage gives a net change of **+1.0 m³**.

```rust
for window in world.changed_windows(&before, &after, "elevation").await? {
    for edit in world.cell_changes(&before, &after, "elevation", window).await? {
        println!("{} ({}, {}) {:?} → {:?}", window.zone(), edit.row, edit.col,
                 edit.before, edit.after);
    }
}
```

`changed_windows` uses Icechunk history to locate native chunks touched
since an ancestor snapshot, including deletions and edits later undone.
It requires unpruned history and skips overviews. If you already know the
area, call `cell_changes` directly on a native window of up to one million
cells. It compares either snapshot order and reports exact differences.
Both snapshots must contain the layer with the same schema. A missing
value yields `None` for that endpoint and for `edit.delta()`.

Adjacent zones store separate samples in the overlap. Both copies appear
in a storage comparison. For totals across a seam, compare two
`View::sample` reads on a common metric grid to sample each location once.

### Compare two surveys across a UTM boundary

The [terrain example](../examples/terrain/README.md) generates two synthetic
surveys, pins their snapshot IDs and exports signed elevation differences
and coverage as GeoTIFFs. The raised pad crosses 12°E. Cells missing in
either survey stay separate from measured zero change.

![A raised pad across zones 32 and 33 and an excavation southwest of it](../cli/src/comparison/change.svg)

Use [`grid62 compare`](https://github.com/solomonsealed/Grid62/blob/main/cli/README.md#compare-two-surveys) on your own local
snapshots to get the rasters, [cut and fill](../examples/volume/README.md)
and [changed regions](../examples/regions/README.md) in one run. The CLI can
also show how the volumes respond to several detection thresholds.

To try the same synthetic site in a desktop GIS, generate a
[portable QGIS project](https://github.com/solomonsealed/Grid62/blob/main/cli/demo/README.md) with
`grid62 demo-bundle survey.zip`.

## Read a projected mosaic

Use `MosaicGrid` to choose the output coordinates and pixel spacing. For
example, this Web Mercator grid crosses 120°W within the Sierra Nevada
survey. It samples the native 50 m layer at 256 × 256 pixel centres.

```rust
use grid62::MosaicGrid;

let grid = MosaicGrid::new(
    3857,
    [100., 0., -13_371_100., 0., -100., 4_684_500.],
    [256, 256],
)?;
let view = world.at(&world.latest().await?).await?;
let pixels = view.sample("elevation", &grid).await?;
```

The transform maps pixel corners in column, row order. Here the top left
corner is at (−13,371,100, 4,684,500) and each step moves 100 projected
metres east or south. Rotation and shear are also supported. To read an older
snapshot, pass its ID to `world.at`.

Use longitude and latitude in degrees for EPSG:4326. The projected options
use easting and northing in metres. They include Web Mercator (3857),
UTM (32601–32660 and 32701–32760) and UPS (5041 and 5042). Southern UTM
outputs use the standard 10,000,000 m false northing. Grid62 converts
each centre to the primary source zone and preserves missing values.

### Compare snapshots on the same grid

For repeated reads of up to 65,536 output cells, project the centres once.
The plan records each centre's primary zone and source cell at the chosen
native level. Each read checks the selected snapshot independently.

```rust
let plan = grid.plan(Level::M50)?;
let a = world.at(&before).await?.sample("elevation", &plan).await?;
let b = world.at(&after).await?.sample("elevation", &plan).await?;
```

`plan.centres()` gives the longitude and latitude of each output cell in
the same row-major order as both arrays. The CLI uses those coordinates
for survey footprints and site boundaries.

For larger grids, pass `&grid` to `sample`. It computes the addresses of 2²⁰ cells
at a time and returns all cells. To compare snapshots without holding the whole
grid in memory, plan and read one part after the other.

```rust
let rows = 128..192;
let part = grid.plan_part(Level::M50, rows, 0..256)?;
```

A part has exactly the centres of the whole grid, so it reads the same cells.
Choose large parts, because those that share a storage chunk request it again.

### Render an XYZ tile

The [offline Rust example](../examples/xyz.rs) draws a synthetic island across
120°W in 100 m elevation bands. It writes a 256 × 256 PPM image.

```sh
cargo run --example xyz > island.ppm
```

`XyzTile::new(zoom, x, y)` starts at the northwest corner of the Web
Mercator square. Zoom runs from 0 to 24. Columns wrap at the date line.
Rows increase south within `0..2^zoom`, clipping the map at ±85.05112878°.

Open the snapshot with `world.at(&id)` once and pass `&tile.grid()?` to
`View::sample` for every tile in a map. It returns the native cell at each
pixel centre, so stale overviews cannot affect the result. At low zoom this can
skip small features and read many chunks. The example's `render` function turns
the cells into RGBA bytes, with transparent pixels for missing cells.

At low zoom, sample a [stored overview](#store-coarser-views) instead.
`overview_level` picks the coarsest one whose cells are no larger than a
pixel at the tile's latitude. `None` means that native cells fit best.

```rust
use grid62::{Level, XyzTile};

let tile = XyzTile::new(10, 164, 357)?;
if let Some(level) = tile.overview_level(Level::M1) {
    let view = world.at(&id).await?;
    let overview = view.sample_overview("elevation", level, &tile.grid()?).await?;
    println!("{} cells from {}", overview.values.len(), overview.source);
}
```

This tile over Seattle uses the 100 m overview. With full coverage of a
one-metre layer it reads one chunk instead of 740.

## Store coarser views

After writing a survey, call `rebuild_overviews` to create the coarser
[levels](../SPEC.md#computing-an-overview) in one separate commit. Choose
`Reduction::Mean` for heights or `Reduction::Mode` for categories.

```rust
use grid62::Reduction;

let id = world.rebuild_overviews("elevation", Reduction::Mean).await?;
let area = Window::at_level([-122.309, 47.656, -122.306, 47.658], Level::M50)?;
let overview = world.read_overview_at(&id, "elevation", area).await?;
```

After a small edit, call
`world.refresh_overviews("elevation", Reduction::Mean).await?`. It uses
Icechunk history to update affected chunks at each coarser level in one
commit. If the layer is unchanged, it returns the current snapshot without
writing anything. A first build, a new reduction method or missing history
triggers a full rebuild.

`rebuild_overviews` always scans all stored native chunks in this layer.
Edits leave old overviews available until you refresh or rebuild. Check
`overview.source` for the exact input snapshot. The normal read, mosaic
and write methods still use the native resolution.

To find out whether the overviews are up to date at a snapshot, ask its view.

```rust
use grid62::OverviewStatus;

let view = world.at(&id).await?;
if view.overview_status("elevation").await? != OverviewStatus::Fresh {
    // Read native cells, or refresh and open the new snapshot.
}
```

| Status | Meaning |
| --- | --- |
| `Fresh` | No native cells of the layer were saved since `overview.source` |
| `Stale` | Native cells were saved since, so the overviews can show old values |
| `Unknown` | The history does not tell, for example because snapshots were removed from it or another program changed the overviews |

The answer covers all zones and levels of the layer. The snapshot ID alone does
not give it. A build is saved as a snapshot of its own, so even a new overview
has another ID as its source. The check looks through the history since the
source. Run it once per snapshot, not with every read. Other Zarr readers can
follow the [same rule](../SPEC.md#checking-stored-overviews).

`View::sample_overview` samples a stored level on any `MosaicGrid`, across
zones. It returns the same source and reduction, and fails if the sampled
zones disagree on them. `MosaicGrid::geographic(bounds, shape)` covers WGS 84
bounds. For repeated reads, build a plan at that level and pass it instead of
the grid.

### How gaps affect a mean

Each level gives equal weight to the valid cells in the preceding level.
At least half of each block must be present. A measured zero counts and
a missing value (NaN) does not.

Consider a 1 km square divided into 100 m cells. Each 500 m quadrant
needs at least 13 of its 25 cells to produce a mean.

| Quadrant | Measured heights | 500 m mean |
| --- | --- | --- |
| Northwest | 13 at 0 m | 0 m |
| Northeast | 25 at 10 m | 10 m |
| Southwest and southeast | None | Missing in both |

Two of four quadrants qualify, so the 1 km mean is **(0 + 10) / 2 = 5 m**.
Only 38 of the 100 native cells were measured. Their mean is
**250 / 38 ≈ 6.58 m**. Use native heights and survey coverage masks for
area and volume totals.

## Measure a small update

Run `cargo run --locked --example measure` to compare one-zone and overlapping
imports, aligned reads, cross-zone mosaics, a one-cell edit, selective
refresh and full rebuild. The [reference results](../examples/measure.md) show how
many compressed chunks each commit wrote. The example uses in-memory
storage and needs no downloads beyond the Rust dependencies.

The [map view example](../examples/viewport/README.md) counts the requests, bytes
and memory that one view across two zones needs.

## Import a GeoTIFF

Enable the optional `geotiff` feature. Both readers take the first image
of a north-up GeoTIFF with one BlackIsZero band, PixelIsArea registration,
a pixel scale and one tiepoint. Samples may be uint8, uint16, int16 or
float32 and must already match the layer's units.

| Source CRS | Accepted coordinates |
| --- | --- |
| WGS 84, EPSG:4326 | Longitude and latitude in degrees |
| WGS 84 UTM north, EPSG:32601–32660 | Metres, from the equator to 84°N |
| WGS 84 UTM south, EPSG:32701–32760 | Metres, from 80°S to the equator, including the 10,000,000 m false northing |

UTM images must stay in their declared hemisphere with eastings between
100,000 and 900,000 m. A survey can span multiple Grid62 strips. `bounds()`
returns a geographic envelope in degrees. Within that envelope, each
destination centre is projected back into the original raster to choose
the containing pixel. Only pixels in that source rectangle can be cleared.
NaN and GDAL no-data preserve previous values by default.

For integer rasters, use an exact no-data code such as `254` or `2.54e2`.
Both readers reject a fractional `GDAL_NODATA` tag if rounding it to `f32`
would hide an integer sample. For example, `1e-50` could hide measured zeros.
NaN and out-of-range integer codes such as `-9999` for uint8 match no
pixels. Float32 rasters use the tag rounded to Float32. ±3.4028235e38 and
infinity of the same sign count as one code, because GDAL can store one in
the tag and the other in the pixels when it converts a Float64 raster.

For large surveys, give `GeoTiffReader` a cache budget in bytes. This example
allows 8 MiB of decoded source pixels.

```rust
use grid62::{GeoTiffReader, Level};

let file = std::fs::File::open("elevation.tif")?;
let mut dem = GeoTiffReader::new(std::io::BufReader::new(file), 8 << 20)?;
println!("{:?}", dem.info());
let snapshot = world.write_geotiff("elevation", Level::M1, &mut dem).await?;
```

For a repeat survey, a gap in the new data can mean a loss of coverage.
To replace the entire raster rectangle, including those gaps, use this
call in place of `write_geotiff`.

```rust
use grid62::NoDataPolicy;

let snapshot = world.write_geotiff_with_policy(
    "elevation", Level::M1, &mut dem, NoDataPolicy::Clear,
).await?;
```

`Clear` turns missing pixels into layer fill, including in the zone overlaps.
If a measured zero disappears, `cell_changes` reports `Some(0.0)` → `None`.
The reverse is a gain in coverage. Neither produces a height difference.

Both modes leave cells outside the new rectangle unchanged. Cell centres
on the west and north edges are inside, those on the east and south edges
are outside. The rectangle includes any padding around an irregular survey
polygon. Use `Clear` only if you intend to erase old values in that padding
too. For a separate observed-area mask, use `write_from` with a callback
that returns `None` outside the mask.

The cache must fit one full tile or strip at the native sample width. When it is
full, a block that was not used lately makes room before the next one is decoded.
For a file with strips, which is GDAL's default, allow for all rows that 1,000
cells cover. Otherwise each strip is decoded again for every 1,000 cells across
the raster. If pixels and cells have the same size, that is 48 MB for 12,000
Float32 columns. Files with a single large strip may need retiling. The TIFF
decoder's own tag and block limits also apply. For a source pixel window, use
`dem.read_window(rows, cols, &mut pixels)` with zero-based, end-exclusive
ranges and a row-major `f32` slice.

`write_geotiff` visits one destination chunk at a time, up to 1,000 × 1,000
cells, and samples each zone's cell centres including the 5 km overlaps.
Few of these centres have to be projected: those close to the edge of a pixel or
to the end of the overlap, and for a UTM source in its own zone none inside the
zone. A layer whose cells are much larger than the pixels, or a very small import,
projects more of them.
It accepts more than 2²⁸ candidate cells, so check the extent and level
before importing. Reads and decoding are synchronous. Budget separately for
TIFF metadata, codec buffers, the [chunks of an edit](#repositories-and-snapshots)
and Icechunk session state, which can grow with the number of changes. All
changes publish in one commit. A failed source read leaves the branch unchanged.

For small files, `GeoTiff::read` decodes up to 2²⁶ pixels before opening a
write session.

```rust
use grid62::{GeoTiff, Level};

let file = std::fs::File::open("elevation.tif")?;
let dem = GeoTiff::read(std::io::BufReader::new(file))?;
world.write_raster("elevation", Level::M1, &dem).await?;
```

### Inspect and prepare inputs

Call `grid62::GeoTiffInfo::read(file)` to inspect a single-band north-up
header before decoding pixels. It reports the declared EPSG code, affine
transform, shape, registration, sample type, compression and GDAL no-data.
Inspection can report a foreign CRS, PixelIsPoint, or an unsupported sample
type or compression. Both import paths reject those inputs before opening a
write session. Rotated transforms and conflicting georeferencing tags fail
inspection.

If GDAL can convert a rejected file, the error says what was found and ends
with the command. It warns you if the conversion rounds or resamples values.
This covers extra bands, colour tables, other sample types, PixelIsPoint,
south-up and rotated grids, other CRSs and other codecs. It also covers a mask
inside the file, which Grid62 cannot apply.

```text
unsupported GeoTIFF: found 3 bands, expected one. To extract the first, run gdal_translate -b 1 -co TILED=YES -co COMPRESS=DEFLATE input.tif output.tif
```

Nothing reports a mask in a separate `.msk` file. Apply it before the import.
If the raster declares a no-data value, `gdalwarp` ignores the mask without
`-srcnodata none`, and `-a_nodata` has to declare the value again. Otherwise leave
`-a_nodata` out.

```sh
gdalwarp -srcnodata none -r near -ot Float32 -dstnodata nan input.tif masked.tif
gdal_translate -a_nodata -9999 -co TILED=YES -co COMPRESS=DEFLATE masked.tif output.tif
```

GDAL leaves empty tiles and strips out of a sparse file (`SPARSE_OK=TRUE`).
They hold the declared no-data value, or 0 if there is none, as in GDAL.

The readers support uncompressed, LZW, Deflate and PackBits data. To
repack a ZSTD TIFF with GDAL, keep its coordinates and change the codec.

```sh
gdal_translate -co TILED=YES -co COMPRESS=DEFLATE input.tif output.tif
```

For ETRS89 / UTM zone 33N (EPSG:25833), verify the source CRS and the
datum operation appropriate to your survey. Use a coordinate transformation
to WGS 84 / UTM zone 33N (EPSG:32633). Simply changing the EPSG label with
`-a_srs` would leave all coordinates unchanged.

```sh
gdalinfo survey.tif
gdalwarp -t_srs EPSG:32633 -r near -ot Float32 -dstnodata nan \
  -co TILED=YES -co COMPRESS=DEFLATE survey.tif wgs84.tif
gdalinfo wgs84.tif
```

Keep `-ot Float32 -dstnodata nan`. Without it, GDAL can fill the cells outside
the source footprint with zeros, which import as measured values.

Check vertical references separately before interpreting height changes.
For generated tiled and stripped inputs and a complete round trip of the
[terrain map](../examples/terrain/README.md), run
`cargo test --locked --features geotiff --test geotiff --example terrain`.

## Read from Python

A repository is a Zarr v3 hierarchy in Icechunk, so Python 3.12 or later can
read it without Grid62. [`read_window.py`](https://github.com/solomonsealed/Grid62/blob/main/interop/python/read_window.py)
opens one snapshot with [Xarray](https://xarray.dev/) and loads only the
cells around a projected position. From a checkout, try it on the terrain
example.

```sh
cargo run --locked --features geotiff --example terrain -- my-terrain
python3 -m venv my-python
my-python/bin/pip install -r interop/python/requirements.txt
my-python/bin/python interop/python/read_window.py \
  my-terrain/icechunk elevation 32632 833865 285
```

```text
x      833845.0  833855.0  833865.0  833875.0  833885.0
y
305.0       NaN       NaN       NaN       NaN    100.50
295.0       NaN       NaN       NaN   100.625    100.75
285.0       NaN       NaN    100.75   100.875    101.00
275.0       NaN   100.875    101.00   101.125    101.25
265.0     101.0   101.125    101.25   101.375    101.50
```

The second survey lost coverage in the northwest. To see the earlier heights
there, add the `before` snapshot ID from `my-terrain/comparison.json` to the
command. In your own code, call `read_window` with the `store` of a read-only
Icechunk session, or open the arrays yourself.

- **Paths.** Each zone has its own array of a layer, such as
  `32/elevation/10m/elevation`. Zones are `01` to `60`, `upsn` and `upss`. The
  `utm:layer` attribute of `layers/elevation` names the native cell size.
- **Rows and columns.** There are no coordinate arrays. `spatial:transform`
  holds `[size, 0, west, 0, -size, north]`, so a position is in row
  `floor((north - y) / size)` and column `floor((x - west) / size)`.
- **Northings.** A UTM array covers both hemispheres in EPSG:32601 to 32660,
  with negative northings south of the equator. Subtract 10,000,000 m from a
  northing in EPSG:32701 to 32760.
- **Missing cells.** Float32 layers store NaN. Integer layers reserve one
  [fill code](../SPEC.md#cell-values), such as 255 in uint8. Xarray turns it
  into NaN. With zarr-python alone, compare values with `array.fill_value`.
- **Dask.** If it is installed, pass `chunks=None` to `xarray.open_zarr`.
  Otherwise Xarray plans a task for every chunk, and a one-metre UTM array
  has 14.7 million.
