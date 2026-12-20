# What elevation was published here on May 20?

On May 12 a survey team reported **3.50 m** at one point. Six days later they
published **3.00 m**. Both answers came from flight C on May 2. The second
answer reflects a processing correction. On May 20, a reader would have
seen the corrected value.

![Eight synthetic publications. A zero elevation leads to two new surveys, a correction, a return to survey B, a gap, then two surveys measuring 2.25 m.](history.svg)

## Try the example

Run these commands from the repository root. The demo creates a local Icechunk
repository containing a single synthetic 10 m cell at 9.00005° E, 0.0005° N.
Each publication commits a height and a survey key together. The example
uses the default features and needs no external data.

```sh
work=$(mktemp -d)
cargo run --locked --example history -- demo "$work/site"
cargo run --locked --example history -- read \
  "$work/site/icechunk" "$work/site/manifest.json" \
  9.00005 0.0005 2024-05-20 2024-05-20 "$work/may"
cat "$work/may/history.json"
```

Open `$work/site/history.svg` for the full sequence. The single-day report in
`$work/may` has one sample published on May 18, with source key 3, survey C,
revision 2, acquired May 2. Each report includes the immutable snapshot IDs
in `history.json`. Keep the repository and the manifest together to replay a
query after further writes.

The first height and the first survey key are both zero. Withdrawing flight C
on June 1 reveals the March survey. On June 12 the site loses all eligible
coverage. That gap breaks the line and makes the next difference undefined.
The final two flights agree on 2.25 m even though the source changes.

## Query your own Grid62 repository

```text
history read REPO MANIFEST LON LAT FROM TO NEW_DIR
```

Pass a local repository, a JSON manifest, WGS 84 longitude and latitude in
degrees, two calendar dates and a fresh output directory. Both commands
refuse an existing output directory. The reader samples the nearest native
cell in the point's primary zone using `World::mosaic_on_at`.

- The opening sample is the last publication on or before `FROM`. The reader
  adds all later publications through `TO`. Set the dates equal to inspect
  the state at the end of one day.
- If the series starts after `FROM`, the first publication in range opens the
  trace. A query before the first publication returns an error.
- `delta_m` is the current height minus the previous sampled height. It is
  `null` on the first row and whenever either height is missing. A missing
  height is `null`. The `change` field describes coverage or a numeric change.
- Plot spacing follows publication order. Long series use fewer labels.
  The JSON retains every sample, including full source names and revisions.

Start with the demo's `manifest.json`. For a height-only repository, omit
both `source_layer` and `sources`. For example, replace the placeholder below
with the ID returned by a write to your own metre-valued layer.

```json
{
  "layer": "height",
  "vertical_reference": "Site benchmark BM-4",
  "snapshots": [
    {"published": "2024-05-12", "event": "update", "snapshot": "<snapshot ID>"}
  ]
}
```

Use distinct snapshot IDs in publication order. Manifest order breaks ties
within a day. Each event is `survey`, `correction`, `withdrawal` or `update`.
These labels describe the publication as a whole. They do not establish
the cause of a change at a particular point. Keep one native resolution,
metre units (`m`) and a consistent vertical reference throughout the series.

For per-cell provenance add a dimensionless (`1`) UInt8 `source_layer` at the
same resolution. Its keys index the `sources` array starting at zero. Give
each distinct survey revision a permanent slot, for example
`{"survey":"C","revision":2,"acquired":"2024-05-02"}`. Keys 0–254 are valid.
The layer reserves 255 for fill. Clear both layers together with NaN when a
cell loses coverage. See [survey lineage](../lineage/README.md) for one way
to recompute the winning survey after a withdrawal.

The manifest supplies publication dates, survey metadata and the vertical
reference. Preserve and verify it with the archive. The reader checks the
selected snapshots, units, source coverage and key lookups. It cannot verify
survey alignment, infer a datum or establish physical motion. Without a
source layer the report leaves provenance null.

## Reproduce the chart

```sh
cargo test --locked --example history
cmp "$work/site/history.svg" examples/history/history.svg
```

Fresh runs create different snapshot IDs and reproduce the same SVG.
