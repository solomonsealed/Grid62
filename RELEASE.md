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
| [Survey corrections](examples/changes.rs) | `cargo run --locked --example changes` | Seven heights change, one cell gains coverage and one loses it. Net change over shared coverage is +1.0 m³. |
| Streaming import | `cargo test --locked --features geotiff --test geotiff` | Tiled and stripped inputs respect the decoded sample budget. A failed read in the second zone leaves the branch unchanged. |
| [XYZ tiles](examples/xyz.rs) | `cargo test --locked --test xyz` | Adjacent edges align, columns wrap at the date line and pinned native reads ignore stale overviews. |
| Real elevation | Follow the [Sierra Nevada walkthrough](examples/survey/README.md) and record the source checksum. | For the recorded input, the western control point rises from 2073.248 m to 2073.748 m after a synthetic edit. The eastern one stays at 2057.375 m. |
| Independent reader | `cargo test --locked --manifest-path interop/Cargo.toml --target-dir target` | A second Rust reader verifies CRS, transform and samples. The [sparse reader](interop/sparse.rs) checks key existence before range reads. Missing chunks yield fill and malformed chunks fail. |
| Update cost | `cargo run --locked --example measure` | One native chunk changes. Compare counts with the [reference run](examples/measure.md) and record the resolution, backend and build profile with the timing. |

The real-survey guide also records an independent GDAL check of exported
Zarr arrays. Repeat that check if the storage layout or georeferencing
changes. Keep the input TIFF to make the comparison reproducible.

For the separate [local CLI](cli/README.md), run
`cargo test --locked --manifest-path cli/Cargo.toml --target-dir target`
to compare exports across a seam and check failed imports. The optional
[Moto walkthrough](cloud/README.md#run-with-a-disposable-moto-s3-server)
checks historical reads against a disposable S3 server. Hosted S3 and R2
permissions and conditional writes need separate provider checks.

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
