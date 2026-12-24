# Where did the terrain change?

A simulated excavation and raised pad sit on opposite sides of a small site.
The pad crosses the boundary between UTM zones 32 and 33. To compare two
surveys, take the **later height minus the earlier height** at each output
centre. The same location can have a stored copy in both zones.

![Elevation differences and survey coverage on a 10 m grid](../../cli/src/comparison/change.svg)

## Make the comparison

Run from the repository root. All survey data is generated locally. The
command creates a new directory and refuses to reuse an existing one.

```sh
work=$(mktemp -d)
cargo run --locked --features geotiff --example terrain -- "$work/site"
echo "$work/site"
```

| File | How to use it |
| --- | --- |
| `change.svg` | Open the signed map in a browser. Mint shows a rise and orange a fall. |
| `change.tif` | Open in QGIS. The float32 band stores signed metres. Zero means measured and unchanged. NaN means a comparison was impossible. |
| `coverage.tif` | Use categorical colours for 0 measured, 1 new, 2 lost and 3 missing in both surveys. |
| `comparison.json` | Keep both immutable snapshot IDs, the layer, units, vertical reference, sampling policy and grid. |
| `icechunk/` | Keep this local repository alongside the JSON file to reopen the original pair after later commits. |

## Inspect changed regions

Open the [region footprints](../regions/README.md) in a GIS to locate
connected patches of rising and falling ground. The example reads both
saved snapshots and groups neighbouring cells above a threshold.

## Check the result

The 32 × 20 grid covers 320 × 200 projected metres. Both surveys measured
591 centres. Of those, 95 rose, 61 fell and 435 stayed level. There are
21 newly observed cells, 15 lost observations and 13 gaps common to both
surveys. The smallest and largest changes are −2 m and +2 m.

The [fixture](../../cli/src/comparison/fixture.rs) samples each zone
independently, including overlap. It explicitly clears lost observations
with NaN. A patch that skips a missing sample would leave a previous height
in place. The CLI and the [example reader](common.rs) use the same
[sampler](../../cli/src/comparison/sample.rs). It builds one `MosaicPlan`
for both snapshots on an EPSG:32632 grid whose northwest corner is
(833820, 300) m. Each output centre takes its nearest native value in the
primary zone. For example, two adjacent centres at 833975 and 833985 m
easting both rose by 2 m in row 6. They lie on opposite sides of 12°E.
A [separate check](../../CONTRIBUTING.md#compare-one-survey-in-rust-go-and-python)
reads the same survey with Go and Python.

Run `cargo test --locked --features geotiff --example terrain` to check
the snapshot order, coverage, TIFF tags, sample values and exact SVG output.
New runs use different snapshot IDs and reproduce the same map.

## How much projection work is shared?

The comparison projects each centre once and reuses its source address for
both snapshots. Footprints and sites use the same geographic coordinates.
Region export caches corners only when the grid has at most 65,536 cells
and the selected cells would visit more corners than the grid has vertices.

For a larger check, we compared two 256 × 256 surveys on a 1 m EPSG:32632
grid starting at (500000, 256) m. The first survey measured zero everywhere.
The second raised the main diagonal by 1 m (sparse) or raised every cell by
1 m (dense). The masked case applied a western half footprint to the dense
second survey. All three output directories matched the original byte for
byte using the same snapshot IDs.

| Case | Setup and sampling (ms) | Corner projections | Region export (ms) | Peak RSS (KiB) |
| --- | ---: | ---: | ---: | ---: |
| Sparse | 329 → 188 | 1,024 → 1,024 | 12 → 12 | 26,544 → 27,460 |
| Masked | 378 → 220 | 131,072 → 33,153 | 875 → 846 | 29,100 → 27,392 |
| Dense | 332 → 191 | 262,144 → 66,049 | 1,750 → 1,687 | 28,272 → 27,164 |

Each pair shows the original implementation (`142d26c`) and the shared
plan in one local run per case with Rust 1.93.1, optimisations off, one
worker and a filesystem store. We timed setup from mask parsing through
cell classification, and timed region export including GeoJSON encoding.
We counted calls inside the corner projection and measured process peak
RSS with `/usr/bin/time`. Timings and memory vary across runs. For dense
changes, writing the individual cell geometries still takes most of the
time.

## Measure cut and fill

Pass the saved site to the [cut and fill report](../volume/README.md) to
integrate height changes over the measured area. The report includes both
snapshot IDs and accounts separately for each type of gap.

## Before comparing real surveys

Check horizontal alignment on stable ground, match vertical references and
units, and record acquisition dates separately from commit times. Document
instrument error and registration uncertainty before choosing a threshold.
A difference can reflect a correction, a change in sampling or actual motion.
This synthetic example demonstrates the arithmetic only. It uses an
arbitrary common height reference. The projected output files are ordinary
GeoTIFFs. The example test [imports](../../docs/guide.md#import-a-geotiff)
`change.tif` into a separate layer and checks all 640 values on the
original UTM grid, including gaps and cells across the zone boundary.
