# Preparing a Grid62 release

Use a clean checkout of the exact commit under review. Record the commit
ID in [the release issue](https://github.com/solomonsealed/Grid62/issues/6).
The [CI workflow](.github/workflows/ci.yml) checks stable Rust and the
minimum compiler in `Cargo.toml`. All publication steps are manual.

## Check the release candidate

Review the public API and the [storage specification](SPEC.md). Update
the [release notes](CHANGELOG.md) to match the selected commit, including
any changes in features, compatibility, reader limits or the minimum Rust
version. Check the examples again after the final merges.

| Check | How to reproduce it | Expected result |
| --- | --- | --- |
| Historical reads | `cargo run --locked --example seattle` | The original cell stays at 42 m and the new snapshot reads 42.5 m. |
| Real elevation | Follow the [Sierra Nevada walkthrough](examples/survey/README.md) and record the source checksum. | For the recorded input, the western control point rises from 2073.248 m to 2073.748 m after a synthetic edit. The eastern one stays at 2057.375 m. |
| Independent reader | `cargo test --locked --manifest-path interop/Cargo.toml --target-dir target` | A second Rust implementation reads the affine transform, CRS, grid values and fill from pinned Icechunk snapshots. Check [sparse range-read limitations](https://github.com/solomonsealed/Grid62/issues/26). |
| Update cost | `cargo run --locked --example measure` | One native chunk changes. Compare counts with the [reference run](examples/measure.md) and record the resolution, backend and build profile with the timing. |

The real-survey guide also records an independent GDAL check of exported
Zarr arrays. Repeat that check if the storage layout or georeferencing
changes. Keep the input TIFF to make the comparison reproducible.

## Check the archive

```sh
cargo package --locked --list
cargo package --locked
```

Review the file list for the sources, tests, examples, specification,
README, release notes, license and notice. Keep local datasets and
credentials out of the archive. Cargo unpacks the archive and builds
the library during verification.

The package job then creates an independent Rust project in a temporary
directory. It copies the packaged Seattle example, depends on the
unpacked library under `target/package/` and runs offline with the
minimum compiler. This checks that a consumer can reproduce the snapshot
example without relying on files in the checkout.

## Publish manually

Confirm the name and version on [crates.io](https://crates.io/crates/grid62)
at release time, then run `cargo publish --locked --dry-run`. After
maintainer approval, publish the reviewed commit with
`cargo publish --locked`. Confirm the published version and documentation,
then tag the same commit and attach the release notes.
