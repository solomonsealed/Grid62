# Grid62 storage format, version 1

Grid62 stores a Zarr v3 hierarchy in an Icechunk repository. This draft
describes what the Rust implementation writes today. Each snapshot captures
the whole hierarchy.

## Cell addresses

The reference frame is WGS 84 (G2296), aligned with ITRF2020 at epoch 2020.0.
The caller supplies values in that frame. The grid performs no datum shifts.

| Storage group | Primary latitude | Projection | Easting range (m) | Northing range (m) |
| --- | --- | --- | --- | --- |
| `01` to `60` | −80° ≤ latitude < 84° | EPSG 32601 to 32660 | 100,000 to 900,000 | −9,000,000 to 9,400,000 |
| `upsn` | latitude ≥ 84° | EPSG 5041 | 0 to 4,000,000 | 0 to 4,000,000 |
| `upss` | latitude < −80° | EPSG 5042 | 0 to 4,000,000 | 0 to 4,000,000 |

Wrap longitude into [−180°, 180°). UTM strip numbers start at 1 and increase
every 6° from −180°. The Norway and Svalbard exceptions do not apply. South
of the equator, UTM northings are negative. Add 10,000,000 m when converting
to the corresponding southern EPSG 327xx coordinates.

Cell sizes are `10cm`, `50cm`, `1m`, `2m`, `5m`, `10m`, `20m`, `25m`, `50m`,
`100m`, `200m`, `500m` and `1km`. Given a cell size `s` in metres and the
zone's northwest corner `(west, north)`, the centre of cell `(row, col)` is
`(west + (col + 0.5) * s, north - (row + 0.5) * s)`. Indices start at zero.
The six affine coefficients describe the outer corner of each pixel.

A point on the edge between two cells belongs to the southern or eastern one.
Projections round, and two libraries can put the same point on different sides
of an edge. A position up to 1 µm north or west of an edge therefore counts as
on it. To find the cell of a point, such as an output centre of a mosaic:

1. Select the zone from the longitude and latitude, as the table says.
2. Project the point to `(x, y)` in the projection of that zone.
3. Take row `floor((north - y + 0.000001) / s)` and column
   `floor((x - west + 0.000001) / s)`.

Grid62 up to version 0.2.2 left out the 1 µm, so points on an edge could fall
on either side. Stored cells do not depend on this rule.

A geographic request selects the zone of its centre. It can extend 5 km
past a strip edge along a parallel, or 5 km across a polar boundary using
110,574 m per degree of latitude. Project each box edge in 128 equal steps,
pad the projected bounds by 2% of the longest step, and round outward to
cell edges. A request spanning more than this zone returns an error.
Explicit index windows check only the rectangular array extent.

## Layout

A one-metre elevation layer in zone 10 has the following keys.

```text
zarr.json                                  root with grid62:version and utm:grid
layers/elevation/zarr.json                 layer description in utm:layer
10/zarr.json                               zone with proj:code
10/elevation/zarr.json                     layer group
10/elevation/1m/zarr.json                  resolution group
10/elevation/1m/elevation/zarr.json        array and georeferencing
10/elevation/1m/elevation/c/4120/451       chunk row 4120, column 451
```

The root has `grid62:version` equal to 1. Its `utm:grid` attribute records
the grid version, resolutions, chunk size, overlap, frame and epoch.
The `layers` group holds one description per layer. A layer has a native
resolution and one variable with the same name as the layer. Creating it
adds array metadata for all 62 zones in one commit. Each array includes
`proj:code`, `spatial:transform`, a bounding box, shape, pixel registration
and units. The Rust reader checks the array metadata against the writer's
schema before interpreting the bytes.

## Cell values

Each layer uses the same storage type in all zones. The default is
`float32`. A layer's `utm:layer` variable and Zarr array must agree on
`data_type`. Integer arrays also record the fill code in `_FillValue`.

| Zarr data type | Bytes per cell | Valid data | Zarr fill value |
| --- | ---: | --- | --- |
| `float32` | 4 | Single-precision values other than NaN | `"NaN"` |
| `uint8` | 1 | 0 to 254 | 255 |
| `int16` | 2 | −32,767 to 32,767 | −32,768 |
| `uint16` | 2 | 0 to 65,534 | 65,535 |

The Rust API represents all cells as `f32`. Writing NaN stores the layer's
fill value. Writing an integer layer requires whole values in the listed
range or NaN. Invalid values abort the update without rounding or clipping.

Each chunk holds 1,000 × 1,000 little-endian values in row-major `[y, x]`
order. Edge chunks keep their full size and use the layer's fill value
outside the array. Zstandard compression uses level 5 with a checksum.
A missing chunk reads as all NaN. A malformed chunk is an error.

## Writes and reads

Each update uses one writable Icechunk session on `main`. A patch replaces
its entire rectangle. Later patches in the same operation take precedence.
The writer deletes chunks that become all NaN. Overlap cells in adjacent
zones have separate addresses. Explicit patches update only their own zone.

`World::write_from` samples one geographic source independently in each
affected zone. It tests the geographic bounds and the 5 km overlap at each
projected cell centre. The callback can skip a cell, replace its value or
clear it. An update covering more than 2²⁸ candidate cells across all zones
fails before sampling. All changes share one snapshot.

