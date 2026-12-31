//! Count rounds of storage requests with simulated latency and a paused clock.

use std::{iter, num::NonZeroU64, pin::pin, slice, sync::Arc, time::Duration};

use grid62::{
    DataType, Error, Level, MosaicGrid, OverviewStatus::Fresh, Patch, Reduction::Mean, SnapshotId,
    Window, World, Zone,
};
use icechunk::{
    Repository, RepositoryConfig, Storage, Store,
    config::{ManifestConfig, ManifestPreloadConfig},
    format::format_constants::SpecVersionBin,
    new_in_memory_storage,
    storage::{ConcurrencySettings, Settings, latency::LatencyStorage, metering::MeteringStorage},
};
use tokio::{
    runtime::Handle,
    sync::RwLock,
    task::yield_now,
    time::{Instant, sleep, timeout},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Backend = Arc<dyn Storage + Send + Sync>;

const LAYER: &str = "cover";
const ROW: usize = 4_000_000;
const COL: usize = 300_000;
const ROUND: Duration = Duration::from_secs(1);

fn code(chunk: usize) -> f32 {
    chunk as f32 + 1.
}

async fn create(format: SpecVersionBin) -> Result<(Backend, World)> {
    let backend = new_in_memory_storage().await?;
    // These payloads are small enough to live inside a manifest by default.
    // Keep them as separate objects so that reading one costs a request. Load
    // nothing ahead, since a task of Icechunk's own would do that.
    let preload = ManifestPreloadConfig {
        max_total_refs: Some(0),
        ..Default::default()
    };
    // Load each object with one request, as on S3.
    let concurrency = ConcurrencySettings {
        ideal_concurrent_request_size: NonZeroU64::new(12 << 20),
        ..Default::default()
    };
    let config = RepositoryConfig {
        inline_chunk_threshold_bytes: Some(0),
        storage: Some(Settings {
            concurrency: Some(concurrency),
            ..Default::default()
        }),
        manifest: Some(ManifestConfig {
            preload: Some(preload),
            ..Default::default()
        }),
        ..Default::default()
    };
    let repo = Repository::create(backend.clone())
        .config(config)
        .spec_version(format)
        .execute()
        .await?;
    Ok((backend, World::create(repo).await?))
}

// One row of cells across 40 chunks. The seventh was never written.
async fn survey() -> Result<(Backend, SnapshotId)> {
    let (backend, world) = create(SpecVersionBin::V2).await?;
    world
        .create_layer_with_type(LAYER, Level::M1, "1", DataType::UInt8)
        .await?;
    let mut row: Vec<_> = (0..40_000).map(|i| code(i / 1000)).collect();
    row[6000..7000].fill(f32::NAN);
    let id = world.write(LAYER, window(40)?, &row).await?;
    Ok((backend, id))
}

fn window(chunks: usize) -> Result<Window> {
    let zone = Zone::new(32)?;
    Ok(Window::new(zone, Level::M1, ROW, COL, 1, chunks * 1000)?)
}

// One output pixel per chunk, sampled at its centre.
fn grid(chunks: usize) -> Result<MosaicGrid> {
    let [_, _, west, _, _, north] = window(1)?.transform();
    Ok(MosaicGrid::new(
        32632,
        [1000., 0., west, 0., -1., north],
        [1, chunks],
    )?)
}

// A new repository handle starts with cold metadata caches every time.
async fn remote(backend: &Backend) -> Result<World> {
    let slow = LatencyStorage::new(backend.clone(), 0, ROUND.as_millis() as u64);
    let repo = Repository::open(Arc::new(slow)).execute().await?;
    Ok(World::open(repo).await?)
}

fn check(values: &[f32], cells_per_chunk: usize) {
    for (chunk, cells) in values.chunks_exact(cells_per_chunk).enumerate() {
        for &value in cells {
            if chunk == 6 {
                assert!(value.is_nan());
            } else {
                assert_eq!(value, code(chunk));
            }
        }
    }
}

// The paused clock moves only while every task waits on storage, so elapsed
// time counts rounds of requests and ignores the speed of this machine.
#[tokio::test(start_paused = true)]
async fn window_and_mosaic_requests_overlap_up_to_sixteen() -> Result<()> {
    let (backend, id) = survey().await?;
    let mut rounds = Vec::new();
    for chunks in [1, 16, 17, 40] {
        let world = remote(&backend).await?;
        let start = Instant::now();
        let values = world.read_at(&id, LAYER, window(chunks)?).await?;
        let read = start.elapsed();
        check(&values, 1000);

        let world = remote(&backend).await?;
        let start = Instant::now();
        let values = world.at(&id).await?.sample(LAYER, &grid(chunks)?).await?;
        let mosaic = start.elapsed();
        check(&values, 1);

        let plan = grid(chunks)?.plan(Level::M1)?;
        let world = remote(&backend).await?;
        let start = Instant::now();
        let values = world.at(&id).await?.sample(LAYER, &plan).await?;
        let planned = start.elapsed();
        check(&values, 1);
        rounds.push([read, mosaic, planned]);
    }
    // Opening the snapshot and checking metadata cost the same for every size.
    let extra = |i: usize| rounds[i].map(|t| (t - rounds[0][0]).as_millis() / ROUND.as_millis());
    assert_eq!(rounds[0], [rounds[0][0]; 3]);
    assert_eq!(extra(1), [0; 3]);
    assert_eq!(extra(2), [1; 3]);
    assert_eq!(extra(3), [2; 3]);
    Ok(())
}

// The pixels of 5 m cover six rows of five chunks. There are more than 2²⁰, so they are
// read in two parts, and both need the last row of chunks. Each chunk has one value.
#[tokio::test(start_paused = true)]
async fn a_large_mosaic_requests_each_chunk_once() -> Result<()> {
    let (backend, world) = create(SpecVersionBin::V2).await?;
    world
        .create_layer_with_type(LAYER, Level::M1, "1", DataType::UInt8)
        .await?;
    let codes: Vec<_> = (0..30).map(code).collect();
    let mut patches = Vec::new();
    for (chunk, value) in codes.iter().enumerate() {
        let (row, col) = (ROW + chunk / 5 * 1000 + 102, COL + chunk % 5 * 1000 + 102);
        patches.push(Patch {
            layer: LAYER,
            window: Window::new(Zone::new(32)?, Level::M1, row, col, 1, 1)?,
            values: slice::from_ref(value),
        });
    }
    let id = world.update(&patches).await?;

    let meter = Arc::new(MeteringStorage::new(backend));
    let backend: Backend = meter.clone();
    let view = remote(&backend).await?.at(&id).await?;
    let [_, _, west, _, _, north] = window(1)?.transform();
    let grid = |shape| -> Result<MosaicGrid> {
        Ok(MosaicGrid::new(
            32632,
            [5., 0., west, 0., -5., north],
            shape,
        )?)
    };
    // The first read also loads the chunk index.
    view.sample(LAYER, &grid([1, 1])?).await?;
    meter.reset();
    let start = Instant::now();
    let values = view.sample(LAYER, &grid([1060, 1000])?).await?;
    assert_eq!(start.elapsed(), ROUND * 2);
    let operations = meter.snapshot().per_op;
    assert_eq!(operations.values().map(|op| op.requests).sum::<u64>(), 30);
    let found: Vec<_> = values.into_iter().filter(|v| !v.is_nan()).collect();
    assert_eq!(found, codes);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_first_damaged_chunk_in_storage_order_decides_the_error() -> Result<()> {
    let (backend, original) = survey().await?;
    let world = remote(&backend).await?;
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    // A valid Zstandard frame that decodes to the wrong number of bytes.
    let short = zstd::bulk::compress(&[1; 10], 5)?;
    let key = |chunk| format!("32/{LAYER}/1m/{LAYER}/c/4000/{chunk}");
    for chunk in [309, 304] {
        store.set(&key(chunk), short.clone().into()).await?;
    }
    let staged = World::read_in(&store, LAYER, window(16)?).await;
    let damaged = store
        .session()
        .write()
        .await
        .commit("Damage two chunks")
        .execute()
        .await?;
    let read = world.read_at(&damaged, LAYER, window(16)?).await;
    let mosaic = world.at(&damaged).await?.sample(LAYER, &grid(16)?).await;
    for result in [staged, read, mosaic] {
        assert!(matches!(result, Err(Error::Incompatible(path)) if path == key(304)));
    }
    check(&world.read_at(&damaged, LAYER, window(4)?).await?, 1000);
    check(&world.read_at(&original, LAYER, window(16)?).await?, 1000);
    Ok(())
}

// Requests that write take a round as well.
async fn slow(backend: &Backend) -> Result<World> {
    let delay = ROUND.as_millis() as u64;
    let slow = LatencyStorage::new(backend.clone(), delay, delay);
    let repo = Repository::open(Arc::new(slow)).execute().await?;
    Ok(World::open(repo).await?)
}

// Up to 16 chunks load at a time, and up to 8 are saved.
#[tokio::test(start_paused = true)]
async fn edits_and_imports_do_not_wait_for_each_chunk_in_turn() -> Result<()> {
    let zone = Zone::new(32)?;
    let cells = |row, rows| Window::new(zone, Level::M1, 4_100_000 + row, 400_010, rows, 1);
    let mut rounds = Vec::new();
    for chunks in [1, 8, 9, 32] {
        // One column of cells. This close to 9°E it runs along a meridian.
        let column = cells(0, chunks * 1000)?;
        let mut costs = Vec::new();
        for call in ["write", "import", "rewrite", "patches"] {
            let (backend, world) = create(SpecVersionBin::V2).await?;
            world
                .create_layer_with_type(LAYER, Level::M1, "1", DataType::UInt8)
                .await?;
            if matches!(call, "rewrite" | "patches") {
                world.write(LAYER, column, &vec![1.; column.rows()]).await?;
            }
            let world = slow(&backend).await?;
            let start = Instant::now();
            let id = match call {
                "patches" => {
                    // Come back to each chunk after an edit of all the others.
                    let windows = (0..2 * chunks).map(|i| cells(i % chunks * 1000 + i / chunks, 1));
                    let windows: Vec<_> = windows.collect::<std::result::Result<_, _>>()?;
                    let patch = |&window| Patch {
                        layer: LAYER,
                        window,
                        values: &[7.],
                    };
                    let patches: Vec<_> = windows.iter().map(patch).collect();
                    world.update(&patches).await?
                }
                "import" => {
                    let [_, _, west, _, _, north] = column.transform();
                    let projector = zone.projector()?;
                    let (w, n) = projector.unproject(west + 0.25, north - 0.25)?;
                    let south = north - column.rows() as f64;
                    let (e, s) = projector.unproject(west + 0.75, south + 0.25)?;
                    let import = world.write_from(LAYER, [w, s, e, n], Level::M1, |_, _| Some(7.));
                    import.await?
                }
                _ => world.write(LAYER, column, &vec![7.; column.rows()]).await?,
            };
            costs.push(start.elapsed().as_millis() / ROUND.as_millis());
            for (i, value) in world.read_at(&id, LAYER, column).await?.iter().enumerate() {
                let edited = call != "patches" || i % 1000 < 2;
                assert_eq!(*value, if edited { 7. } else { 1. }, "{call} {i}");
            }
        }
        rounds.push(costs);
    }
    // Stored chunks take two more rounds, for the chunk index and to load them.
    let one = rounds[0][0];
    assert_eq!(rounds[0], [one, one, one + 2, one + 2]);
    for (costs, extra) in rounds.iter().zip([0, 0, 1, 3]) {
        assert_eq!(
            *costs,
            [one, one, one + 2, one + 2].map(|cost| cost + extra)
        );
    }
    Ok(())
}

// Each level loads up to 16 chunks of the one below at a time, and saves up to 8.
#[tokio::test(start_paused = true)]
async fn overview_builds_do_not_wait_for_each_chunk_in_turn() -> Result<()> {
    let mut costs = Vec::new();
    for chunks in [1, 8, 40] {
        let (backend, world) = create(SpecVersionBin::V2).await?;
        world
            .create_layer_with_type(LAYER, Level::M100, "1", DataType::UInt8)
            .await?;
        // One square kilometre in each chunk, eight chunks per row.
        let zone = Zone::new(32)?;
        let square = |i: usize| Window::new(zone, Level::M100, i / 8 * 1000, i % 8 * 1000, 10, 10);
        let squares: Vec<_> = (0..chunks)
            .map(square)
            .collect::<std::result::Result<_, _>>()?;
        let edit = async |value| -> Result<SnapshotId> {
            let values = [value; 100];
            let patch = |&window| Patch {
                layer: LAYER,
                window,
                values: &values,
            };
            let patches: Vec<_> = squares.iter().map(patch).collect();
            Ok(world.update(&patches).await?)
        };
        edit(1.).await?;
        let meter = Arc::new(MeteringStorage::new(backend));
        let backend: Backend = meter.clone();
        let remote = slow(&backend).await?;
        let mut cost = Vec::new();
        for (call, value) in [("build", 1.), ("refresh", 2.), ("rebuild", 2.)] {
            if call == "refresh" {
                edit(value).await?;
            }
            meter.reset();
            let start = Instant::now();
            let id = match call {
                "refresh" => remote.refresh_overviews(LAYER, Mean).await?,
                _ => remote.rebuild_overviews(LAYER, Mean).await?,
            };
            let operations = meter.snapshot().per_op;
            let requests: u64 = operations.values().map(|op| op.requests).sum();
            cost.push([start.elapsed().as_secs() / ROUND.as_secs(), requests]);
            for square in &squares {
                let (row, col) = (square.row() / 10, square.col() / 10);
                let cell = Window::new(zone, Level::Km1, row, col, 1, 1)?;
                let overview = remote.read_overview_at(&id, LAYER, cell).await?;
                assert_eq!(overview.values, [value], "{call} {square:?}");
            }
        }
        costs.push(cost);
    }
    // There are 7 and 39 more native chunks to load, and one more of 500 m cells to save and
    // to load for the next level. Only a refresh also loads what is stored there already.
    let extra = |i: usize| -> Vec<_> {
        let pairs = iter::zip(&costs[i], &costs[0]);
        pairs.map(|(a, b)| [a[0] - b[0], a[1] - b[1]]).collect()
    };
    assert_eq!(extra(1), [[0, 9], [0, 10], [0, 9]]);
    assert_eq!(extra(2), [[2, 41], [2, 42], [2, 41]]);
    Ok(())
}

#[tokio::test]
async fn overlapped_edits_run_on_spawned_tasks() -> Result<()> {
    let (backend, _) = survey().await?;
    let world = Arc::new(World::open(Repository::open(backend).execute().await?).await?);
    let area = window(3)?;
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    let staged = tokio::spawn(async move {
        let patch = Patch {
            layer: LAYER,
            window: area,
            values: &[8.; 3000],
        };
        World::stage(&store, &[patch]).await?;
        World::read_in(&store, LAYER, area).await
    });
    assert_eq!(staged.await??, [8.; 3000]);
    let import = tokio::spawn({
        let world = world.clone();
        let source = |_, _| Some(9.);
        async move {
            let bounds = [9., 48., 9.001, 48.001];
            world.write_from(LAYER, bounds, Level::M1, source).await
        }
    });
    let cell = Window::at_point(9.0005, 48.0005, Level::M1)?;
    assert_eq!(world.read_at(&import.await??, LAYER, cell).await?, [9.]);
    let build = tokio::spawn(async move { world.rebuild_overviews(LAYER, Mean).await });
    build.await??;
    Ok(())
}

#[tokio::test]
async fn overlapped_reads_run_on_spawned_tasks() -> Result<()> {
    let (backend, id) = survey().await?;
    let repo = Repository::open(backend).execute().await?;
    let world = Arc::new(World::open(repo).await?);
    let (area, output) = (window(3)?, grid(3)?);
    let read = tokio::spawn({
        let (world, id) = (world.clone(), id.clone());
        async move { world.read_at(&id, LAYER, area).await }
    });
    let mosaic = tokio::spawn({
        let (world, id) = (world.clone(), id.clone());
        async move { world.at(&id).await?.sample(LAYER, &output).await }
    });
    let plan = grid(3)?.plan(Level::M1)?;
    let planned = tokio::spawn(async move { world.at(&id).await?.sample(LAYER, &plan).await });
    check(&read.await??, 1000);
    check(&mosaic.await??, 1);
    check(&planned.await??, 1);
    Ok(())
}

// Each chunk loads in a task of its own. Dropping a read has to end them all.
#[tokio::test(start_paused = true)]
async fn a_cancelled_read_sends_no_more_requests() -> Result<()> {
    let (backend, id) = survey().await?;
    // Opening loads the newest snapshot. Read an older one that is still to load.
    let world = World::open(Repository::open(backend.clone()).execute().await?).await?;
    world.create_layer("later", Level::M1, "m").await?;
    // Count behind the delay, so that a waiting request counts once it goes on.
    let meter = Arc::new(MeteringStorage::new(backend));
    let backend: Backend = meter.clone();
    let requests = || -> u64 {
        let operations = meter.snapshot().per_op;
        operations.values().map(|op| op.requests).sum()
    };
    // A window has 1000 cells in each chunk, the mosaic has one.
    for cells in [1000, 1] {
        for round in 0.. {
            let world = remote(&backend).await?;
            let read = || async {
                let view = world.at(&id).await?;
                Result::Ok(match cells {
                    1 => view.sample(LAYER, &grid(40)?).await?,
                    _ => view.read(LAYER, window(40)?).await?,
                })
            };
            // Drop the read in the middle of this round of requests.
            let half = ROUND * round + ROUND / 2;
            if let Ok(end) = timeout(half, read()).await {
                check(&end?, cells);
                // The `repo` file, the snapshot, the chunk index and three
                // rounds of chunks.
                assert_eq!(round, 6);
                break;
            }
            let before = requests();
            yield_now().await;
            assert_eq!(Handle::current().metrics().num_alive_tasks(), 0);
            sleep(ROUND * 100).await;
            assert_eq!(requests(), before);
            check(&timeout(ROUND * 100, read()).await??, cells);
        }
    }
    Ok(())
}

// Uploads run in tasks of their own as well. None of them may change a session that its
// owner has discarded after dropping the edit.
#[tokio::test(start_paused = true)]
async fn a_cancelled_edit_sends_no_more_requests_and_leaves_no_changes() -> Result<()> {
    let (backend, _) = survey().await?;
    let meter = Arc::new(MeteringStorage::new(backend));
    let backend: Backend = meter.clone();
    let requests = || -> u64 {
        let operations = meter.snapshot().per_op;
        operations.values().map(|op| op.requests).sum()
    };
    let patch = Patch {
        layer: LAYER,
        window: window(40)?,
        values: &[9.; 40_000],
    };
    for round in 0.. {
        let world = slow(&backend).await?;
        let session = world.repository().writable_session("main").await?;
        let store = Store::from_session(Arc::new(RwLock::new(session))).await;
        let changed = async || store.session().read().await.has_uncommitted_changes();
        let half = ROUND * round + ROUND / 2;
        if let Ok(end) = timeout(half, World::stage(&store, &[patch])).await {
            end?;
            let values = World::read_in(&store, LAYER, window(40)?).await?;
            assert_eq!(values, patch.values);
            // The chunk index, a first round of loads and five of uploads.
            assert_eq!(round, 7);
            break;
        }
        let before = requests();
        yield_now().await;
        assert_eq!(Handle::current().metrics().num_alive_tasks(), 0);
        assert!(!changed().await);
        sleep(ROUND * 100).await;
        assert_eq!(requests(), before);
        assert!(!changed().await);
    }
    Ok(())
}

// In this repository format, each step back in the history is a request.
#[tokio::test(start_paused = true)]
async fn only_the_status_of_overviews_waits_for_the_history() -> Result<()> {
    let (backend, world) = create(SpecVersionBin::V1).await?;
    world.create_layer(LAYER, Level::M500, "m").await?;
    let zone = Zone::new(32)?;
    let cell = Window::new(zone, Level::M500, 0, 0, 1, 1)?;
    let coarse = Window::new(zone, Level::Km1, 0, 0, 1, 1)?;
    world.write(LAYER, cell, &[1.]).await?;
    let built = world.rebuild_overviews(LAYER, Mean).await?;
    world.create_layer("a", Level::Km1, "m").await?;
    let last = world.create_layer("b", Level::Km1, "m").await?;
    let mut rounds = Vec::new();
    for id in [built, last] {
        let view = remote(&backend).await?.at(&id).await?;
        let start = Instant::now();
        view.read(LAYER, cell).await?;
        view.read_overview(LAYER, coarse).await?;
        let read = start.elapsed();
        assert_eq!(view.overview_status(LAYER).await?, Fresh);
        rounds.push([read, start.elapsed() - read]);
    }
    assert_eq!(rounds[0][0], rounds[1][0]);
    assert!(rounds[0][1] < rounds[1][1]);
    Ok(())
}

// None of these calls saves anything, since the values are already stored and
// the overviews are up to date.
async fn run(world: &World, call: usize, [first, last]: &[SnapshotId; 2]) -> Result<()> {
    let cell = Window::new(Zone::new(32)?, Level::M500, 0, 0, 1, 1)?;
    match call {
        0 => assert_eq!(world.read(LAYER, cell).await?, [1.]),
        1 => assert_eq!(world.write(LAYER, cell, &[1.]).await?, *last),
        2 => assert_eq!(world.refresh_overviews(LAYER, Mean).await?, *last),
        3 => assert_eq!(world.changed_windows(first, last, LAYER).await?.len(), 1),
        4 => assert_eq!(world.at(last).await?.overview_status(LAYER).await?, Fresh),
        _ => assert_eq!(world.stored_chunks_at(last, LAYER, cell).await?, [[0, 0]]),
    }
    Ok(())
}

// A loop over buffered reads pauses them while it waits for anything else.
#[tokio::test(start_paused = true)]
async fn a_call_that_is_not_polled_holds_up_no_other() -> Result<()> {
    for format in [SpecVersionBin::V1, SpecVersionBin::V2] {
        let (backend, world) = create(format).await?;
        let first = world.create_layer(LAYER, Level::M500, "m").await?;
        let cell = Window::new(Zone::new(32)?, Level::M500, 0, 0, 1, 1)?;
        world.write(LAYER, cell, &[1.]).await?;
        world.rebuild_overviews(LAYER, Mean).await?;
        // The refresh compares with this version and finds the layer unchanged.
        let versions = [first, world.create_layer("other", Level::M500, "m").await?];
        for call in 0..6 {
            for round in 0.. {
                let world = remote(&backend).await?;
                let mut paused = pin!(run(&world, call, &versions));
                // Stop polling in the middle of this round of requests.
                let half = ROUND * round + ROUND / 2;
                if let Ok(end) = timeout(half, paused.as_mut()).await {
                    end?;
                    assert!(round > 0);
                    break;
                }
                timeout(ROUND * 100, run(&world, call, &versions)).await??;
            }
        }
    }
    Ok(())
}
