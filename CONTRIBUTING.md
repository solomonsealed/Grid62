# Contributing

Report problems and suggest features in the
[issues](https://github.com/solomonsealed/Grid62/issues).

Before you open a pull request, run these checks from the repository root.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
```

Include a regression test for changes to cell addresses or storage. Build the
API reference with `cargo doc --all-features --no-deps`. The command line tool
in `cli/` is a separate package, so add `--manifest-path cli/Cargo.toml` to
check it. CI also runs the tests below.

## Read a repository with another Zarr library

The interoperability test imports a 2 × 2 GeoTIFF at 12°E on the
equator. It uses [zarrs](https://docs.rs/zarrs/) to open Icechunk snapshots
before and after import, locate cells from the stored affine transform and
verify elevations and missing data in zones 32 and 33. Run it from the
repository root with `cargo test --locked --manifest-path interop/Cargo.toml --target-dir target`.
The reader dependencies stay outside the library and its normal test suite.

With `zarrs_icechunk` 0.5.1, a range request for an absent chunk can report
a missing-key error. For sparse subsets the [readback example](https://github.com/solomonsealed/Grid62/blob/main/interop/sparse.rs)
checks the key in the same immutable Icechunk snapshot before requesting
ranges. This adds an index lookup. Only an absent key becomes Zarr fill.
A malformed chunk still fails to decode. The test spans two chunks before
import, after writing measured zero and negative elevation, and after
clearing both cells. Whole-chunk reads also work without this adapter.

The [upstream range-read fix](https://github.com/zarrs/zarrs_icechunk/pull/18)
shipped in [0.7.1](https://github.com/zarrs/zarrs_icechunk/releases/tag/v0.7.1).
The [independent reader](https://github.com/solomonsealed/Grid62/blob/main/interop/direct/main.rs) uses the stock 0.8.0
adapter with Icechunk 2.5 on recent stable Rust. Its separate manifest
lets the rest of the project use Icechunk 2.6. To check the same four
snapshots through both readers, run these commands from the repository root.

```sh
(
  set -eu
  work=$(mktemp -d)
  export GRID62_INTEROP_DIR="$work/sparse"
  cargo +stable test --locked --manifest-path interop/Cargo.toml --target-dir target \
    subset_across_a_sparse_chunk_boundary
  cargo +stable run --locked --manifest-path interop/direct/Cargo.toml --target-dir target
)
```

The test requires a new output path and saves a repository plus
`snapshots.json`. The reader checks missing ranges, verifies the measured
values and NaN fill in the 2 × 2 subset, and requires a decode error for
the deliberately corrupt snapshot.

## Compare the Python reader with Grid62

This reads the same windows with Grid62 and with the
[Python example](docs/guide.md#read-from-python), in both hemispheres and at
the South Pole.

```sh
python3 -m venv my-python
my-python/bin/pip install -r interop/python/requirements.txt
work=$(mktemp -d)
cargo run --locked --manifest-path interop/Cargo.toml --target-dir target \
  --example python-fixture -- "$work/python"
my-python/bin/python interop/python/check.py "$work/python"
```
