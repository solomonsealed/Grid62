# Estimate cut and fill between surveys

How much ground rose or fell inside a survey boundary? This Rust example
reopens the two saved [terrain snapshots](../terrain/README.md), measures
their shared coverage and integrates signed elevation changes on a common
grid. The synthetic site straddles the boundary between UTM zones 32 and 33.

## Run the example

From the repository root, generate the survey once in a new directory.
The first command needs the GeoTIFF feature for the map export. The volume
calculation reads the original snapshots directly.

```sh
work=$(mktemp -d)
cargo run --locked --features geotiff --example terrain -- "$work/site"
cargo run --locked --example volume -- "$work/site" > "$work/volume.json"
cat "$work/volume.json"
```

The terminal summary goes to stderr. The JSON report on stdout includes
the input snapshot IDs, analysis grid, units, cell area, measured and
excluded areas, threshold and volumes. Keep the site directory to repeat
the calculation against those same snapshots.

To count only changes larger than 0.5 m, use the optional final argument.

```sh
cargo run --locked --example volume -- "$work/site" 0.5
```

The threshold defaults to zero and must be finite and non-negative.
A measured cell contributes its full height difference if the magnitude
strictly exceeds the threshold. Smaller changes, ties and unchanged
cells still count towards the measured area.

## Check the result

With no threshold, the saved site contains **11,300 m³ of fill**,
**6,300 m³ of cut** and **+5,000 m³ net** over 59,100 m² of shared
coverage. Another 4,900 m² lack at least one observation. At 0.5 m the
net becomes +4,600 m³ because cells exactly at the threshold drop out.

There are 20 × 32 output cells, each 10 m × 10 m. Measured and excluded
areas should add up to **64,000 m²**. Each centre selects its primary
zone once. Summing both native zone arrays would count their shared
strip twice.

For a small check, raise one 100 m² cell by 2 m and lower another by
1 m. The [tests](main.rs) verify the following values.

| Snapshot order | Fill | Cut | Net |
| --- | ---: | ---: | ---: |
| Earlier to later | 200 m³ | 100 m³ | +100 m³ |
| Later to earlier | 100 m³ | 200 m³ | −100 m³ |

```sh
cargo test --locked --example volume
```

## How to interpret the numbers

- Subtract earlier elevation from later elevation in metres. Multiply
  rises and the magnitudes of drops by the projected cell area. Their
  sums give positive fill and cut volumes. Net is fill minus cut.
- The projected area is the absolute determinant of the grid's two
  pixel axes. This approximates horizontal ground area. Check projection
  distortion before applying the method over a larger site.
- New coverage, lost coverage and cells missing from both surveys are
  excluded and reported separately. With no shared measurements the
  command stops because there is no volume estimate.
- For field data, co-register both surveys, check a stable reference
  surface and reconcile vertical datums and units. Choose a threshold
  that accounts for survey noise and registration uncertainty. These
  estimates describe changes in surface volume. They cannot establish
  the mass of material moved or what caused the changes.
