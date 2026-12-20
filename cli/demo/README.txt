Grid62   /   Two synthetic surveys across 12°E

Extract the whole folder. Open Grid62.qgs in QGIS or change.svg in a
browser. Both maps show all measured differences on a 10 m grid. The
raised pad straddles UTM zones 32 and 33. Look southwest for the pit.

Height change
  After minus before in metres. Green indicates rising ground, orange
  indicates falling ground. Dark blue is measured zero. The GeoTIFF
  stores NaN where a height is missing. The exact colors fit this demo.

Coverage
  Hide the height layer to see all categories. Code 0 means measured
  twice, 1 new (lavender), 2 lost (yellow), 3 absent twice (slate).
  Can you recover the excluded area and identify which flight has a
  gap in the northwest?

Inspection cells
  Enable the top layer to see 104 footprints with an absolute difference
  strictly greater than 0.5 m. Dissolve by region for the two outlines.

Independent check
  Each cell covers 100 projected m². Of 640 cells, 591 are comparable.
  The second flight lost 15, gained 21 and neither measured 13.
  The excluded area is 4,900 m². Multiply positive heights by 100
  for fill and the magnitude of negative heights by 100 for cut.
  Raw fill is 11,300 m³ and cut is 6,300 m³. Net is +5,000 m³.
  Keep the entire difference for each selected cell to get +4,600 m³
  at 0.5 m. Compare these values with volume.json.

Source
  Grid62 contributors, synthetic terrain example, Apache-2.0.
  https://github.com/solomonsealed/Grid62
  Use grid62 demo-bundle NEW_FILE.zip to regenerate the example.
  Snapshot IDs vary. This archive omits the store and contains ordinary
  GeoTIFFs. Verify extracted files with sha256sum -c SHA256SUMS.

The example uses an arbitrary shared zero. Verify registration, vertical
references and uncertainty before interpreting differences on real sites.
