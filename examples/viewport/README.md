# What does one map view cost?

A map shows 256 × 256 cells of a saved snapshot at 12°E, where zones 32 and 33
meet. This example counts the requests and bytes that such reads need, and the
memory of the program. It also changes one cell and refreshes the overviews.

Run it from the repository root. It builds a small synthetic survey in the
temporary folder and removes it at the end.

```sh
cargo run --release --locked --example viewport
```

For a larger view, add the number of cells per side, for example `-- 512`.
`grid62 compare` takes no more cells than that and reads them in tiles of 65,536.
Tiles that share a chunk request it again, unless Icechunk's chunk cache is on,
as it is when the CLI reads from S3.

## Reference run

| Step | Requests | Changed chunks | Downloaded | Uploaded | Peak memory | Time | Longest poll |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Edit | 13 | 1 | 635 kB | 672 kB | 21.7 MB | 34.7ms | 25.0ms |
| Refresh | 36 | 5 | 947 kB | 197 kB | 30.0 MB | 126.1ms | 11.5ms |
| Open | 9 | 0 | 71 kB | 0 kB | 14.6 MB | 4.0ms | 124.7µs |
| Window, first | 4 | 0 | 1935 kB | 0 kB | 24.4 MB | 10.9ms | 8.3ms |
| Window, repeated | 3 | 0 | 1935 kB | 0 kB | 24.4 MB | 11.1ms | 7.8ms |
| Mosaic, first | 6 | 0 | 1962 kB | 0 kB | 24.9 MB | 19.6ms | 8.3ms |
| Mosaic, repeated | 4 | 0 | 1962 kB | 0 kB | 24.9 MB | 18.5ms | 9.5ms |
| Overview, first | 6 | 0 | 328 kB | 0 kB | 22.6 MB | 11.7ms | 4.7ms |
| Overview, repeated | 4 | 0 | 328 kB | 0 kB | 22.6 MB | 11.8ms | 4.9ms |
| Comparison, first | 11 | 0 | 2597 kB | 0 kB | 31.5 MB | 36.2ms | 17.0ms |
| Comparison, repeated | 8 | 0 | 2597 kB | 0 kB | 31.5 MB | 32.0ms | 14.2ms |

This run used the code after Grid62 0.2.1, Icechunk 2.6.0 and Rust 1.100.1 with
the release profile, local files, Linux x86-64 and an AMD Ryzen 7 3700X. Other
programs kept about 11 of its 16 threads busy, so take the times as examples.

- **Edit** changes one native chunk, and **Refresh** one chunk in each of five
  overview levels.
- **Open** opens the repository, which loads the newest snapshot, and then the
  snapshot from before the edit. All reads use this older one.
- **Window** reads cells of zone 32, **Mosaic** the same area from both zones and
  **Overview** five times the width in 5 m cells. Each touches four chunks. One
  chunk of the window has no data and costs no request.
- **Comparison** samples the mosaic in the older and in the newest snapshot, like
  `grid62 compare` without its regions and files. It reads both at the same time,
  so a chunk that did not change between them is requested once.

Each read runs on a repository that was just opened (first) and again right after
(repeated). The example does this three times and reports the median times. The
edit and the refresh run once. A repeated read downloads its chunks again,
because Icechunk keeps none by default.

All other rows leave out the requests of **Open**. A program that starts with the
window sends 9 + 4 requests.

The example fails if a read returns different cells the next time, or if
requests or changed chunks differ from this table. CI runs it too.

## What is counted

- **Requests** are calls to Icechunk's storage. They include metadata and the
  search for two files that do not exist here, `config.yaml` and
  `refs/branch.main/ref.json`.
- **Downloaded** and **Uploaded** are the bytes of these calls. Only downloads of
  Icechunk's small `repo` file are missing, 3 kB for **Open**.
- **Changed chunks** differ between the snapshots before and after a save.
- **Peak memory** is the most resident memory of a process that runs only this
  step. It includes the program and opening the repository. It can differ by
  about 3 MB from run to run. Only Linux reports it.
- **Longest poll** is the longest time that the step ran without waiting.

Icechunk's `MeteringStorage` counts the requests and bytes. It sits in front of
the backend, so retries and HTTP headers do not show. Icechunk 2.5 gives the same
counts. The other columns do not depend on it.

Icechunk splits local files above 4 KiB into up to five requests. The example
turns this off, because S3 also gets one request for a file of up to 12 MiB.

The work inside Grid62 is [counted separately](../measure.md#count-work-inside-a-transaction).
Each of the three views loads four chunks. The edit loads and encodes one, and
the refresh loads 12 and encodes five.

```sh
cargo test --locked --lib viewport_operation_counts -- --ignored --nocapture
```

## Cancelled reads

Drop the future of a read to cancel it. This test delays every request and drops
a window and a mosaic of 40 chunks at each stage.

```sh
cargo test --locked --test latency cancelled
```

All tasks of the read end. None of its waiting requests reaches storage, and no
other request follows. The next read returns all cells. Two things can still go
on for a while.

- A read stops only where it waits. It decodes all arrived chunks in one go. This
  is the longest poll of **Window** and **Mosaic**. A mosaic also finds the source
  cells of up to 2²⁰ centres in one go before it requests their chunks. A plan
  projects all of its centres, up to 65,536. This is the longest poll of
  **Comparison**.
- When you open a snapshot, Icechunk loads it in a task of its own. For layers
  with names like `height` or `depth`, this task can also load the chunk index.
  It goes on after you cancel. The test turns this off with
  `max_total_refs: Some(0)` in Icechunk's `ManifestPreloadConfig`. You can do the
  same.
