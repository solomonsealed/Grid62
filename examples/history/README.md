# What elevation was published here on May 20?

On May 12 a survey team reported **3.50 m** at one point. Six days later they
published **3.00 m**. Both answers came from flight C on May 2. The second
answer reflects a processing correction. On May 20, a reader would have
seen the corrected value.

![Eight synthetic publications. A zero elevation leads to two new surveys, a correction, a return to survey B, a gap, then two surveys measuring 2.25 m.](../../cli/src/history/history.svg)

## Try the example

Run these commands from the repository root. The demo creates a local Icechunk
repository containing a single synthetic 10 m cell at 9.00005° E, 0.0005° N.
Each publication commits a height and a survey key together. The example
uses the default features and needs no external data.

With the [Grid62 CLI](https://github.com/solomonsealed/Grid62/blob/main/cli/README.md#check-the-height-published-on-a-given-day)
installed, replace `cargo run --locked --example history --` with
`grid62 history`. Both entry points use the same reader and write the same
reports for a given manifest, repository and query.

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
refuse an existing output directory. The reader uses `Window::at_point` to
locate the native cell in the point's primary zone. Each publication opens
one read-only Icechunk session for its layer descriptions, height and
optional source key. The reader checks the native resolution at every
snapshot before reusing the cell address.

- The opening sample is the last publication on or before `FROM`. The reader
  adds all later publications through `TO`. Set the dates equal to inspect
  the state at the end of one day.
- If the series starts after `FROM`, the first publication in range opens the
  trace. A query before the first publication returns an error.
- `delta_m` is the current height minus the previous sampled height. It is
  `null` on the first row and whenever either height is missing. A missing
  height is `null`. The `change` field describes coverage or a numeric change.
- Plot spacing follows publication order. Long series use fewer labels.
  The JSON retains every sample and the complete source record. Repeated
  sources borrow one manifest entry in memory and appear in full at each
  use on disk.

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
cmp "$work/site/history.svg" cli/src/history/history.svg
```

Fresh runs create different snapshot IDs and reproduce the same SVG.

## Replay two real elevations

After the [Longyearbyen walkthrough](../longyearbyen/README.md), keep its
`$work` directory. The inputs identify survey years, so this example
assigns two **illustrative publication dates** to the snapshots. Neither
date is a claim about when the survey was flown or published. This
height-only repository has no source layer. The mapping from each survey
year to its snapshot stays in `snapshots.json`.

```sh
jq '{
  layer, vertical_reference,
  snapshots: [
    {published:"2026-12-01", event:"survey", snapshot:.["1990"]},
    {published:"2026-12-02", event:"survey", snapshot:.["2009"]}
  ]
}' "$work/result/snapshots.json" > "$work/publications.json"

cargo run --locked --example history -- read \
  "$work/result/icechunk" "$work/publications.json" \
  15.5112756265145 78.0579643114301 2026-12-01 2026-12-02 "$work/point"
jq '.samples[] | [.height_m, .source_key]' "$work/point/history.json"
```

This is the first cell centre in `samples.tsv`, easting 511810 m and
northing 8664890 m in EPSG:32633. The reference pair reads **644.870 m**
and **635.588 m**. Both source keys are null. Use the same first date
twice to retrieve just the earlier value. See the [data credit and
processing steps](../longyearbyen/README.md#data-credit). Interpreting
the difference requires independent alignment and uncertainty checks.
