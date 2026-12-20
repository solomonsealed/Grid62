# Grid62 command line

Use a local Icechunk directory to import a survey and export a small
georeferenced raster at any saved snapshot. This unpublished Rust binary
builds separately from the library. From the repository root, run

```sh
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target
target/debug/grid62 --help
```

## Try a survey

Use the `sierra.tif` download from the [Sierra Nevada example](../examples/survey/README.md#run-the-example).
The following commands assume the same `$work` directory. The two calls to
`jq` extract snapshot IDs from the JSON output. You can also copy those IDs
from `inspect`.

```sh
bin=target/debug/grid62
repo="$work/surveys"
"$bin" init "$repo"
"$bin" create-layer "$repo" elevation 50m m
before=$("$bin" inspect "$repo" | jq -r .snapshot)
"$bin" import "$repo" elevation "$work/sierra.tif" --expect "$before"
after=$("$bin" inspect "$repo" | jq -r .snapshot)
"$bin" inspect "$repo" --snapshot "$before"
"$bin" export "$repo" elevation -120.30 38.50 -119.70 38.80 100 160 \
    "$work/sierra.json" --snapshot "$after"
```

For a self-contained check with a generated 2 × 2 survey, run
`cargo test --locked --manifest-path cli/Cargo.toml --target-dir target`.

## Commands

Every successful operation writes one JSON object to stdout with a
`snapshot` field. Errors go to stderr and return a nonzero exit status.
Use UTF-8 arguments and **one writer at a time**.

- `init NEW_DIR` initializes the repository in a new directory.
- `create-layer DIR NAME LEVEL UNITS` creates a sparse float32 layer.
  Choose a [Grid62 cell size](../SPEC.md#cell-addresses) and use `1` for
  dimensionless data. Existing names are refused.
- `inspect DIR [--snapshot ID]` shows the commit message, parent snapshot
  and a `layers` object keyed by name. Each entry gives the stored
  [layer description](../SPEC.md#layout), including `native` and
  `variables[0].units`.
- `import DIR NAME INPUT.tif --expect ID` checks the current tip of
  `main` against the ID you inspected. The check runs before decoding
  and provides no lock against concurrent writers. Review the current
  snapshot before retrying a stale import. Valid pixels replace samples
  in the named layer, including overlap copies. No-data pixels and NaN
  preserve prior measurements. Import reports `previous` and `snapshot`,
  which are equal for an unchanged survey.
- `export DIR NAME WEST SOUTH EAST NORTH ROWS COLS NEW_FILE.json [--snapshot ID]`
  samples the native layer into a new file. Inspect and export default to
  the latest snapshot on `main`. Record the reported ID to repeat the read.

Import accepts [single-band north-up EPSG:4326 GeoTIFFs](../README.md#import-a-geotiff)
in the layer's units. Grid62 reads the first image into memory, up to 2²⁶
source pixels. Split larger surveys into smaller files.

## Raster JSON

Export writes a single object with the selected `snapshot`, `layer`,
`units`, `crs` (`EPSG:4326`), `bounds`, `shape` and `values`. Bounds are
outer pixel edges in degrees, ordered west, south, east, north. East
less than west crosses the date line. Shape is `[rows, columns]`.

Values form a flat array, west to east within each row and north to
south down the grid. Each pixel centre samples its primary zone once,
even on a seam. Missing values become JSON `null`. Infinite samples
cause an error. Export holds the output raster in memory, so start
with a small grid.
