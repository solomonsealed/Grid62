# Compare flights with different coverage

A second flight covers only half of a site. The other half still has
heights from the first flight, even after importing with `--no-data clear`.
Those heights can make the site look fully measured. Compare the two
snapshots with a footprint for the second flight to see how much ground
both flights observed.

## Reproduce the difference

Build the [CLI](README.md) and run from the repository root with GDAL
and jq. The two GeoTIFFs start at the same upper-left corner in UTM 32N.
The first covers eight 10 m cells. The second raises the western four by 1 m.

```sh
bin=target/debug/grid62
work=$(mktemp -d)
repo="$work/surveys"
gdal_create -of GTiff -outsize 4 2 -ot Float32 -burn 10 -a_srs EPSG:32632 \
    -a_ullr 500000 100 500040 80 "$work/first.tif"
gdal_create -of GTiff -outsize 2 2 -ot Float32 -burn 11 -a_srs EPSG:32632 \
    -a_ullr 500000 100 500020 80 "$work/smaller.tif"
"$bin" init "$repo"
empty=$("$bin" create-layer "$repo" elevation 10m m | jq -r .snapshot)
before=$("$bin" import "$repo" elevation "$work/first.tif" --expect "$empty" \
    --stream 8192 --no-data clear | jq -r .snapshot)
after=$("$bin" import "$repo" elevation "$work/smaller.tif" --expect "$before" \
    --stream 8192 --no-data clear | jq -r .snapshot)

cat > "$work/grid.json" <<'JSON'
{"epsg":32632,"west":500000,"north":100,"cell_size_m":10,"rows":2,"cols":4}
JSON
cat > "$work/west.geojson" <<'JSON'
{"type":"Polygon","coordinates":[[
  [8.9999,0],[9.00018,0],[9.00018,0.001],[8.9999,0.001],[8.9999,0]
]]}
JSON
"$bin" compare "$repo" elevation "$before" "$after" "$work/grid.json" "$work/stored"
"$bin" compare "$repo" elevation "$before" "$after" "$work/grid.json" "$work/observed" \
    --after-footprint "$work/west.geojson"
jq '.selected | {measured_area_m2, lost_area_m2, net_m3}' \
    "$work/stored/volume.json" "$work/observed/volume.json"
```

| Basis | Paired area | Lost area | Net |
| --- | ---: | ---: | ---: |
| Stored heights | 800 m² | 0 m² | +400 m³ |
| Flight observations | 400 m² | 400 m² | +400 m³ |

Net volume alone misses the difference. In the eastern four cells,
`coverage.tif` changes from measured (0) to lost (2) and `change.tif`
changes from zero to NaN. The CLI only reads the two snapshots.

## Choose footprints

Use `--before-footprint A.geojson`, `--after-footprint B.geojson` or both.
Each footprint describes where that survey has valid observations. An
omitted footprint accepts every stored height for that snapshot. Supply
holes where patches retained old data. Grid62 cannot infer validity from
equal heights, changed chunks or commit dates.

Use a WGS 84 Polygon or MultiPolygon, a Feature, or a nonempty
FeatureCollection of such geometries. Footprint features need no IDs.
Their union counts each grid centre once. The [site geometry rules and
limits](SITES.md#supply-boundaries) apply separately to each file. Exterior
edges count. Hole interiors and edges stay out. Use valid rings in
longitude, latitude order and omit legacy `crs` members.

Each centre needs a stored height inside the corresponding footprint to
count as observed. Grid62 classifies coverage after this check. Both TIFFs,
all threshold results, changed regions and [site reports](SITES.md) use
those same classifications. Add `--sites SITES.geojson` for fixed work
boundaries. Sites retain their full area inside the analysis grid.

With footprints, a comparison with no shared observations keeps its
coverage report, returns `status` of `no_shared_coverage` and sets changed
area, cut, fill and net to JSON null. Paired observations with equal
heights have `status` of `measured` and zero change.

## Audit and replay

In the command summary and `manifest.json`, `observations.before` and
`observations.after` each partition the grid into three counts with
corresponding areas in square metres.

- `stored_missing_cells` counts missing data anywhere on the grid.
- `excluded_stored_cells` counts heights outside the supplied footprint.
- `observed_cells` counts the remaining heights.

If a footprint excludes stored heights, [`diagnostics`](README.md#read-the-diagnostics)
has a `coverage.retained` entry with the survey, cells and area. The example
reports 4 cells or 400 m² for the `after` survey. Without the footprint there
is no such entry, although the heights in the east are equal.

The report copies each supplied file byte for byte as
`before-footprint.geojson` or `after-footprint.geojson`, including any
private properties. Review these before sharing. Reuse the saved files
and request with the recorded snapshot IDs, even after a later import.
Swap the footprints along with the IDs for a reverse comparison.

```sh
"$bin" compare "$repo" elevation "$before" "$after" "$work/observed/request.json" "$work/replay" \
    --after-footprint "$work/observed/after-footprint.geojson"
diff -qr "$work/observed" "$work/replay"
```
