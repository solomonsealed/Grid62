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
