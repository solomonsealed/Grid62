# Review a comparison in QGIS

Add `--qgis` to `grid62 compare` to give a reviewer a map of the two
saved surveys. The CLI writes a project and two styles alongside the
usual comparison files. Generating them requires no QGIS installation.

After the [two-survey example](README.md#compare-two-surveys), use the
same inputs and a new output directory.

```sh
target/debug/grid62 compare "$work/site/icechunk" elevation "$before" "$after" \
    "$work/grid.json" "$work/review" --qgis
jq '.qgis, .warning' "$work/review/manifest.json"
```

Move the whole `review` directory together and open **Grid62.qgs**. The
project uses relative paths and opens on the UTM grid in the request.
The reviewer needs neither the repository nor the CLI. To open a TIFF
separately, keep the matching `.qml` file beside it.

## Read the map

- **Height change** shows later minus earlier in metres. Mint marks a rise,
  orange a fall and dark blue zero. The continuous scale spans the largest
  absolute measured difference in both directions. A report with only
  zeros or no pairs uses a display range of ±1 m. Compare legends before
  comparing colours across reports.
- **Survey coverage** shows through gaps. Hide Height change to inspect
  the full coverage layer. Dark blue marks paired observations, purple
  new coverage, yellow lost coverage and grey gaps in both surveys.
- **Inspection cells** is initially hidden. Turn it on to outline cells
  whose absolute change strictly exceeds the selected threshold. In this
  example 104 cells exceed 0.5 m. Ties remain visible in the unfiltered
  raster. When no cells qualify, the project omits this layer and
  `regions.geojson` has an empty feature list.

The scale uses the float32 TIFF values. Inspection cells and totals use
the original float64 differences. Check `volume.json` for the selected
threshold and paired area, and `manifest.json` for the snapshot IDs,
display range and alignment warning. Check the vertical reference and
registration before interpreting physical change.

## Reuse a report

The flag works alongside [observation footprints](FOOTPRINTS.md) and
[site boundaries](SITES.md). Footprints affect the map, coverage and
statistics. Sites add summaries for their own areas. The project displays
the full analysis grid. If footprints leave no shared coverage, the map
still shows coverage and the volumes are null.

Review the report for private coordinates, input properties and metadata
before sharing. Keep the original repository and saved inputs to replay
the analysis. Pass `--qgis` again to regenerate the map.

## Try the Longyearbyen surveys

Follow the [Longyearbyen walkthrough](../examples/longyearbyen/README.md)
through the snapshot comparison. Reuse its `$work` directory. This command
takes the grid from the saved metadata and requests an inspection outline
at a purely illustrative 5 m threshold.

```sh
ids="$work/result/snapshots.json"
jq '{
    epsg, west:.transform[2], north:.transform[5],
    cell_size_m:.transform[0], rows:.shape[0], cols:.shape[1],
    before_date:"1990", after_date:"2009",
    threshold:{metres:5, source:"Example display cutoff for inspecting cells only"}
}' "$ids" > "$work/grid.json"
target/debug/grid62 compare "$work/result/icechunk" elevation \
    "$(jq -r '.["1990"]' "$ids")" "$(jq -r '.["2009"]' "$ids")" \
    "$work/grid.json" "$work/review" --qgis
```

Open the moved project and check the status bar for EPSG:32633. On the
reference crops the 90 × 90 grid has 8,100 paired cells. GDAL read back
every centre and signed change from `change.tif` within 0.0001 m of
`samples.tsv`. This checks the exported numbers. The inputs have not
been independently aligned for a physical change estimate.

Data © Norwegian Polar Institute via xDEM, cropped, resampled and
differenced under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
Retain the [source credit and processing history](../examples/longyearbyen/README.md#data-credit)
when sharing derivatives.
