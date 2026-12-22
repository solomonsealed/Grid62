# Grid62 release notes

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
