# Which flight supplied this elevation?

A surveyor withdraws a flight after finding a processing error. Clearing its
footprint would erase earlier observations that are still usable. This example
restores those observations and keeps the original snapshots queryable.

```sh
cargo run --locked --example lineage
cargo test --locked --example lineage
```

The example builds a synthetic 80 × 50 m site across 12°E in memory. The west
flight covers 4 × 6 cells. The east flight covers 4 × 5 and takes priority
where both have a valid measurement. After all four edits, `winner_at` looks
up the same point at each snapshot using EPSG:32632 coordinates (833975, 75).

| Event | Active source keys | Winner | Acquired | Height |
| --- | --- | --- | --- | --- |
| First flight | 0 | west revision 1 | 2025-04-20 | 33 m |
| New flight | 0, 1 | east revision 1 | 2025-05-04 | 55 m |
| Reprocess east | 0, 2 | east revision 2 | 2025-05-04 | 51 m |
| Withdraw east | 0 | west revision 1 | 2025-04-20 | 33 m |

The 4 m correction comes from processing the same flight again. A difference
between snapshots alone cannot establish that the ground moved.

## How the edits work

1. Each [catalog](catalog.rs) record has a permanent byte key. The example
   prints the entire original byte sequence alongside its grid and metadata
   so even two revisions of the same flight have identifiable content.
2. [The planner](main.rs) rejects missing or truncated inputs, two active
   revisions of one flight and tied priorities on overlapping footprints.
   It rebuilds only footprints added or removed from the active set.
3. Each rebuilt window starts empty. Valid observations overlay it in
   increasing priority. A source byte of 255 leaves a lower-priority
   measurement visible. Zero is valid. If every source misses a cell,
   explicit NaNs clear both stored values. Simply skipping that cell in a
   patch would retain the withdrawn observation.
4. One `World::update` commits the float32 height and UInt8 source key
   together in both zones. Each lookup reads both layers at one immutable
   ID. The source key can change even when the height stays the same.

## Check the cost and correctness

The correction requests two source windows and the withdrawal requests one.
Both submit four patches in a single Grid62 update. These are logical calls
against in-memory data. There is no network traffic. Icechunk's transaction
diff gives the number of touched chunks across both layers. The two byte
counts sum the encoded chunk payloads still present at those touched keys,
excluding metadata, history, the catalog and verification reads.

The [tests](tests.rs) compare every cell of both layers in both zones at
every snapshot with a fresh import using `World::write_from`. They also fail
a source patch after staging a valid height edit and verify that the branch
tip stays put.

## Limits of the experiment

The two 10 m windows have matching nearest-centre assignments at this tiny
equatorial site. For a different area, reproject and sample each zone's
centres independently as the test does. The example has one writer and
keeps its active set in memory. The immutable catalog lives in the program,
with up to 255 usable revision keys. A persistent service would also need to
retain the originals, preserve the catalog keyed by revision and record the
active set for each snapshot, including completely obscured sources. Use
durable content identifiers and keep credentials out of the catalog.
