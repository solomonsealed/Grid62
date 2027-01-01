# Grid62 command line

Import a survey into a local or [S3](#use-a-repository-on-s3) repository and
export a small georeferenced raster at any saved snapshot. This unpublished
Rust binary builds separately from the library. From the repository root, run

```sh
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target
target/debug/grid62 --help
```

Run `target/debug/grid62 demo-bundle survey.zip` for a
[synthetic QGIS project](demo/README.md) with a browser preview, inspection
footprints and a volume report. No input files or external services are needed.

## Check the height published on a given day

Use the CLI to trace one location through eight synthetic publications.
The first command creates a local Icechunk repository, a dated manifest,
`history.json` and a chart in `history.svg`. The second reads the saved
snapshots to answer what a reviewer would have seen on May 20.

```sh
bin=target/debug/grid62
history_dir=$(mktemp -d)
"$bin" history demo "$history_dir/site"
"$bin" history read "$history_dir/site/icechunk" "$history_dir/site/manifest.json" \
    9.00005 0.0005 2024-05-20 2024-05-20 "$history_dir/may"
cat "$history_dir/may/history.json"
```

The result is **3.00 m**, published May 18. Survey C was acquired May 2.
The revision corrected the reported height from 3.50 m. Open the full
`site/history.svg` to see the later withdrawal and gap in coverage.

For your own data, run `grid62 history read REPO MANIFEST LON LAT FROM TO NEW_DIR`.
Supply a repository, the [publication manifest](../examples/history/README.md#query-your-own-grid62-repository)
and WGS 84 coordinates in degrees. Enter publication dates as `YYYY-MM-DD`.
The opening value comes from the last publication on or before `FROM`, if
available. The report then includes all later publications through `TO`.
Use the same date twice for the state at the end of that day.

Both commands require a new output directory. Their JSON summary gives
`output`, `sample_count` and the final selected publication's `snapshot`,
`published`, `height_m` and `source_key`. Missing elevation is `null`.
The source key is also `null` if you omit the optional source layer.
The report file retains all selected snapshots and their available source
details. The calendar and survey metadata come from the supplied manifest.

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

Each success prints a JSON object with a `snapshot` field or, for a
comparison, both `before` and `after` IDs. Errors go to stderr and return a nonzero exit status.
Use UTF-8 arguments. [Several programs can save at once](../docs/guide.md#save-from-several-programs).

- `history demo NEW_DIR` and `history read REPO MANIFEST LON LAT FROM TO NEW_DIR`
  write a [point history](#check-the-height-published-on-a-given-day) as JSON and SVG.
- `init NEW_DIR` initializes the repository in a new directory or S3 prefix.
- `create-layer DIR NAME LEVEL UNITS [--type TYPE]` creates a sparse layer.
  Choose a [Grid62 cell size](../SPEC.md#cell-addresses) and use `1` for
  dimensionless data. Existing names are refused. The type is `float32` by
  default. Use `uint8`, `int16` or `uint16` for whole numbers such as land
  cover classes. Integer layers refuse fractions and values outside their
  [range](../SPEC.md#cell-values). Each reserves one code for missing cells,
  255 for `uint8`.
- `inspect DIR [--snapshot ID]` shows the commit message, parent snapshot
  and a `layers` object keyed by name. Each entry gives the stored
  [layer description](../SPEC.md#layout), including `native` and
  `variables[0].units`.
- `import DIR NAME INPUT.tif --expect ID` checks the tip of `main` against
  the ID you inspected before opening the input. After preparing the
  GeoTIFF, both import modes check the write session's base against that
  same ID before staging pixels. If either check fails, inspect `main`
  before retrying. The import also fails, without saving anything, if
  another program saves before it finishes. Valid pixels
  replace samples in the named layer, including overlap copies. No-data
  pixels and NaN preserve prior measurements by default. Import reports
  the session's base as `previous` and the result as `snapshot`. The two
  IDs are equal for an unchanged survey.
- `overviews DIR NAME mean|mode [--rebuild]` stores
  [coarser levels](../docs/guide.md#store-coarser-views) of a layer. Use `mean`
  for heights and `mode` for classes. Run it again after an import to update
  the affected chunks. If the layer has not changed, it reports the current
  snapshot without a commit. `--rebuild` recomputes every level. The result
  lists the stored `levels` and names the snapshot they describe as `source`.
- `export DIR NAME WEST SOUTH EAST NORTH ROWS COLS NEW_FILE [--snapshot ID] [--level LEVEL]`
  samples the native layer into a new file, or a stored overview with
  `--level`. A name ending in `.tif` or `.tiff` gives a
  [GeoTIFF](#raster-geotiff), any other name [JSON](#raster-json). Inspect
  and export default to the latest snapshot on `main`. Record the reported
  ID to repeat the read. The file gets its name when it is complete. If you
  stop the command before that, it can leave `NEW_FILE.NUMBER.part` behind.
- `compare DIR NAME BEFORE AFTER REQUEST.json NEW_DIR` reads two fixed
  snapshots and writes a [survey report](#compare-two-surveys). Both
  snapshots must use the same native cell size and have layer units `m`.
  Add `--before-footprint A.geojson` or `--after-footprint B.geojson`
  (or both) to restrict [where each survey observed ground](FOOTPRINTS.md).
  Combine either with `--sites SITES.geojson` for [coverage and volumes
  within each work boundary](SITES.md).

### Import large surveys or replace missing pixels

Use the [supported GeoTIFF subset](../docs/guide.md#import-a-geotiff) in the
layer's units. By default the first image is decoded into memory, up to
2²⁶ source pixels. Add `--stream BYTES` to bound decoded source blocks.
The budget must hold at least one full tile or strip. For a file with strips,
make it large enough for all rows that 1,000 cells cover. Decoder scratch
space, metadata, output chunks and repository buffers are separate.

```sh
"$bin" import "$repo" elevation second.tif --expect "$after" \
    --stream 8388608 --no-data clear
```

The streaming default, `--no-data preserve`, treats input as a patch.
A missing pixel leaves the old measurement in place. Use `--no-data clear`
for a replacement survey. It removes old values at sample centres inside
the input rectangle where the new file has NaN or its no-data value.
**Both modes retain data outside the file.** If the second survey is
smaller, retained heights can appear as unchanged ground. Use
[`compare --after-footprint`](FOOTPRINTS.md) to exclude them from the
comparison while preserving stored coverage. To remove them from storage,
pad the replacement with no-data over the earlier extent and import with
`--no-data clear`. A valid zero remains a measurement.

## Use a repository on S3

Build with `--features s3`, then use `s3://BUCKET/PREFIX` wherever a command
takes a repository. Input files, reports and exports stay local.

```sh
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target --features s3
export AWS_REGION=us-west-2
target/debug/grid62 init s3://my-private-bucket/surveys/site-1
target/debug/grid62 inspect s3://my-private-bucket/surveys/site-1
```

Credentials come from the AWS environment variables, a profile or a workload
role, never from arguments. For another provider, set `GRID62_ENDPOINT` to
its `https://` address and `AWS_REGION` to its region. Cloudflare R2 uses
`https://<account-id>.r2.cloudflarestorage.com` and `auto`.

`init` refuses a prefix that already holds objects. No command deletes any.
The private S3 example covers [permissions](../cloud/README.md#use-an-existing-private-bucket)
and [costs and cleanup](../cloud/README.md#costs-writers-and-cleanup).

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

With `--level` the object also contains `overview`, with the `level`, its
`source` snapshot, its `reduction` and its `status`. An overview shows an
import only after the next `overviews` run, so it can be out of date.

| `status` | Meaning | `code` in `diagnostics` |
| --- | --- | --- |
| `fresh` | No native cells were saved since `source` | |
| `stale` | Native cells were saved since, so the overview can show old values | `overview.stale` |
| `unknown` | The history does not tell, for example after old snapshots were removed | `overview.unknown` |

`diagnostics` is a list in the [same form](#read-the-diagnostics) as for a
comparison, empty for a fresh overview. The facts are `level`, `source` and
`snapshot`. The printed summary contains `overview` and `diagnostics` too.

Unless the status is `fresh`, export without `--level`, or run `overviews` and
export the new snapshot. Export itself never refreshes an overview or switches
to another level. The status covers the whole layer, not only the exported area.
Export fails if the overviews of the layer come from different builds or if
another program changed the attributes of their groups. Run `overviews` to build
them again. If that fails too, undo the change to the attributes first.

## Raster GeoTIFF

With a `.tif` or `.tiff` name, export writes the same grid and values as a
Float32 GeoTIFF that desktop GIS tools open directly. It uses EPSG:4326,
PixelIsArea registration and NaN as no-data. The image description contains
`snapshot`, `layer`, `units` and any `overview` and `diagnostics` as JSON.

```sh
gdalinfo -json height.tif | jq -r '.metadata[""].TIFFTAG_IMAGEDESCRIPTION'
```

A GeoTIFF cannot cross the date line. Export each side to its own file,
one ending at 180 and one starting at -180.

## Compare two surveys

From a clean checkout, use this synthetic site crossing 12°E. It needs
Cargo and `jq`. For your own site, use the repository from `init`, the
two IDs from `import` and a request describing your analysis area.

```sh
work=$(mktemp -d)
cargo run --locked --features geotiff --example terrain -- "$work/site"
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target
before=$(jq -r .before "$work/site/comparison.json")
after=$(jq -r .after "$work/site/comparison.json")
cat > "$work/grid.json" <<'JSON'
{
  "epsg": 32632, "west": 833820, "north": 300,
  "cell_size_m": 10, "rows": 20, "cols": 32,
  "vertical_reference": "shared arbitrary synthetic zero",
  "alignment": "synthetic data on a common grid",
  "threshold": {"metres": 0.5, "source": "demonstrate strict ties"},
  "sensitivity": [
    {"metres": 0.2, "source": "example low setting"},
    {"metres": 1.0, "source": "example high setting"}
  ]
}
JSON
target/debug/grid62 compare "$work/site/icechunk" elevation "$before" "$after" \
    "$work/grid.json" "$work/report"
jq '.raw, .selected, .sensitivity' "$work/report/volume.json"
```

Add [`--qgis`](QGIS.md) after the output directory to include a portable
QGIS project and raster styles scaled to this comparison.

Use WGS 84 UTM EPSG:32601–32660 or 32701–32760, with standard southern
false northing. The first six fields specify the upper-left **outer**
corner in metres, positive square cell size and shape on a north-up grid.
Stay within 100,000–900,000 m easting, the indicated hemisphere and
80°S–84°N. A grid can cross a zone edge.

The CLI limits a report to 262,144 cells, such as 512 × 512, to 32
sensitivity thresholds and to a 64 KiB request. It streams the GeoJSON
geometries and retains the grid and region summaries in memory, less than
60 MB for the largest report. It uses no temporary files. From S3 it also
keeps up to 64 MiB of downloaded chunks.

`regions.geojson` takes about 400 bytes for each selected cell. It can reach
110 MB if two surveys of that size differ by noise everywhere. A threshold
above the noise keeps it small. By default GDAL, which QGIS uses, refuses a
file with more than about 127,000 regions. Set the environment variable
`OGR_GEOJSON_MAX_OBJ_SIZE=0` to open it.

Each output centre samples one native cell per snapshot in the primary
zone. The raw signed change is after minus before. A measured cell requires
both heights and inclusion in any [supplied footprints](FOOTPRINTS.md).
With footprints, a grid lacking paired observations yields coverage and
`no_shared_coverage` with null volumes. Without footprints it fails.

| Output | Contents |
| --- | --- |
| `change.tif` | Float32 change in metres before filtering, NaN where either height is absent |
| `coverage.tif` | Byte codes 0 measured, 1 new, 2 lost, 3 missing in both |
| `regions.geojson` | Selected cells in WGS 84 longitude and latitude, grouped by sign and shared sides into [regions](../examples/regions/README.md) |
| `volume.json` | Raw, selected and sensitivity results with measured, excluded and detected areas and signed net volume |
| `request.json` | Ready-to-use comparison request within the 64 KiB input limit |
| `manifest.json` | Snapshot IDs, layer, grid, sampling, units, warning, [diagnostics](#read-the-diagnostics) and normalized request with defaults |

The manifest is written last. Only use a successful run. A report without
`manifest.json` is unfinished. If you stop the command with Ctrl-C while it
reads the surveys, it leaves nothing behind. After that, or if a write fails,
it may leave partial files, and rerunning always requires a new directory. To
replay the example after a later edit on `main`, use the same snapshot IDs
and pass the saved request directly.

```sh
target/debug/grid62 compare "$work/site/icechunk" elevation "$before" "$after" \
    "$work/report/request.json" "$work/replay"
diff -qr "$work/report" "$work/replay"
```

Repeat any optional flags with the saved site and footprint files. The
manifest's `request_file` names the replay input. Its `request` object
includes defaults, so extracting it with `jq` can exceed 64 KiB. Grid62
saves compact JSON when it fits and preserves every setting. Otherwise
it copies the original request bytes.

### Read the diagnostics

`diagnostics` lists what to check before you rely on a report. The printed
summary, `manifest.json` and the `comparison` in `volume.json` hold the same
entries. They never change the results or the exit status.

```sh
jq -c '.diagnostics[] | [.code, .facts.cells]' "$work/report/manifest.json"
```

This example prints `["sampling.resampled",320]`. Match on `code` in a
script. The wording of `message` can change, and new codes can be added.
Entries keep the order of this table.

| `code` | Applies when | `facts` |
| --- | --- | --- |
| `vertical_reference.unknown` | The request has no `vertical_reference` | `{}` |
| `alignment.unverified` | The request has no `alignment` | `{}` |
| `coverage.retained` | A [footprint](FOOTPRINTS.md) excludes stored heights, with one entry per survey | `survey` (`before` or `after`), `cells`, `area_m2` |
| `sampling.resampled` | Some output cells are not plain copies of native cells | `cells`, `area_m2`, `native` cell size, output `grid`, `sampling` method |

An empty list does not vouch for the surveys. A supplied vertical reference
or alignment is your statement, and Grid62 neither checks nor applies it.

An output cell is a plain copy if the grid has the native cell size, `west`
and `north` are whole multiples of that size, and the zone of the grid is the
[primary zone](../SPEC.md#cell-addresses) of the cell's centre. Any other cell
takes the value of the native cell around its centre. A different cell size or
a shifted corner affects the whole grid. A zone edge affects only the part
beyond it, where the native cells do not line up with the grid. In this
example that is the half east of 12°E, including the cells without a height.
The entry does not cover an earlier import, which can resample the survey as
well.

### Verify the totals

The synthetic grid has 59,100 m² measured and 4,900 m² excluded. Raw fill
is 11,300 m³ and cut is 6,300 m³. Net changes from +5,000 m³ to +4,600 m³
at 0.5 m. Recompute both using GDAL and the 100 m² cell area.

```sh
gdal_translate -q -of XYZ "$work/report/change.tif" /vsistdout/ |
  awk 'tolower($3) ~ /nan/ {gap++; next}
       {n++; if ($3 > 0) fill += 100*$3; if ($3 < 0) cut -= 100*$3;
        if ($3 > 0.5 || $3 < -0.5) selected += 100*$3}
       END {print n, gap, fill, cut, fill-cut, selected}'
```

Expected output is `591 49 11300 6300 5000 4600`. Statistics use float64
differences. For other inputs, rounding in the float32 raster can matter
near a threshold. Open the two TIFFs and GeoJSON in QGIS. Set a diverging
colour ramp centred at zero on the change layer. Use unique values for
coverage and style the footprints by `direction`. The raised pad crosses
the zone edge. A measured zero has coverage 0 and remains visible.

### Choose thresholds and prepare real surveys

Each optional threshold needs a non-negative finite value and a source.
The default is zero. For each setting, count the full height difference
only where its magnitude **strictly exceeds** the chosen value. A +1 m
cell of 100 m² adds 100 m³ at a 0.2 m threshold. Raising a reference plane
by 0.2 m would give 80 m³, a different statistic. Tie cells still count
towards measured area. Projected area approximates horizontal ground area.

Supply observation labels as `before_date` and `after_date` strings,
independent of commit times. Leave unverified vertical references and
alignment out. Grid62 records them as unknown. Even when supplied, these
are caller statements. No datum conversion or registration is performed.

For field data, align both surveys externally on stable ground. For
example, export the registered pair and an eligibility mask from an xDEM
workflow. Apply the same mask to both rasters, setting excluded pixels to
no-data. Use a common footprint, then import each with `--no-data clear`
into a dedicated layer. Record the mask and alignment procedure in
`alignment`. Keep the original inputs and processing notes. Sensitivity
to a threshold supplies no confidence interval or test of significance.
A processing correction alone can produce an apparent surface change.

### Try two public elevation models

After the [Longyearbyen example](../examples/longyearbyen/README.md)
has created `$work/result`, reuse the saved snapshots and the exact
90 × 90 analysis grid. That example includes data attribution and
independent GDAL checks. This command uses the CLI binary built above.

```sh
ids="$work/result/snapshots.json"
cat > "$work/svalbard.json" <<'JSON'
{"epsg": 32633, "west": 511800, "north": 8664900,
 "cell_size_m": 20, "rows": 90, "cols": 90,
 "before_date": "1990", "after_date": "2009"}
JSON
target/debug/grid62 compare "$work/result/icechunk" elevation \
    "$(jq -r '."1990"' "$ids")" "$(jq -r '."2009"' "$ids")" \
    "$work/svalbard.json" "$work/svalbard-report"
```

All 8,100 pairs have observations in both crops. The warning about
unknown alignment is intentional. Use this case to check sampling.
