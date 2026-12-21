# Map the areas a survey team should inspect

Start with two [synthetic surveys](../terrain/README.md). A raised pad
crosses 12°E between UTM zones 32 and 33. An excavation lies farther west.
The Rust example reopens both saved snapshots, groups neighbouring cells
that rose or fell together and prints a table of candidate inspection areas.

## Run offline

Run these commands from the repository root. If you already generated
the terrain example, reuse its directory in the second command.

```sh
work=$(mktemp -d)
cargo run --locked --features geotiff --example terrain -- "$work/site"
cargo run --locked --example regions -- "$work/site" > "$work/regions.geojson"
```

The table goes to stderr and the GeoJSON goes to stdout. With the default
threshold of 0 m the two regions should have the following values.

| Region | Cells | Projected area | Mean height change |
| --- | ---: | ---: | ---: |
| gain-r1-c13 | 95 | 9,500 m² | +1.189 m |
| loss-r11-c4 | 61 | 6,100 m² | −1.033 m |

To ignore changes of 0.5 m or less, pass a threshold in metres. The
threshold must be finite and non-negative.

```sh
cargo run --locked --example regions -- "$work/site" 0.5 > "$work/larger.geojson"
```

## Inspect the footprints

Open `regions.geojson` as a vector layer in QGIS. Categorize the fill by
`direction`, turn off outlines and zoom to the layer. The gain should
continue across the zone boundary. Style by `delta_m` to see the stepped
heights within each area. To get one outline per patch, dissolve the
features by `region`.

Each feature covers one changed 10 m × 10 m cell. The four sides connect
neighbours of the same sign. Touching corners alone leave patches separate.
Each location on the comparison grid samples its primary zone once. New
coverage, lost coverage, gaps and cells at or below the threshold stay
outside the regions. A cell split at the date line keeps one feature and
contributes its area once.

The collection includes three pieces of information in addition to its
cell geometries.

- `comparison` records the snapshot IDs, source, sampling method, units
  and projected grid. Area uses the projected cell size and approximates
  ground area. Geometry coordinates are WGS 84 longitude and latitude.
- `threshold_m` and `connectivity` record the selection rule. Only
  absolute differences **greater than** the threshold qualify.
- `regions` holds one summary per patch in row-major order. Each ID uses
  the sign and the first cell's zero-based row and column. Repeating the
  same comparison preserves the IDs. A different threshold can change them.
  Bounds run west, south, east, north in degrees. West greater than east
  means the region crosses the date line.

Before interpreting real data, align the surveys and check units, vertical
datum and measurement uncertainty on stable ground. Misregistration can
create apparent gains and losses along steep slopes. Coarser sampling can
join or erase small patches. Inspect candidate regions before assigning a
physical cause.

Run `cargo test --locked --example regions` to check gaps, thresholds,
region boundaries, the UTM seam and the date line.

## Measure GeoJSON export

The writer streams one feature per selected cell and keeps one summary
per region. When the [comparison caches projected corners](../terrain/README.md#how-much-projection-work-is-shared),
the writer also reuses up to 4,093 encoded coordinate pairs. It still
clips cells touching or crossing 180° individually.

To time the [four synthetic cases](tests.rs) without writing files, run

```sh
cargo test --locked --example regions measure_export -- --ignored --nocapture
```

To inspect the GeoJSON and text tables or compare two builds byte for byte,
set `GRID62_REGIONS_DIR` to an existing empty directory. The four cases
together write about 76 MiB. Use a fresh directory for each run.

All cases use a 256 × 256 grid of 1 m cells in EPSG:32632. The sparse case
raises only the main diagonal. The masked case raises the western half
and loses coverage in the east. Dense raises every cell, while checkerboard
alternates gains and losses so every cell forms its own region. All gains
and losses are 1 m in magnitude.

| Case | GeoJSON bytes | Export time (ms) | Peak RSS (KiB) |
| --- | ---: | ---: | ---: |
| Sparse | 142,899 | 15.3 → 10.3 | 7,924 → 7,944 |
| Masked | 11,896,009 | 879.8 → 252.6 | 8,444 → 8,756 |
| Dense | 23,800,664 | 1,730.9 → 509.8 | 8,972 → 9,256 |
| Checkerboard | 36,685,683 | 3,067.8 → 1,510.8 | 23,928 → 18,660 |

Each pair compares `bf87ff9` with the updated writer. The files matched
byte for byte. Values are medians of three local runs per case, alternating
build order with Rust 1.93.1, optimisations off and one low-priority process
at a time. We timed export through the final flush of both files on tmpfs.
For peak RSS we ran each case in a separate process under `/usr/bin/time`.
These measurements exclude survey reads and depend on the build and host.
