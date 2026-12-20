# Preview Grid62 offline

From the repository root, give the Rust builder a local CLI executable and
a fresh output directory. The builder copies the page, survey illustrations
and license files. It runs the CLI once to create a synthetic QGIS project.
It refuses to reuse an existing directory.

```sh
work=$(mktemp -d)
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target --jobs 1
rustc --edition 2024 site/build.rs -o "$work/build-site"
"$work/build-site" target/debug/grid62 "$work/preview"
echo "$work/preview/index.html"
```

Open the generated `index.html` in a browser. No server, external fonts,
scripts or analytics are needed. The source HTML expects the generated
files alongside it. Links to GitHub need an internet connection.

## Check a preview

1. Select **Corrected** with the mouse or the arrow keys. The western
   height should increase by 0.500 m and the eastern one should stay put.
   The background is the original [USGS hillshade](../examples/survey/README.md)
   in both views. The readouts show the reference values from the Rust
   example. Marker positions use the two projected centres transformed to
   longitude and latitude, relative to the mosaic's geographic bounds.
2. Download the ZIP and extract it. Follow the [QGIS steps](../cli/demo/README.md)
   and verify the [survey totals](../examples/terrain/README.md). Each
   build gets new snapshot IDs. Keep the ZIP with its own checksums.
3. Open the [world map](../examples/zone_map/main.rs) at full size and
   inspect the labelled strips and caps.
4. Run `cargo run --locked --example measure` and compare the chunk counts
   with the [three reference runs](../examples/measure.md). Update the
   figures on the page if the example workload or codec changes.

The Rust CI workflow produces an offline preview artifact on pull requests.
For a static host, the complete generated directory is the site root.
Review the artifacts and links on the chosen commit before publication.
