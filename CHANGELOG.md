# Grid62 release notes

## 0.1.0 (unreleased)

Grid62 stores a raster in 60 UTM strips and two UPS polar grids. An
Icechunk snapshot identifies a consistent version of every layer. A reader
can return to the original survey after a correction on `main`.

### Try the first release candidate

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
  `GeoTiffReader` and `World::write_geotiff` in one commit.
- [Compare two snapshots](examples/changes.rs) of the same layer.
  `changed_windows` finds native chunks touched since an ancestor using
  unpruned history. `cell_changes` compares up to one million native cells
  per window in either snapshot order, including gains and losses of coverage.
- Read a pinned snapshot on a geographic, Web Mercator, UTM or UPS grid.
  Mosaics sample the nearest native cell in each output centre's primary zone.
- Render [256 × 256 XYZ tiles](examples/xyz.rs) with a custom RGBA palette
  and transparent gaps. Tiles sample native cells at every zoom. At low
  zoom this can skip small features and read many chunks.
- Build mean or mode overviews. Refresh affected chunks after a native
  edit, with a full rebuild when incremental updates are unsafe.

### Compatibility and limits

- Requires Rust 1.93 or later. Grid62 pins Icechunk 2.2.2 and validates
  its own format marker. Existing Geography Art and `icechunk-utm`
  repositories require conversion. There is no automatic migration.
- UTM strips are a uniform six degrees wide with signed northings south
  of the equator. Supply values in compatible units and datums. Grid62
  performs no vertical transformation.
- A window must fit one zone including its 5 km overlap. Overlap copies
  are separate samples. Use a common mosaic grid for regional totals.
  A single read is limited to 2²⁸ cells. Native edits leave derived levels
  unchanged until refresh or rebuild. Use one writer for local storage.
- The in-memory GeoTIFF reader accepts up to 2²⁶ pixels. The streaming
  cache must hold at least one decoded tile or strip. Budget separately
  for metadata, codec buffers, destination chunks and Icechunk session state.
- When reading sparse arrays through `zarrs_icechunk` 0.5.1, use whole
  chunks or check each key in the same snapshot before a range read.
  Missing keys yield fill. Malformed chunks still fail to decode. See
  [the sparse readback issue](https://github.com/solomonsealed/Grid62/issues/26).

The [one-cell measurement](examples/measure.md) includes chunk counts,
compressed payload sizes and the conditions of the run. Timings depend on
the storage backend, input and build profile.

### Companion tools in the repository

Two unpublished packages build separately from the library. The
[local CLI](https://github.com/solomonsealed/Grid62/blob/main/cli/README.md)
inspects snapshots, imports GeoTIFFs in memory and exports raster JSON.
The [S3 example](https://github.com/solomonsealed/Grid62/blob/main/cloud/README.md)
verifies an edit after reopening a repository. It includes a local Moto
workflow and configuration guidance for private S3 and R2 buckets.
