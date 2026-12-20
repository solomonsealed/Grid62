# Compare two survey dates in Svalbard

The Norwegian Polar Institute mapped this site south of Longyearbyen in
1990 and 2009. The [Rust example](main.rs) samples both prepared crops into
20 m cells, saves two snapshots in a local repository and reopens them by
ID. It exports 8,100 pairs of heights from a 1.8 km square in UTM zone 33.

Use this example to check sampling and historical reads. The
[Sierra Nevada example](../survey/README.md) uses a different test, with
a deliberate edit to a single survey across two zones.

## Prepare the two inputs

Use Bash, curl, sha256sum and GDAL. The two optional downloads total about
9 MB. Run from the repository root. Keep the temporary directory for the
remaining steps.

```bash
set -eu
work=$(mktemp -d)
rev=b09c2758d6204a73bbea8eecac776dc500517144
src="https://raw.githubusercontent.com/GlacioHack/xdem-data/$rev/data/Longyearbyen"
for f in DEM_1990.tif DEM_2009_ref.tif; do
  curl -fsSL "$src/$f" -o "$work/$f"
done
(
  cd "$work"
  sha256sum -c <<'CHECKSUMS'
c9b0b556021545118492509433865e353b47b98105cf4519d3fb41980304e2c2  DEM_1990.tif
6180136b56438dc67179b70ce99380ab30fa99cb082b3228659f3fe4cff2650a  DEM_2009_ref.tif
CHECKSUMS
)
for f in DEM_1990.tif DEM_2009_ref.tif; do
  gdalwarp -q -te 15.50 78.04 15.60 78.06 -ts 256 256 -r near -et 0 \
    -t_srs EPSG:4326 -of GTiff -co COMPRESS=DEFLATE -co TILED=YES \
    -dstnodata -9999 "$work/$f" "$work/crop-$f"
done
```

The original Float32 rasters have 1,332 columns, 985 rows, 20 m spacing,
ETRS89 / UTM 33N coordinates (EPSG:25833), ZSTD compression and −9999
fill. GDAL reprojects and crops each source to the same WGS 84 grid,
using nearest-neighbour sampling. Grid62 reads this north-up PixelIsArea
subset and samples the containing source pixel at each metric cell centre.
The intermediate grid introduces a second sampling step. It cannot create
extra detail. Never relabel an ETRS89 file as WGS 84.

## Save and compare the snapshots

```bash
cargo run --locked --features geotiff --example longyearbyen -- "$work" "$work/result"
head -n 2 "$work/result/samples.tsv"
cat "$work/result/snapshots.json"
```

Use a new output directory for each run. The example checks the expected
extent and rejects missing samples in either crop. Both flights cover the
entire comparison area, so a missing pixel cannot inherit a previous
measurement. Keep the local `icechunk/` repository and `snapshots.json`
together. Snapshot IDs vary with the run.

## Check against a second reader

Independently warp the same prepared inputs onto the exact 90 × 90 Grid62
window. The projected outer edges in metres are 511800 W, 8663100 S,
513600 E and 8664900 N in EPSG:32633.

```bash
for f in DEM_1990.tif DEM_2009_ref.tif; do
  gdalwarp -q -te 511800 8663100 513600 8664900 -tr 20 20 -et 0 \
    -r near -t_srs EPSG:32633 "$work/crop-$f" "$work/reference-$f"
  gdal_translate -q -of XYZ "$work/reference-$f" "$work/$f.xyz"
done
tail -n +2 "$work/result/samples.tsv" > "$work/values.tsv"
paste "$work/DEM_1990.tif.xyz" "$work/DEM_2009_ref.tif.xyz" "$work/values.tsv" |
  awk 'function abs(x) { return x < 0 ? -x : x }
    NF != 11 || $1 != $7 || $2 != $8 || $4 != $7 || $5 != $8 ||
    abs($3 - $9) > 0.0001 || abs($6 - $10) > 0.0001 ||
    abs(($6 - $3) - $11) > 0.0001 { bad++ }
    END { print NR, "pairs checked,", bad+0, "mismatches"
          exit (NR != 8100 || bad != 0) }'
```

In the reference run with GDAL 3.13.3 all **8,100 pairs** agreed to
0.0001 m, including their signed differences. The first centre at
(511810, 8664890) read 644.870 m and 635.588 m. The tolerance checks
numeric agreement after text export. It says nothing about survey accuracy.

The difference column is 2009 minus 1990. Verify vertical references,
co-register the models on stable ground, mask unsuitable surfaces and
evaluate survey uncertainty before interpreting apparent terrain change.
No vertical datum correction was applied.

## Data credit

© Norwegian Polar Institute, [Terrengmodell Svalbard (S0 Terrengmodell)](https://doi.org/10.21334/NPOLAR.2014.DCE53A47),
via the [xDEM example data](https://github.com/GlacioHack/xdem-data/blob/b09c2758d6204a73bbea8eecac776dc500517144/README.md).
The two elevation models are credited under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
The steps above crop, reproject, resample and subtract heights.
Retain the credit and describe your changes when sharing derived outputs.