A chunk is written only if an edit changes one of its values. Any two NaNs
count as equal, positive and negative zero do not in float32. An update that
writes no chunk returns its base snapshot. Reads pin one snapshot for all
the chunks in the requested window.

A save may land on a newer snapshot than the one it started from if the
snapshots in between touched neither its chunks nor its metadata. In a local
folder, a writer holds an exclusive lock on the empty file `grid62.lock`, next
to Icechunk's files, while it commits. It locks with `flock` on Unix and
`LockFileEx` on Windows, and never deletes the file. Other writers should do
the same.

Each save stores a random string as the property `grid62_save_id` of its
snapshot. By it, a writer recognizes its own save if the answer to a request
got lost. Readers can ignore it.

## Computing an overview

The main sequence is 10 cm → 50 cm → 1 m → 5 m → 10 m → 50 m → 100 m →
500 m → 1 km. Other native sizes join at an integer multiple. The 2 m
level feeds 10 m, 20 m feeds 100 m, 25 m feeds 50 m, and 200 m feeds 1 km.

`Window::overview` reduces aligned 2 × 2 or 5 × 5 blocks in memory. At least
2 or 13 valid values respectively are required. Mean ignores NaN and uses
a double-precision accumulator. Mode ignores NaN and resolves ties by the
first value to reach the highest count in north-first row order. The result
covers exactly the original footprint.

Each stored overview uses the same zone, layer, level and variable path
structure as the native array. For example, the 50 m overview of a one-metre
elevation layer in zone 10 lives at `10/elevation/50m/elevation`. All
overviews use float32, including fractional means of integer data.

`World::rebuild_overviews` records the input snapshot ID in `source` and the
actual reduction (`mean` or `mode`) in `reduction` under the level group's
`grid62:overview` attribute. This records the method used at every step,
independently of the native variable's default aggregate. The first step
reads the occupied native chunks. Each subsequent step reduces the preceding
level. A rebuild replaces each occupied output chunk once and removes any
obsolete ones. All derived levels share one commit. Native writes leave
these levels and their source IDs unchanged.

A build records the same source and reduction in all 62 zones. A mosaic of
an overview uses the primary zone of each output centre, as for native
cells, and rejects sampled zones whose records differ.

## Refreshing stored overviews

`World::refresh_overviews` reads the source snapshot recorded by the last
build. It locates that build in the current history and asks Icechunk for
changes since the source, leaving out the build itself. A change in another
layer alone causes no write. When this layer changes, all its derived levels
record the same input snapshot in one new commit, including levels in zones
with unchanged data.

Both supported reduction factors divide the 1,000-cell chunk side. Each
changed child therefore supplies one disjoint rectangle within a single
parent chunk. Refresh replaces those rectangles, preserving unchanged
siblings. Deleting a child propagates fill through the same rectangles.
An empty parent is removed. The next level uses the updated parent chunks.

The first refresh performs a full rebuild. A different reduction, an
unrecognized build commit, pruned history or changes to derived chunks
also trigger a rebuild. Incompatible array or overview metadata still
raises an error. Refresh and full rebuild use the same storage format.

## Checking stored overviews

Native writes leave stored overviews unchanged, so a snapshot can hold
overviews that show old values. Its ID always differs from `source`, because
a build is saved as a snapshot of its own. Only the history of the snapshot
shows whether its overviews are still up to date. Any reader can check this
without writing.

1. Take `source` from the `grid62:overview` attribute. A build writes the same
   record to all levels and zones of a layer. Different or malformed records are
   an error. Missing ones are not, because the history shows a removal.
2. Follow the history from the snapshot being read back to `source`.
3. Find the build there. It is the newest snapshot with the message
   `Rebuild LAYER overviews from SOURCE`. It changes nothing but overviews.
4. Collect the changes of all other snapshots after `source`, up to and
   including the one being read. Some can come before the build, because other
   programs can save while it runs.

| Overviews | What the history shows |
| --- | --- |
| Unknown | `source` or the build is missing, or snapshots after `source` were removed. Or the collected changes move any group or array, add, update or delete one of this layer, or touch any chunk of this layer that is not native. |
| Stale | Otherwise, the changes write or delete a native chunk of this layer in any zone |
| Fresh | None of the above |

The groups and arrays of a layer are `layers/LAYER`, `ZONE/LAYER` and
everything under them, even if another program stored it. Apart from moves,
changes elsewhere do not count. A written chunk counts even if a later edit
restored its values.

Icechunk's `diff` lists the changes between two snapshots. Ask for those from
`source` to the parent of the build and from the build to the snapshot being
read. Groups and arrays that were added and removed again in between are not
listed and do not count. The changes of removed snapshots can be missing too.
Icechunk's `repo` file names them as `pruned_ancestor_tx_logs` of the next
snapshot that remains.

`View::overview_status` follows these steps, and `World::refresh_overviews` reads
the history in the same way. With the same reduction, a refresh writes nothing if
the overviews are fresh, updates the changed chunks if they are stale and
rebuilds all levels if it cannot tell.
