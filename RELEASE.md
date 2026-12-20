# Preparing a Grid62 release

Run these checks from a clean checkout of the commit you intend to release.
Use the minimum compiler in `Cargo.toml` as well as stable Rust. The
[CI workflow](.github/workflows/ci.yml) checks both and builds the packaged
crate without publishing it.

## Check the release candidate

- Review changes to the public API, the storage specification and the
  minimum Rust version. Record incompatible changes in the release notes.
- Run `cargo run --locked --example seattle`. Check that a new snapshot
  shows the correction and the old snapshot still shows the original height.
- Import a real survey with documented provenance. Check a known cell, the
  CRS, the affine transform and no-data handling in an independent Zarr reader.
- Measure the time and number of changed chunks for a one-cell edit.
  Record the resolution, storage backend and build profile with the result.

## Check the archive

```sh
cargo package --locked --list
cargo package --locked
```

Review the file list for the sources, tests, example, specification,
README, license and notice. Keep local datasets and credentials out of the
archive. Cargo unpacks the archive and builds the library during verification.

In a fresh Rust project, depend on the unpacked directory under
`target/package/` and run the example against it. This catches mistakes that
a workspace build can hide.

## Publish manually

Confirm the name and version on crates.io, then run
`cargo publish --locked --dry-run`. After maintainer approval, publish the
reviewed commit with `cargo publish --locked`. Confirm the published version
and documentation, then tag the same commit and attach the release notes.
