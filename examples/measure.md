# What does a one-cell edit cost?

Run this small synthetic example from the repository root. Each invocation
starts with a fresh in-memory Icechunk repository and a single writer.

```sh
cargo run --locked --example measure
```

For optimized timings, add `--release`. For a local comparison, use the same
profile, compiler, machine and backend for both runs. No timings gate CI.

## Reference run

One unoptimized run on an AMD Ryzen 7 3700X, Linux x86-64, Rust 1.93.1,
Icechunk 2.2.2, with a single-thread Tokio runtime and reduced process
priority. Timings include Grid62 calls through commit or read completion.
They exclude compilation, repository initialization, layer creation,
snapshot comparisons and validation.

| Operation | Elapsed | Chunk keys written | Encoded bytes |
| --- | ---: | ---: | ---: |
| Import inside zone 31 | 84.51 ms | 1 | 1,562 |
| Import across zones 32 and 33 | 109.13 ms | 2 | 4,237 |
| Aligned read, first / repeat | 4.59 / 4.93 ms | 0 | 0 |
| Mosaic, first / repeat | 10.99 / 10.77 ms | 0 | 0 |
| Build mean overviews | 1.40 s | 6 | 4,779 |
| Edit one cell in zone 31 | 81.63 ms | 1 | 1,567 |
| Rebuild after the edit | 1.23 s | 6 | 4,778 |

**The edit touched one native chunk.** The full rebuild then wrote a 500 m
chunk and a 1 km chunk for each of the three zones, even though only
zone 31 changed.

Chunk counts come from Icechunk's transaction log between adjacent snapshots.
Bytes sum the compressed payload lengths of those keys in the new snapshot.
They exclude metadata, manifests, transaction logs and reads. An equal-value
rewrite still counts if Icechunk records the key. These figures describe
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
