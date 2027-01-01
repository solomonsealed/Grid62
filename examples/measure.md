# What does a one-cell edit cost?

Run this small synthetic example from the repository root. Each invocation
starts with a fresh in-memory Icechunk repository and a single writer.

```sh
cargo run --locked --example measure
```

For optimized timings, add `--release`. For a local comparison, use the same
profile, compiler, machine and backend for both runs. No timings gate CI.

## Reference runs

Three independent runs on an AMD Ryzen 7 3700X, Linux x86-64, Rust 1.93.1,
Icechunk 2.2.2. The unoptimized example used cached debug dependencies,
a single-thread Tokio runtime and reduced process priority. Run the example
three times to repeat the comparison. The table reports medians. Chunk and
byte counts agreed across all three runs.

| Operation | Median elapsed | Chunk keys written | Encoded bytes |
| --- | ---: | ---: | ---: |
| Import inside zone 31 | 68.64 ms | 1 | 1,562 |
| Import across zones 32 and 33 | 131.78 ms | 2 | 4,237 |
| Aligned read, first / repeat | 5.55 / 5.40 ms | 0 | 0 |
| Mosaic, first / repeat | 11.13 / 12.89 ms | 0 | 0 |
| Build mean overviews | 1.59 s | 6 | 4,779 |
| Edit one cell in zone 31 | 99.62 ms | 1 | 1,567 |
| Refresh after the edit | 546.72 ms | 2 | 1,658 |
| Full rebuild on the same native data | 1.45 s | 6 | 4,778 |

**The edit touched one native chunk.** Refresh wrote the affected 500 m
and 1 km chunks in zone 31. The forced rebuild then wrote both levels for
all three zones. The example compares the encoded payloads for all six
keys byte for byte, including the four that refresh left alone. It also
checks the source snapshot recorded by each operation.

The refresh times were 512.64, 561.95 and 546.72 ms. Full rebuilds took
1.65, 1.45 and 1.39 s respectively. Operations always run in this order.
The rebuild reads the snapshot just committed by refresh and can benefit
from warm caches. Timings include Grid62 calls through commit or read
completion. They exclude compilation, setup, measuring the transaction
log and validating the outputs. Use the write counts as the reproducible
comparison. The timings are local observations on a tiny in-memory grid.


Chunk counts come from Icechunk's transaction log between adjacent snapshots.
Bytes sum the compressed payload lengths of those keys in the new snapshot.
They exclude metadata, manifests, transaction logs and reads. A full rebuild
counts every chunk it stores, even with equal values. These figures describe
the sample's compression and give no estimate of cloud traffic or latency.

## Workload

- The float32 layer has 100 m cells. Each 1,000 × 1,000 chunk occupies
  4,000,000 bytes before compression. The synthetic heights form a rounded
  slope surrounded by missing cells.
- Both inputs span 0.12° × 0.06° at 60°N. The first is centred at 3.5°E.
  The second is centred on 12°E and fits inside both zones' 5 km overlap.
  Grid62 sampled 4,461 and 8,952 cell centres respectively, leaving three
  occupied native chunks.
- Both reads return 32 × 32 cells (4,096 bytes) from the same pinned
  snapshot. The first pass follows import and the second repeats the same
  queries. This in-memory run does not simulate a cold disk cache.
- The example adds 100 m to one height. It reads both versions and checks
  that the edited 1 km block's mean increased by 1 m, with the correct
  source snapshot at each step.

For the untimed boundary checks, run
`cargo test --locked --test write_from --test mosaic`. The round trip
covers 12°E, the equator at the date line, and both UTM/UPS transitions.

## Count work inside a transaction

One committed chunk key can hide many rewrites. Run the operation counters
in the library test binary, which includes a small deletion check and an
opt-in workload.

```sh
cargo test --locked --lib measure:: -- --include-ignored --nocapture --test-threads=1
```

Only unit test builds contain counters. Each row counts the work done by
one future on the current Tokio task. Setup, validation reads after the
operation, snapshot diffs and separately spawned tasks are outside its
scope. For a successful operation the columns mean the following.

- **Loads** count Grid62 chunk gets, including misses. **Decodes** and
  **encodes** count Zstd decompression and compression calls. A missing
  chunk needs no decode. An all-fill chunk can be deleted without encoding.
- **Deletes** count explicit chunk removals, including obsolete overviews.
- **Metadata reads** count Zarr documents fetched for validation, including
  the root, layers, arrays and overview provenance. **Metadata writes**
  count group and array sets. These exclude existence probes and listings.
- **Projections** count the points that a mosaic or a GeoTIFF import projects. Most
  centres need none.
- **Keys** count distinct chunk coordinates in Icechunk's diff from the
  previous head. A read or unchanged snapshot contributes zero.

The counts describe library operations. Icechunk caching, manifests and
storage layout determine physical requests, which the
[map view example](viewport/README.md) counts. Use elapsed time for local
comparisons only. No timing threshold is asserted.

### Baseline before chunk reuse

