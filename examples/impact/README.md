# Which XYZ tiles need republishing?

A publisher has a set of tiles from an earlier survey. After a correction,
Grid62 can list the native chunks touched since that snapshot. This example
uses that list to avoid rendering unrelated tiles, then compares rendered
bytes to avoid publishing identical images.

Run from the repository root. The example creates an in-memory Icechunk
repository, renders synthetic data locally and writes one JSON report.

```sh
cargo run --locked --example impact > impact.json
cargo test --locked --example impact
```

## Reading the result

Seven distinct tiles are requested. Five need a render and three change.
The report includes the two snapshot IDs, layer, native resolution, renderer
version and each product's XYZ address, EPSG:3857 bounds in metres, sampling
radius, decision and reason. All addresses below share zoom 10 and row 511.

| Product and column | Decision | Explanation |
| --- | --- | --- |
| Height 1023 | Publish | One zone 60 cell west of the date line rises from 10 to 100 m. |
| Height 0 | Skip | Its centres sample zone 1. The edit stays in zone 60. |
| Relief 0 | Publish | The westernmost column needs the neighbour across the date line. |
| Height 512 | Publish | Deleting a site just east of Greenwich makes it transparent. |
| Height 511 | Keep | The deletion also touches a zone 30 overlap copy. The tile's pixels stay identical. |
| Height 768 | Keep | Raising a cell from 10 to 12 m and back touches a chunk without changing the tile. |
| Height 256 | Skip | Its footprint misses every touched chunk. |

“Keep” counts as a false positive at the candidate stage. The two skipped
tiles use cached bytes directly. The example renders the entire set again
at the target snapshot and checks every byte against the cache plus the
three replacements. A missed change fails the run.

## Applying this to a tile collection

1. Save the original product definitions, snapshot ID, renderer version and
   RGBA bytes when publishing. [The manifest](product.rs) deduplicates by
   style and canonical XYZ address. This fixture has one layer. Include the
   layer in the key when serving more than one.
2. Ask `World::changed_windows` for native changes between those pinned
   snapshots. Compute a footprint for each output **including** any border
   samples. Split at the primary UTM meridians, including ±180°, and use
   `Window::at_level` on each piece. Compare half-open row and column ranges
   in the same zone and level.
3. Render candidates at the target snapshot and compare their bytes with
   the cached images. For a large catalogue, store a spatial index of the
   footprints alongside the manifest. This small example checks each pair.

Both styles request nearest native samples via `World::mosaic_on_at`.
Height takes one sample per pixel. Relief reads 258 × 258 samples for a
256 × 256 output and uses the local maximum minus minimum in a 3 × 3
neighbourhood. Missing centres are transparent, missing neighbours are
ignored and greyscale saturates at 255 m.

The fixture deliberately leaves stale overviews. Both styles bypass them.
An overview-based renderer would need to verify the overview's source
snapshot and track its reduction footprint before reusing outputs. Change
the renderer version when changing a palette, kernel, source or sampling
rule. A version change, missing cached product or unavailable history
triggers a full render. A footprint outside the UTM index (e.g. a polar
tile) is always rendered. A failed target read stops the run.

## Measurements

Both passes use the same executable, profile, renderer and in-memory
repository. The selective timer includes history discovery, planning,
rendering and comparison. The full timer covers a fresh render of every
tile. Initial cache construction and the final verification are outside
both timers. The full pass runs second and can benefit from warmed caches.

`logical_read_bytes` counts the actual float32 samples returned by
`mosaic_on_at`, including gaps and border pixels. Compressed storage traffic,
metadata, cache reads and output writes are outside this count. Timings
vary by run and are never used as test thresholds.
