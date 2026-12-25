# Compare the same work sites on every survey

The work boundary can stay fixed even when a new flight covers less ground.
Use [the synthetic comparison](README.md#compare-two-surveys) to build the
CLI, create the two surveys and set `work`, `before` and `after`. From
the repository root, run

```sh
target/debug/grid62 compare "$work/site/icechunk" elevation "$before" "$after" \
    "$work/grid.json" "$work/by-site" --sites cli/sites.geojson
jq '.sites[] | {id, inside_cells, measured_area_m2, excluded_area_m2, volumes}' \
    "$work/by-site/sites.json"
```

The [sample boundaries](sites.geojson) include a pad crossing 12°E with
a hole and one site made of two separate corners. With the example's
0.5 m threshold, the two sites have very different coverage.

| Site | Centres inside | Measured | Excluded | Net |
| --- | ---: | ---: | ---: | ---: |
| pad | 137 | 13,700 m² | 0 m² | +8,600 m³ |
| two corners | 50 | 1,800 m² | 3,200 m² | 0 m³ |

The corners have 1,700 m² of new coverage and 1,500 m² of lost coverage.
The remaining 1,800 m² were measured twice with no change. A site with
no paired samples has `status: no_shared_coverage` and null statistics
and volumes. A site with no grid centres has `status: no_centres`.
When the entire grid lacks paired samples, a comparison with
[observation footprints](FOOTPRINTS.md) still produces the coverage and
site reports. A comparison without footprints fails in this case.

## Supply boundaries

Use a WGS 84 GeoJSON FeatureCollection with longitude, latitude pairs and
a unique nonempty string or integer `id` on each Feature. Strings and
integers are distinct. Use simple valid Polygon or MultiPolygon geometry.
Close each ring and place holes after the exterior. Grid62 checks structure
and coordinate ranges. Validate topology such as self-intersections and
misplaced holes in a GIS before use.

- Each centre is transformed once into longitude and latitude. Segments are
  straight in those coordinates. Each ring must span less than 180° after
  unwrapping about the first vertex. A small ring can cross the date line.
- Exterior boundaries count. Hole boundaries and interiors stay out.
  The tolerance for a point on an edge is 10⁻¹⁰ degrees. Parts within one
  feature form a union. Different features count overlapping centres
  independently, so adding site totals can double-count ground.
- Areas count whole projected cells within the supplied grid only. Narrow
  features may miss every centre. Choose a grid covering the entire site.
  Supply `--before-footprint` and/or `--after-footprint` to exclude heights
  outside each flight. This leaves `inside_cells` fixed while restricting
  measured coverage, statistics and volumes.
- The site file is limited to 1 MiB and 256 features. The number of grid
  cells times the total vertex count, including closing positions, may
  not exceed 32 million. The largest grid of 262,144 cells leaves 122 positions.

The full-grid TIFFs, volumes and changed regions keep their original extent.
`sites.json` reports each input feature in order. Min, mean and max in
`difference_m` include all paired samples, including zero. Volumes keep the
full signed difference when its magnitude strictly exceeds the selected
threshold. The sensitivity table in `volume.json` covers the whole grid.

The output includes an exact copy of the input in `sites.geojson`, including
properties. Check it for private information before sharing. The manifest
records the mask policy, grid, IDs and threshold. Reuse the saved GeoJSON
with the same request for the next pair.

## Check the pad with GDAL

This independent check uses GDAL's default pixel-centre rule. The sample
edges do not intersect any centre. The small site makes projecting its
vertices a good approximation for this check.

```sh
jq '.features = [.features[0]]' cli/sites.geojson > "$work/pad.geojson"
ogr2ogr -t_srs EPSG:32632 "$work/pad.gpkg" "$work/pad.geojson"
gdal_rasterize -q -burn 1 -init 0 -ot Byte -te 833820 100 834140 300 -ts 32 20 \
    "$work/pad.gpkg" "$work/pad.tif"
gdal_translate -q -of XYZ "$work/pad.tif" "$work/pad.xyz"
gdal_translate -q -of XYZ "$work/by-site/change.tif" "$work/change.xyz"
paste "$work/pad.xyz" "$work/change.xyz" |
  awk '$3 == 1 {n++; if (tolower($6) ~ /nan/) gaps++;
       else if ($6 > 0.5 || $6 < -0.5) net += $6 * 100}
       END {print n, gaps+0, net+0}'
```

Expected output is `137 0 8600`.
