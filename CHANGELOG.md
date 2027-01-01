# Grid62 release notes

## 0.2.2

Code written for 0.2 needs no changes. The storage format is the same, so all
0.2 versions can use one repository. A project that depends on `grid62 = "0.2"`
gets this release with `cargo update grid62`.

### Check layers that came from these files

Earlier versions imported two kinds of GeoTIFF without an error, and stored
wrong heights. If a layer may come from such a file, import the file again.

- **Sparse files without compression** (`SPARSE_OK=TRUE` in GDAL). Tiles and
  strips that the file leaves out were filled with bytes of its header. They now
  hold the declared no-data value, or 0 if there is none, as in GDAL.
- **Files with a mask inside.** The pixels that the mask hides were imported as
  measurements, usually as 0. Such a file is now refused, with the GDAL commands
  that apply the mask. For a file with an alpha band, the command that the error
  advised dropped the band, with the same result. It now advises commands that
  keep what the band says.

### New in the library

- `World::write_raster` and `Import::write_raster` import a decoded `GeoTiff`. A
  raster of a million pixels takes about a tenth of the time that `write_from`
  with `GeoTiff::sample` takes. The guide
  [shows the call](https://github.com/solomonsealed/Grid62/blob/v0.2.2/docs/guide.md#import-a-geotiff).

### Faster

- Edits, imports and overview builds load and save several chunks at a time. On
  object storage, an edit of 32 stored chunks takes 15 rounds of requests instead
  of 74, and a rebuild of the overviews above 40 chunks takes 16 instead of 58.
- A large mosaic requests its chunks together, and nearly all of them once. One of
  2,048 × 2,048 cells takes 9 requests in 3 rounds instead of 44 in 34.
- Mosaics and GeoTIFF imports project only some of their cells and find the others
  along straight lines, in the same places. A mosaic of 1,024 × 1,024 cells in
  memory takes 0.04 s instead of 0.6 s.
- `GeoTiffReader` uses its whole `cache_bytes`. It stopped at 128 tiles or strips
  before, and decoded the strips of a wide file many times.

### Command line tool

- `compare` and `history read` on S3 download each chunk once and send their
  requests together. With 40 ms for each answer, a history of 12 publications
  takes 1.0 s instead of 4.2 s, and a comparison of 512 × 512 cells across four
  chunks 1.3 s instead of 2.2 s.
- `import` without `--stream` uses `write_raster`.
- `export` and `demo-bundle` give a file its name once it is complete.
- Errors of `compare`, `history`, `export` and `import` name the file or the
  argument.

### Fixes

- GeoTIFFs as GDAL writes them with LZW in tiles no longer fail with "no lzw end
  code found".
- `World::rebuild_overviews` no longer fails if an overview chunk that it
  replaces is damaged.

### Check when you upgrade

- An edit of many chunks needs up to about 160 MB besides its values. A mosaic of
  more than 1,048,576 cells keeps up to 64 MB of chunks while it is read. The
  command line tool keeps up to 64 MiB of chunks from S3.
- If you gave `GeoTiffReader` a large `cache_bytes`, it can now use all of it. For
  a file with strips, which is GDAL's default, allow for all rows that 1,000 cells
  cover. The guide
  [says how much that is](https://github.com/solomonsealed/Grid62/blob/v0.2.2/docs/guide.md#import-a-geotiff).

## 0.2.1

Code written for 0.2.0 needs no changes. The storage format is the same, so both
versions can use one repository. A project that depends on `grid62 = "0.2"` gets
this release with `cargo update grid62`.

### New in the library

- `View::overview_status` tells whether the stored overviews of a layer still
  match its native cells. The answer is `Fresh`, `Stale` after a later edit, or
  `Unknown` if the history does not tell. Later versions may add answers, so a
  `match` needs a `_` arm. The guide
  [explains the check](https://github.com/solomonsealed/Grid62/blob/v0.2.1/docs/guide.md#store-coarser-views).
- `MosaicGrid::plan_part` plans some rows and columns of a grid. Read a large
  grid part by part to
  [compare snapshots](https://github.com/solomonsealed/Grid62/blob/v0.2.1/docs/guide.md#compare-snapshots-on-the-same-grid)
  without holding all of it in memory. The parts read the same cells as the
  whole grid.

### Command line tool

- `compare` takes grids of up to 262,144 cells, such as 512 × 512, instead of
  65,536. `regions.geojson` can then reach 110 MB if the surveys differ by noise
  everywhere. A threshold above the noise
  [keeps it small](https://github.com/solomonsealed/Grid62/blob/v0.2.1/cli/README.md#compare-two-surveys).
- `compare` lists what to check before you rely on a report, such as a missing
  vertical reference or resampled cells. Each entry in `diagnostics` has a
  [code](https://github.com/solomonsealed/Grid62/blob/v0.2.1/cli/README.md#read-the-diagnostics)
  that a script can match.
- `export --level` says whether the overview is `fresh`, `stale` or `unknown`.
  For the last two, `diagnostics` says what to do.

### Fixes

- If you stopped `compare` at the wrong moment, it could leave an empty
  `manifest.json`. A report now has this file only if it is complete.
- `World::refresh_overviews` failed in repositories that use the format of
  Icechunk 1 if a snapshot in their history had been deleted. It now builds all
  levels again.

### Check when you upgrade

- The output of `compare` and `export --level` has new fields. The other fields
  stay as they were. Update a script that rejects unknown fields.
- `export --level` now checks all overviews of the layer, not only those it
  reads. It fails if they come from different builds or if another program
  changed the attributes of their groups. Grid62 does neither. Run
  `grid62 overviews` to build them again. If that fails too, undo the change to
  the attributes first.

### Documentation

- The [map view example](https://github.com/solomonsealed/Grid62/blob/v0.2.1/examples/viewport/README.md)
  counts the requests, bytes and memory of one view across two zones. It also
  explains how to cancel a read.
- The [specification](https://github.com/solomonsealed/Grid62/blob/v0.2.1/SPEC.md#checking-stored-overviews)
  describes how other readers can check stored overviews.
- The guide no longer uses methods that 0.2.0 removed.

## 0.2.0

Existing repositories open without a migration, and programs with Grid62 0.1.3
can still read and update them.

### Change your code

The guide shows
[each replacement](https://github.com/solomonsealed/Grid62/blob/v0.2.0/docs/guide.md#upgrade-from-grid62-01).

- Grid62 needs Rust 1.95 and uses Icechunk 2.6, which opens repositories with
  `Repository::create(storage).execute()` and
  `Repository::open(storage).execute()`. The default feature `icechunk-2-2` is
  now `icechunk-2-6`. Without it, an application can choose another 2.x release
  from 2.5 on.
- `World::at` opens a view of one snapshot for any number of reads. Its methods
  `View::sample` and `View::sample_overview` replace all seven `World::mosaic`
  methods. Both accept a `MosaicGrid` or a `MosaicPlan`.
- `World::tile_rgba_at` is gone. The
  [XYZ example](https://github.com/solomonsealed/Grid62/blob/v0.2.0/examples/xyz.rs)
  has a short function that colours a tile.
- A `match` on a `Reduction` or a `NoDataPolicy` needs a `_` arm.

### Several programs can save at once

- Changes to different chunks are combined. If two programs change the same
  chunk, `World::write` and `World::update` apply the edit again on top, while
  imports return an error and save nothing. The guide
  [lists every call](https://github.com/solomonsealed/Grid62/blob/v0.2.0/docs/guide.md#save-from-several-programs).
- `World::commit` saves a session that you edited yourself, with or without your
  own data in it. Use it instead of Icechunk's commit.
- `Error::is_conflict` recognizes a save that has to be repeated.
- In a local folder, Grid62 locks the file `grid62.lock` while it saves. Grid62
  0.1.3 and earlier do not use this lock. Update all programs that save to the
  same folder, or let them take turns.
- After a lost connection, Grid62 checks whether the save worked.
- An overview refresh covers edits that were saved during the previous build.

### Fixes

- A loop over buffered reads could wait forever if its body called Grid62 again.

### Good to know

- With Icechunk 2.6, each save makes one more small request. With a simulated
  delay of 30 ms per request, saving one cell takes 410 ms instead of 380 ms.
- Icechunk 2.6 names the zone, layer and chunk in the `User-Agent` header of its
  requests. The access logs of a bucket then show which areas a program reads.
- The archive on crates.io holds only the small examples. The larger ones are in
  the repository.

## 0.1.3

### Fixes

- **New projects compile again.** On Rust 1.95 or later, Cargo combined
  Icechunk 2.2.2 with newer releases of its companion crates, which ended in
  more than 50 compiler errors. Grid62 now keeps all of them at 2.2.2.
- **Gaps in converted GeoTIFFs stay gaps.** When GDAL converts a Float64 raster
  to Float32, missing pixels can become `-3.4028235e38` or `-inf`. Grid62 could
  import them as heights and now treats them as missing. To repair a layer,
  import the file again with `NoDataPolicy::Clear`. The default policy keeps
  the wrong values.
- **No zeros around reprojected surveys.** The `gdalwarp` command that Grid62
  suggested for other coordinate systems could fill the cells around a survey
  with zeros. The new command marks them as missing. If you used the old one,
  check the edges of your survey.
- GeoTIFFs whose edge rounds just past 180° or a pole can be imported.

### Check when you upgrade

- `World::write` and `World::update` return the current snapshot when no value
  changes. They used to create a new one.
- A rejected GeoTIFF that GDAL can convert returns the new
  `GeoTiffError::NeedsConversion`. Code that matched `Unsupported` for another
  coordinate system, PixelIsPoint or a sample type must match it too.
- If your application already turns off Grid62's default features, its next
  `cargo update` moves Icechunk to the newest 2.x release, which needs Rust
  1.95 or later. Turn on the `icechunk-2-2` feature to stay at 2.2.2.

### Faster reads and imports

- Window reads, mosaics and tiles request up to 16 chunks at a time. With a
  simulated delay of 30 ms per request, a window of 64 chunks took 0.7 s
  instead of 2.9 s.
- A UTM GeoTIFF imports about six times faster into its own zone.

### New in the library

- `World::mosaic_overview_on_at` samples a stored overview on any grid, and
  `World::mosaic_overview_from_plan_at` does it with a prepared plan.
  `XyzTile::overview_level` picks the level for a map tile. At zoom 8, a tile
  over a 1 m layer loads 4 chunks instead of 11,305.
- `World::stored_chunks_at` lists the chunks a snapshot stores without reading
  their values.
- `Window::chunks` splits a window along chunk boundaries. `Window::at_chunk`
  returns the window of one chunk.
- `MosaicGrid::geographic` builds the longitude and latitude grid that
  `World::mosaic` uses.
- The error for a rejected GeoTIFF says what was found and, if GDAL can convert
  the file, gives the command. `GeoTiffInfo::read` also describes 64-bit files.
- An application can
  [choose a newer Icechunk release](https://github.com/solomonsealed/Grid62/blob/v0.1.3/docs/guide.md#use-a-newer-icechunk-release)
  by turning off Grid62's default features.

### Command line tool

- `create-layer --type` chooses the storage type, such as `uint8` for land
  cover.
- `overviews` stores coarser levels and `export --level` reads them.
- `export` writes a GeoTIFF when the file name ends in `.tif`.
- If you build the tool with `--features s3`, every command accepts
  `s3://BUCKET/PREFIX` in place of a local repository. This is tested against
  a local S3 server only.

### Documentation

- The [README](README.md) is now a short introduction with a quick start. The
  reference moved to the [guide](docs/guide.md).
- The guide shows how to [read a repository from Python](docs/guide.md#read-from-python)
  without Grid62.

The v1 storage layout, Rust 1.93 minimum and optional `geotiff` feature
are unchanged. Existing Grid62 repositories need no migration.

## 0.1.2

### Read and compare surveys

- Use `MosaicGrid::plan` and `World::mosaic_from_plan_at` to project up to
  65,536 output centres once for several snapshots. Each read validates
  its own layer and arrays. Larger grids still work with `mosaic_on_at`.
  See [paired reads](docs/guide.md#compare-snapshots-on-the-same-grid).
- Use `Window::at_point` to find one native cell in its primary zone,
  including at the date line and polar caps. The [history example](examples/history/README.md)
  reads height and source from one pinned session per publication.
- Inspect a layer's resolution, data type and units with
  `World::layer_info_at` or `World::layer_info_in`.

### Import and edit rasters

- Use `World::begin_import` and check `Import::base` against the snapshot
  you reviewed before importing. The CLI checks `--expect` on the actual
  write session.
- Geographic GeoTIFF sampling uses the original tiepoint at pixel edges.
  Integer rasters with fractional no-data tags that round to a valid
  sample code now fail validation. Use an exact code such as `254`.
- Layer creation protects existing Zarr children. Reading a malformed
  layer group now returns an error. Unrelated application records no
  longer trigger an overview rebuild just because they share a layer name.
- Consecutive patches in the same native chunk share one load and flush
  in slice order. See [operation counts](examples/measure.md#consecutive-patch-edits).

### Comparison reports

- The companion CLI saves a replayable `request.json` with each survey
  comparison. Site boundaries and survey footprints use the same centres
  as both rasters.
- [GeoJSON export](examples/regions/README.md#measure-geojson-export) reuses
  encoded vertices and streams features in the original order. Cells
  crossing the date line still contribute their area once.

The v1 storage layout, Rust 1.93 minimum and optional `geotiff` feature
are unchanged. Existing Grid62 repositories need no migration.

## 0.1.1

- Use `Zone::projector()` to project WGS 84 vertices into one UTM or UPS
  zone. Reuse the same projector across a line that crosses a zone boundary.
  Call `unproject` to convert metres back to longitude and latitude.
  See the [road example](docs/guide.md#draw-a-road-across-a-zone-boundary).
- Use `World::stage` and `World::read_in` with your own Icechunk store to
  publish raster edits and application data in one snapshot. Commit only
  after all writes succeed. If an edit fails, discard the session or all
  pending changes. Run the [session example](examples/session.rs) with
  `cargo run --locked --example session`.
- The [README](README.md#why-grid62) explains how local projections and
  snapshots help when a survey crosses zones or changes over time.

The v1 storage layout, Rust 1.93 minimum and optional `geotiff` feature
are unchanged. Existing repositories need no migration.

## 0.1.0

Grid62 stores a raster in 60 UTM strips and two UPS polar grids. An
Icechunk snapshot identifies a consistent version of every layer. A reader
can return to the original survey after a correction on `main`.

### Try Grid62

Add the library with `cargo add grid62@0.1.0`. Enable the optional
`geotiff` feature to import supported GeoTIFF rasters.

Run `cargo run --locked --example seattle` from the source tree. The
example writes a survey, updates one cell and verifies the original 42 m
and corrected 42.5 m values. The [Sierra Nevada walkthrough](examples/survey/README.md)
uses a real USGS elevation model and a clearly marked synthetic correction.

### Supported operations

- Create or reopen a Grid62 repository, define a layer and address windows
  at cell sizes from 10 cm to 1 km. The [v1 layout](SPEC.md) records
  projection, transform, units and fill in Zarr v3 metadata.
- Store float32, uint8, int16 or uint16 samples. Read values as `f32`
  with NaN for missing cells. Apply several patches in one commit.
- Sample geographic input across zones. The optional `geotiff` feature
  reads north-up single-band PixelIsArea inputs in EPSG:4326 and WGS 84 UTM.
  Inspect headers with `GeoTiffInfo` and stream tiles or strips with
  `GeoTiffReader` and `World::write_geotiff` in one commit. Missing pixels
  preserve prior measurements by default. For a replacement, pass
  `NoDataPolicy::Clear` to `World::write_geotiff_with_policy`. Both modes
  leave cells outside the source rectangle unchanged.
- [Compare two snapshots](examples/changes.rs) of the same layer.
  `changed_windows` finds native chunks touched since an ancestor using
  unpruned history. `cell_changes` compares up to one million native cells
  per window in either snapshot order, including gains and losses of coverage.
- Read a pinned snapshot on a geographic, Web Mercator, UTM or UPS grid.
  Mosaics sample the nearest native cell in each output centre's primary zone.
- Render [256 × 256 XYZ tiles](examples/xyz.rs) with a custom RGBA palette
  and transparent gaps at zooms 0–24. Tiles sample native cells. At low
  zoom this can skip small features and read many chunks.
- Build mean or mode overviews. Refresh affected chunks after a native
  edit, with a full rebuild when incremental updates are unsafe.

### Survey and publishing examples

- Compare two [synthetic surveys](examples/terrain/README.md) across 12°E.
  Export signed change and coverage as GeoTIFFs, compute
  [cut and fill](examples/volume/README.md) and map
  [changed regions](examples/regions/README.md) as GeoJSON.
- Check two [Longyearbyen elevation models](examples/longyearbyen/README.md)
  against independent GDAL samples on a common 20 m grid.
- [Trace a measurement](examples/lineage/README.md) through a new flight,
  reprocessing and withdrawal. The example commits heights and source
  keys together and uses an embedded source catalog.
- [Look up a height on a date](examples/history/README.md) or trace one
  location across publications. A dated manifest points to immutable
  snapshots. The JSON and SVG preserve gaps. The optional source layer
  distinguishes a newly acquired survey from a revision of an older one.
- [Identify affected XYZ products](examples/impact/README.md) from touched
  chunks and compare the resulting tile cache with a full render.

### Compatibility and limits

- Requires Rust 1.93 or later. Grid62 pins Icechunk 2.2.2 and validates
  its own format marker. Existing Geography Art and `icechunk-utm`
  repositories require conversion. There is no automatic migration.
- Grid62 uses six-degree UTM strips with signed northings south of the
  equator. Southern UTM GeoTIFFs use the standard 10,000,000 m false
  northing. Supply compatible units and datums. Grid62 performs no
  vertical transformation.
- A window must fit one zone including its 5 km overlap. Overlap copies
  are separate samples. Use a common mosaic grid for regional totals.
  A single read is limited to 2²⁸ cells. `World::write_from` applies the
  same limit to the sum of the projected rectangles across zones. Native
  edits leave derived levels unchanged until refresh or rebuild. Use one
  writer for local storage.
- The in-memory GeoTIFF reader accepts up to 2²⁶ pixels. The streaming
  cache must hold at least one decoded tile or strip. Budget separately
  for metadata, codec buffers, destination chunks and Icechunk session state.
- When reading sparse arrays through `zarrs_icechunk` 0.5.1, use whole
  chunks or check each key in the same snapshot before a range read.
  Missing keys yield fill. Malformed chunks still fail to decode. See
  [the sparse readback issue](https://github.com/solomonsealed/Grid62/issues/26).
  A separate test reads the same snapshots directly with the 0.8.0 adapter.

In the [one-cell measurement](examples/measure.md), refreshing overviews
wrote two chunks and a full rebuild wrote six. All six encoded payloads
matched. These counts describe the synthetic three-zone example. Timings
depend on the storage backend, input and build profile.

### Companion tools in the repository

The [local CLI](https://github.com/solomonsealed/Grid62/blob/main/cli/README.md)
builds separately from the library. It inspects snapshots, imports
GeoTIFFs in memory or by streaming and exports raster JSON. Use
`grid62 compare` to compare two saved snapshots on a north-up WGS 84 UTM
grid of up to 65,536 cells. The grid request is limited to 64 KiB and
32 sensitivity thresholds. The report includes change and coverage
rasters, region footprints, raw and thresholded volumes, sensitivity
results and a manifest for replay.

Use [`grid62 history`](https://github.com/solomonsealed/Grid62/blob/main/examples/history/README.md)
to look up an elevation on a date or plot one point across publications.
Supply a manifest of publication dates and snapshot IDs. A source layer
can identify the survey and revision behind each observation.

Pass [`--qgis`](https://github.com/solomonsealed/Grid62/blob/main/cli/QGIS.md)
to `grid62 compare` to create a portable project for the selected grid.
The continuous colour scale shows signed differences. A separate layer
shows where either survey lacks measurements.

Add [`--sites sites.geojson`](https://github.com/solomonsealed/Grid62/blob/main/cli/SITES.md)
for coverage and cut and fill by WGS 84 polygon or multipolygon. A site
includes whole cells by centre. Overlapping sites count shared cells
independently. A site file can contain up to 256 features in 1 MiB.
The number of grid cells multiplied by the total vertex count must
stay within 32 million. The output includes a copy of the input
properties. Review them before sharing.

Use [flight footprints](https://github.com/solomonsealed/Grid62/blob/main/cli/FOOTPRINTS.md)
to exclude retained heights that a particular survey did not observe.
Pass `--before-footprint` and/or `--after-footprint` with WGS 84 GeoJSON.
Each footprint applies independently of site boundaries. If the masked
surveys share no observations, the report gives coverage but returns
null volumes. An omitted footprint accepts every stored height for that
snapshot. The report copies supplied footprint files for replay.

Run [`grid62 demo-bundle survey.zip`](https://github.com/solomonsealed/Grid62/blob/main/cli/demo/README.md)
to create a synthetic comparison with a QGIS project, browser preview and
checksums. Each run writes a new archive with fresh snapshot IDs. The
[CLI artifact workflow](https://github.com/solomonsealed/Grid62/blob/main/RELEASE.md#try-the-cli-artifacts)
also supplies this demo alongside test builds for Linux x86-64, macOS
Apple silicon and Windows x86-64.

The [S3 example](https://github.com/solomonsealed/Grid62/blob/main/cloud/README.md)
also builds separately and verifies an edit after reopening a repository.
It includes a local Moto workflow and configuration guidance for private
S3 and R2 buckets.
