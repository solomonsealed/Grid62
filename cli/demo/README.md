# Review a survey comparison in QGIS

The demo compares two synthetic surfaces across 12°E. A pad rises across
the boundary between UTM zones 32 and 33. Southwest of it, the ground falls.
The two surveys also cover slightly different areas.

![Grid62 change map in QGIS with 104 inspection cells outlined in white](qgis.png)

## Generate the ZIP

Run from the repository root. Only the person generating the ZIP needs
Rust. The recipient can open the extracted project without Grid62.

```sh
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target
work=$(mktemp -d)
target/debug/grid62 demo-bundle "$work/survey.zip"
unzip -q "$work/survey.zip" -d "$work/review"
(cd "$work/review/Grid62" && sha256sum -c SHA256SUMS)
```

The command creates an in-memory Icechunk repository, writes the
[terrain fixture](../../shared/comparison/fixture.rs) and samples both
snapshots with the same code as [`grid62 compare`](../README.md#compare-two-surveys).
It accepts only a new ZIP path. It does not read an existing repository
or upload files. The command prints the archive's SHA-256 and the two
snapshot IDs. Each run gets new IDs, so the ZIP's checksum will vary.
The file inventory inside covers the other 11 files.

## Inspect the map

1. Extract the complete folder and open **Grid62.qgs**. It uses local,
   relative paths. Alternatively, open `change.svg` in a browser.
2. Toggle **Inspection cells** to reproduce the screenshot. Each white
   outline marks a cell that changed by more than 0.5 m in magnitude.
   The GeoJSON contains 65 rising and 39 falling cells. Group by `region`
   to identify the two patches.
3. Hide **Height change** and inspect **Survey coverage**. Which survey
   lacks measurements in the northwest? Can you recover the excluded
   area using the coverage codes in `manifest.json`?
4. Compare your totals with `volume.json`. Use the [GDAL check](../README.md#verify-the-totals)
   with `$work/review/Grid62/change.tif` as the input.

The raster styles are embedded in the project. The same styles are supplied
as `.qml` files for opening the TIFFs directly. The signed palette uses
the seven exact differences in this demonstration. Choose a continuous
palette appropriate to your data for real surveys.

## Verification

After moving the extracted folder, QGIS 3.40.15 opened all three layers
in the EPSG:32632 project. The screenshot shows the inspection layer
enabled. GDAL 3.13.3 found 435 unchanged cells among 591 measured cells.
The remaining 49 cells lack at least one height. Each cell covers 100 m².

| Quantity | Value |
| --- | ---: |
| Excluded area | 4,900 m² |
| Raw fill | 11,300 m³ |
| Raw cut | 6,300 m³ |
| Raw net | +5,000 m³ |
| Net at a strict 0.5 m threshold | +4,600 m³ |

For a separate date-line check, two 4 × 2 EPSG:32660 rasters covered
eastings 833960–834000 m and northings 80–100 m. A uniform 1 m rise
produced eight features and +800 m³. The two cells intersecting 180°
each have two polygon parts. Each contributes to the total only once.
The [region tests](../../examples/regions/tests.rs) also check the split
from both sides of the date line.

These ordinary GeoTIFFs are intended for local use. The synthetic pair
has an arbitrary common height reference. Corrections and registration
errors can produce apparent changes in a real comparison.
