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

## Compare one survey in Rust, Go and Python

The two surveys of the [terrain example](examples/terrain/README.md) cross 12°E,
where zones 32 and 33 overlap. This check saves them once and reads both snapshots
with Grid62, Go and Python. Each reader finds the centres of the same 20 × 32 grid
in EPSG:32632 and takes the native cell around each one from the primary zone. All
heights must be equal. Their differences and gaps must match the rasters of
`grid62 compare` and the [expected totals](RELEASE.md#reproduce-the-survey-reports).

It needs Go 1.26 and the Python environment from above.

```sh
work=$(mktemp -d)
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target
cargo run --locked --manifest-path interop/Cargo.toml --target-dir target \
  --example cross-zone-fixture -- "$work/survey"
my-python/bin/python interop/cross-zone/check.py "$work/survey" target/debug/grid62
```

Both zones store the same heights, so the two surveys cannot show which copy a
reader took. The fixture adds a control, a third snapshot that keeps the copy in
the other zone and clears the primary one. All its cells must stay missing, so
`grid62 compare` has to refuse it. After a first pass, the check imports other
heights over the same cells and reads the three snapshots again. A failure names
the snapshot, the row and column, and what each reader found.

The [Go reader](interop/cross-zone/main.go) shares no code with Grid62. It uses
icechunk-go, zarr-go and geodesy-go at the versions in `go.mod`. The Python reader
uses zarr-python and [PROJ](https://proj.org), but its Icechunk package contains
the same Rust code as Grid62.

## Open the survey in RustGIS

This optional check reads the same survey in [RustGIS](https://rustgis.app), a
desktop GIS, and leaves a map to [look at](RELEASE.md#reproduce-the-survey-reports).
It needs Go 1.26 and Python 3.12 or newer. It opens no window, and CI does not run it.

```sh
work=$(mktemp -d)
python3 -m venv my-rustgis
my-rustgis/bin/pip install --only-binary :all: rustgis==0.12.0
cargo build --locked --manifest-path cli/Cargo.toml --target-dir target
cargo run --locked --manifest-path interop/Cargo.toml --target-dir target \
  --example cross-zone-fixture -- "$work/survey"
my-rustgis/bin/python interop/cross-zone/rustgis_check.py "$work/survey" target/debug/grid62
```

The script serves the repository to this computer only, with the read-only server
of icechunk-go at the version in [go.mod](interop/cross-zone/go.mod). RustGIS reads
the site from `/zarr/{snapshot}/` in both zones. Its position, units and cells must
match in each snapshot of the fixture, and the differences must match `change.tif`,
`coverage.tif` and the totals in `volume.json`.

A saved map holds copies of the surveys, so it looks right whatever the repository
holds. After a later import, the script therefore reopens the map, makes sure that
RustGIS reads nothing while the server is stopped, and reads all snapshots again.