These counts agreed across three runs on commit `38363d8` with the test
instrumentation added. Each process used Rust 1.93.1, unoptimized code,
Icechunk 2.2.2 in memory, one test thread and a new repository. Operations
run in the listed order and can reuse warm Icechunk state. The maximum
resident set was 41,364–41,692 KiB for the whole test process on Linux
(GNU `time -f %M` on the built test binary, excluding compilation).

| Operation | Loads | Decodes | Encodes | Deletes | Metadata reads | Metadata writes | Keys |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Store zero in a missing chunk | 1 | 0 | 1 | 0 | 3 | 0 | 1 |
| Clear its last value | 1 | 1 | 0 | 1 | 3 | 0 | 1 |
| Change a populated survey | 2 | 2 | 1 | 0 | 3 | 0 | 1 |
| Repeat the same survey | 1 | 1 | 0 | 0 | 3 | 0 | 0 |
| Eight adjacent patches | 8 | 8 | 8 | 0 | 17 | 0 | 1 |
| Eight alternating patches | 8 | 8 | 8 | 0 | 17 | 0 | 2 |
| Dense 512 × 512 mosaic | 4 | 4 | 0 | 0 | 3 | 0 | 0 |
| Rotated 512 × 512 mosaic | 4 | 4 | 0 | 0 | 3 | 0 | 0 |
| Empty XYZ tile at zoom 0 | 1,156 | 0 | 0 | 0 | 125 | 0 | 0 |
| Mosaic across the date line | 4 | 4 | 0 | 0 | 5 | 0 | 0 |
| Refresh one 1 km overview | 2 | 2 | 1 | 0 | 189 | 62 | 1 |

The first two rows use a separate repository. The survey covers
`[9.001, 0.001, 9.002, 0.002]` on a 1 m float32 layer. Eight one-cell
patches touch either one populated chunk or alternate between two. The
dense and rotated grids sample the same ramp in zone 32. The empty
global tile and 1 × 1,024 date-line strip use a 1 km layer. The refresh
changes one of four 500 m values and checks both the new mean and the
source snapshot. See [the workload](../src/measure.rs) for exact inputs.

### Several patches in one chunk

An update sorts its patches by chunk. It loads each chunk once, applies all
patches that touch it in their order, and saves it once. Patches of different
chunks do not affect each other, so the cells are the same as after one patch
at a time. Separate calls to `World::stage` load and save on their own.

| Eight one-cell patches | Loads | Decodes | Encodes | Metadata reads | Keys |
| --- | ---: | ---: | ---: | ---: | ---: |
| One populated chunk, before grouping | 8 | 8 | 8 | 17 | 1 |
| One populated chunk | 1 | 1 | 1 | 3 | 1 |
| Alternating between two populated chunks, only neighbours grouped | 8 | 8 | 8 | 17 | 2 |
| Alternating between two populated chunks | 2 | 2 | 2 | 3 | 2 |

The three metadata reads cover the root, layer and array.

### Equal values

A chunk in which no patch changes a value is loaded, but not saved. It leaves no
key in the history. An update that changes no chunk returns the current snapshot.

| Store zero over a stored zero | Loads | Decodes | Encodes | Keys |
| --- | ---: | ---: | ---: | ---: |
| Always writing the chunk | 1 | 1 | 1 | 1 |
| Comparing values first | 1 | 1 | 0 | 0 |

A full overview rebuild still stores every occupied chunk.

### Overlapped chunk requests

Operation counts leave out waiting. Window reads, mosaics and tiles keep up
to 16 chunk requests in flight and decode one chunk at a time. Reading 16
chunks waits for storage as often as reading one. A 17th chunk adds one
round of requests and a 40-chunk read adds two.

Edits and imports load up to 16 chunks at a time as well, and save up to 8.
These are the rounds of a whole call with its commit.

| Changed chunks | None stored before | All stored before |
| ---: | ---: | ---: |
| 1 to 8 | 10 | 12 |
| 9 | 11 | 13 |
| 32 | 13 | 15 |

Builds of overviews do the same for each level. Here they build both levels of
a layer with 100 m cells. The refresh follows a change in all native chunks.

| Native chunks | First build | Refresh | Rebuild |
| ---: | ---: | ---: | ---: |
| 1 to 8 | 15 | 19 | 14 |
| 40 | 17 | 21 | 16 |

```sh
cargo test --locked --test latency
```

This test adds a delay to every storage request and runs on a paused clock,
so it counts rounds of requests and does not depend on the machine.

### Low zoom tiles

At low zoom, the pixels of one tile spread over many native chunks.
`XyzTile::overview_level` picks the coarsest overview whose cells are no
larger than a pixel. These are the loads for the tiles around 47.6713°N,
122.3073°W on a one-metre layer.

| Zoom | Pixel on the ground | Native loads | Overview | Overview loads |
| ---: | ---: | ---: | ---: | ---: |
| 8 | 413 m | 11,305 | 100 m | 4 |
| 10 | 103 m | 740 | 100 m | 1 |
| 12 | 26 m | 49 | 10 m | 4 |

Loads include misses, so the test can use an empty layer. With full
coverage, each load is one stored chunk.
