# Preparing a Grid62 release

Use a clean checkout of the exact commit under review. Record the commit
ID in [the release issue](https://github.com/solomonsealed/Grid62/issues/6).
The [CI workflow](.github/workflows/ci.yml) checks stable Rust and the
minimum compiler in `Cargo.toml`. All publication steps are manual.

## Inspect the candidate from CI

Choose a successful [Rust run on main](https://github.com/solomonsealed/Grid62/actions/workflows/ci.yml?query=branch%3Amain)
and confirm its full commit ID. Each pull request gets the same checks on
GitHub's proposed merge commit. The outputs are retained for 14 days.

| Download | What to check |
| --- | --- |
| `grid62-crate` | The library archive that passed the minimum compiler and external consumer checks, its file list and SHA-256 checksums. |
| `grid62-site` | Extract the full directory and open `index.html`. Try the two snapshot readings and the QGIS download. See the [preview checks](site/README.md). |

After extracting `grid62-crate`, compare its checksums with the package
job summary. On Linux, run the following from the extracted directory.
On macOS use `shasum -a 256 -c SHA256SUMS` for the first command.

```sh
sha256sum -c SHA256SUMS
tar -tzf grid62-*.crate | diff - FILES.txt
tar -xzOf grid62-*.crate "$(grep '/.cargo_vcs_info.json$' FILES.txt)"
```

Confirm that the embedded commit matches the run. Files in a pull request
artifact can change before merge. Use the final commit on `main` for
the release review.

## Try the CLI artifacts

Open [CLI artifacts](https://github.com/solomonsealed/Grid62/actions/workflows/cli-artifacts.yml)
and select a successful run for the commit under review. Download and
extract one artifact. These are unsigned test builds retained for 14 days.

| Platform | Artifact | Verify in the extracted directory |
| --- | --- | --- |
| Linux x86-64 (GNU) | `grid62-x86_64-unknown-linux-gnu` | `sha256sum -c SHA256SUMS` |
| macOS Apple silicon | `grid62-aarch64-apple-darwin` | `shasum -a 256 -c SHA256SUMS` |
| Windows x86-64 | `grid62-x86_64-pc-windows-msvc` | `sha256sum -c SHA256SUMS` in Git Bash |

Check the commit in `BUILD.txt` and compare the checksums with the job
summary. The manifest covers the executable, `Grid62.zip`, `LICENSE`,
`NOTICE` and `BUILD.txt`. On Linux and macOS, run `chmod +x grid62`
after verification. Try `./grid62 --help` or `.\grid62.exe --help` in
PowerShell. You can also [build from source](cli/README.md).

To inspect the demo without running the binary, extract the entire
`Grid62.zip` and open `Grid62/Grid62.qgs` in QGIS or `Grid62/change.svg`
in a browser. Each runner creates its own synthetic survey pair with
`demo-bundle`. Snapshot IDs and ZIP checksums vary between runs.
Use the [map and totals](cli/demo/README.md) to check the results.

Run `gh workflow run cli-artifacts.yml --ref main` to start a new
[candidate build](.github/workflows/cli-artifacts.yml). Check that this
run and the Rust run used the same commit before pairing their artifacts.

## Check the release candidate

Review the public API and the [storage specification](SPEC.md). Update
the [release notes](CHANGELOG.md) to match the selected commit, including
any changes in features, compatibility, reader limits or the minimum Rust
version. Check the examples again after the final merges.

| Check | How to reproduce it | Expected result |
| --- | --- | --- |
| Historical reads | `cargo run --locked --example seattle` | The original cell stays at 42 m and the new snapshot reads 42.5 m. |
| [Survey corrections](examples/changes.rs) | `cargo run --locked --example changes` | Seven heights change, one cell gains coverage and one loses it. Net change over shared coverage is +1.0 m³. |
| GeoTIFF import | `cargo test --locked --features geotiff --test geotiff --example terrain` | Tiles and strips respect the cache budget. UTM tests cover both hemispheres and all 640 terrain cells, including gaps. A failed read in the second zone leaves the branch unchanged. |
| [XYZ tiles](examples/xyz.rs) | `cargo test --locked --test xyz` | Adjacent edges align, columns wrap at the date line and pinned native reads ignore stale overviews. |
| [Source history](examples/lineage/README.md) | `cargo test --locked --example lineage` | Both zones match fresh imports at all four snapshots. Withdrawing the second flight restores the original 33 m reading and source. |
| [Publication dates](examples/history/README.md) | `cargo test --locked --example history` | The May 20 query selects the May 18 correction to 3.00 m. The full chart preserves the gap and measured zero. |
| [Selective tile updates](examples/impact/README.md) | `cargo test --locked --example impact` | Five of seven products need rendering and three change. The updated cache matches a full render byte for byte. |
| Real elevation | Follow the [Sierra Nevada walkthrough](examples/survey/README.md) and record the source checksum. | For the recorded input, the western control point rises from 2073.248 m to 2073.748 m after a synthetic edit. The eastern one stays at 2057.375 m. |
| Independent reader | `cargo test --locked --manifest-path interop/Cargo.toml --target-dir target` | A second Rust reader verifies CRS, transform and samples. The [sparse reader](interop/sparse.rs) checks key existence before range reads. Missing chunks yield fill and malformed chunks fail. |
| Update cost | `cargo run --locked --example measure` | One native chunk changes. Compare counts with the [reference run](examples/measure.md) and record the resolution, backend and build profile with the timing. |
| Map view cost | `cargo run --release --locked --example viewport` | Requests and changed chunks match the [reference run](examples/viewport/README.md), and the edit changes one native chunk. Compare the peak memory and record the printed versions and the machine. |

The Sierra Nevada guide records an independent GDAL check of exported
Zarr arrays. Repeat it if the storage layout or georeferencing changes.
Keep the input TIFF to make the comparison reproducible.

For sparse arrays, the
[two-reader check](CONTRIBUTING.md#read-a-repository-with-another-zarr-library)
opens the empty, imported, cleared and corrupt snapshots with both the 0.5.1
adapter plus a key check and the stock `zarrs_icechunk` 0.8.0 adapter.

For the separate [local CLI](cli/README.md), run
`cargo test --locked --manifest-path cli/Cargo.toml --target-dir target`
to check failed imports, patch and replacement semantics, reversed surveys
and byte-identical reports after a later edit. The optional
[Moto walkthrough](cloud/README.md#run-with-a-disposable-moto-s3-server)
checks historical reads against a disposable S3 server. Hosted S3 and R2
permissions and conditional writes need separate provider checks.

## Reproduce the survey reports

The [synthetic comparison](cli/README.md#compare-two-surveys) includes
a GDAL check of the raw and filtered totals. Expect 591 measured cells
and 49 gaps. Raw fill is 11,300 m³ and cut is 6,300 m³. The net is
+5,000 m³ before filtering and +4,600 m³ for changes strictly greater
than 0.5 m in magnitude. Each selected cell contributes its full difference.

[Read the same survey with Go and Python](CONTRIBUTING.md#compare-one-survey-in-rust-go-and-python).
Both passes must report 640 equal cells. The check recomputes these totals and
includes a control whose heights are missing in the primary zone only.

[Open the survey in RustGIS](CONTRIBUTING.md#open-the-survey-in-rustgis) and record
two results.

- **Samples:** the script prints `RustGIS 0.12.0 and Grid62 read the same 640 cells`.
- **By eye:** look at `change.png` and `coverage.png`, or open `map.rgis` in RustGIS
  and show one raster at a time. In `change`, the raised pad crosses the line at 12°E
  and its stepped outline matches the
  [map of the terrain example](examples/terrain/README.md). Unchanged ground is dark
  blue and the three gaps are blank. In `coverage`, the gap in the northwest is yellow
  for lost, the one in the southeast purple for new and the one in the northeast grey
  for missing in both.

Repeat the comparison [with site boundaries](cli/SITES.md). Expect 137
centres and +8,600 m³ on the pad. The two corners have 18 measured cells
and 32 excluded cells. A zero net there applies only to the measured area.

Run the [smaller flight check](cli/FOOTPRINTS.md) with the candidate CLI.
The later flight observed only 400 m² of an 800 m² site. The masked report
must show 400 m² of lost coverage. Both calculations give +400 m³, so
checking volume alone misses a coverage regression. Replay the saved
footprint and compare the two report directories.

For a real pair, the [Longyearbyen walkthrough](examples/longyearbyen/README.md)
checks 8,100 height pairs and their signed differences against GDAL to
0.0001 m. Keep the input checksums and processing steps with the result.
The tolerance checks numerical agreement. Vertical alignment and survey
accuracy need independent verification.

## Check the archive

```sh
cargo package --locked --list
cargo package --locked
```

Review the file list for the sources, tests, single-file examples,
specification, README, guide, release notes, license and notice. The CLI,
cloud and interoperability packages and the larger demonstrations stay in
the repository. Cargo warns about each demonstration that it leaves out. Keep local datasets
and credentials out of the archive. Cargo unpacks the archive and builds
the library during verification.

The package job runs the `seattle`, `session`, `changes` and `xyz` examples
from the unpacked archive. It then creates an independent Rust project in a temporary
directory. It copies the packaged Seattle example, depends on the
unpacked library under `target/package/` and runs offline with the
minimum compiler. This checks that a consumer can reproduce the snapshot
example without relying on files in the checkout.

## Publish manually

From the repository root, check that the library version matches the
release notes. Verify the package on the same commit.

```sh
cargo metadata --locked --no-deps --format-version 1 |
  jq -er '.packages[] | select(.name == "grid62") | .version'
cargo publish --dry-run --locked
```

The Linux CLI artifact job runs this dry run for the root library in
`solomonsealed/Grid62` without a registry token. A dry run cannot reserve
a name or confirm publication rights. At release time, check
[crates.io](https://crates.io/crates/grid62) for name availability or
ownership and ensure the version is unused. Stop if either check fails.

After maintainer approval, publish the reviewed library with
`cargo publish --locked`. Confirm the published version and documentation,
then tag the same commit and attach the release notes. The CLI stays
outside the crate.
