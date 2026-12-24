//! Count what one map view costs in storage requests, bytes and memory.
//! README.md explains the numbers.

use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    future::poll_fn,
    hash::{DefaultHasher, Hasher},
    path::Path,
    pin::pin,
    process::{self, Command},
    sync::Arc,
    time::{Duration, Instant},
};

use grid62::{
    Level, MosaicGrid, MosaicPlan, Reduction, SnapshotId, View, Window, World, Zone,
    icechunk::{self, Repository, repository::VersionInfo, storage::metering::MeteringStorage},
};
use serde_json::json;

// The part of `grid62 compare` that reads both surveys.
#[expect(dead_code, reason = "the CLI uses the rest")]
#[path = "../../cli/src/comparison/sample.rs"]
mod comparison;
#[path = "../../src/measure/viewport.rs"]
mod viewport;

use comparison::{Cell, Comparison};
use viewport::LAYER;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// The saves come first, so all reads use a snapshot that is not the latest.
const STEPS: [&str; 8] = [
    "Setup",
    "Edit",
    "Refresh",
    "Open",
    "Window",
    "Mosaic",
    "Overview",
    "Comparison",
];
const RUNS: usize = 3;

struct Cost {
    requests: u64,
    downloaded: u64,
    uploaded: u64,
    time: Duration,
    longest_poll: Duration,
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => report(256),
        [side] => report(side.parse()?),
        [side, step, dir] => run(step, side.parse()?, dir.as_ref()),
        _ => Err("viewport [cells per side]".into()),
    }
}

fn report(side: usize) -> Result<()> {
    let rustc = Command::new("rustc").arg("--version").output()?.stdout;
    let profile = ["release", "debug"][usize::from(cfg!(debug_assertions))];
    println!(
        "Grid62 {}, {}, {}, {profile} profile, {} {}",
        env!("CARGO_PKG_VERSION"),
        icechunk::user_agent(),
        String::from_utf8(rustc)?.trim(),
        env::consts::OS,
        env::consts::ARCH,
    );
    println!("{side} × {side} cells in local files, {RUNS} runs of each read\n");
    println!(
        "| Step | Requests | Changed chunks | Downloaded | Uploaded | Peak memory | Time | Longest poll |"
    );
    println!("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    let dir = env::temp_dir().join(format!("grid62-viewport-{}", process::id()));
    let mut failed = Vec::new();
    for step in STEPS {
        // A process of its own keeps other steps out of the peak memory.
        let mut process = Command::new(env::current_exe()?);
        process.args([&side.to_string(), step]).arg(&dir);
        if !process.status()?.success() {
            failed.push(step);
        }
    }
    fs::remove_dir_all(dir)?;
    if !failed.is_empty() {
        return Err(format!("failed: {}", failed.join(", ")).into());
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn run(step: &str, side: usize, dir: &Path) -> Result<()> {
    let files = icechunk::new_local_filesystem_storage(dir).await?;
    if step == "Setup" {
        // Icechunk reads local files above 4 KiB in up to five parts. Ask for
        // whole objects of up to 12 MiB, as it does on S3.
        let size = json!({"ideal_concurrent_request_size": 12 << 20});
        let config = serde_json::from_value(json!({"storage": {"concurrency": size}}))?;
        let repo = Repository::create(files).config(config).execute().await?;
        let world = World::create(repo).await?;
        let survey = viewport::survey(&world, side).await?;
        world.repository().create_tag("survey", &survey).await?;
        return Ok(());
    }
    // `grid62 compare` takes no larger grid.
    if step == "Comparison" && side * side > MosaicPlan::MAX_CELLS {
        return Ok(());
    }

    let meter = Arc::new(MeteringStorage::new(files));
    let mut rows = BTreeMap::<String, Vec<Cost>>::new();
    let mut changed_chunks = 0;
    let mut results = HashSet::new();
    // A save changes the repository, so it runs once.
    let saves = step == "Edit" || step == "Refresh";
    let runs = if saves { 1 } else { RUNS };
    for _ in 0..runs {
        // A new handle starts with empty caches.
        let open = async {
            let repo = Repository::open(meter.clone()).execute().await?;
            let survey = repo.lookup_tag("survey").await?;
            let world = World::open(repo).await?;
            let view = world.at(&survey).await?;
            Ok((world, view))
        };
        let ((world, view), opened) = measure(&meter, open).await?;
        if step == "Open" {
            rows.entry(step.into()).or_default().push(opened);
        } else if saves {
            let from = world.latest().await?;
            let save = async {
                Ok(match step {
                    "Edit" => world.write(LAYER, viewport::cell()?, &[300.]).await?,
                    _ => world.refresh_overviews(LAYER, Reduction::Mean).await?,
                })
            };
            let (to, cost) = measure(&meter, save).await?;
            rows.entry(step.into()).or_default().push(cost);
            let [from, to] = [from, to].map(VersionInfo::SnapshotId);
            let changes = world.repository().diff(&from, &to).await?.updated_chunks;
            changed_chunks = changes.values().map(|keys| keys.len()).sum();
        } else {
            for pass in ["first", "repeated"] {
                let (cells, cost) = measure(&meter, read(step, &world, &view, side)).await?;
                let name = format!("{step}, {pass}");
                rows.entry(name).or_default().push(cost);
                let mut hasher = DefaultHasher::new();
                cells.iter().for_each(|v| hasher.write_u32(v.to_bits()));
                results.insert(hasher.finish());
            }
        }
    }

    let peak = peak_memory().unwrap_or(f64::NAN);
    let mut documented = true;
    for (name, costs) in rows {
        let requests = costs[0].requests;
        assert!(
            costs.iter().all(|cost| cost.requests == requests),
            "{name}: requests vary"
        );
        let median = |time: fn(&Cost) -> Duration| {
            let mut times: Vec<_> = costs.iter().map(time).collect();
            times.sort();
            times[times.len() / 2]
        };
        let counts = format!("| {name} | {requests} | {changed_chunks} |");
        println!(
            "{counts} {:.0} kB | {:.0} kB | {peak:.1} MB | {:.1?} | {:.1?} |",
            costs[0].downloaded as f64 / 1e3,
            costs[0].uploaded as f64 / 1e3,
            median(|cost| cost.time),
            median(|cost| cost.longest_poll),
        );
        documented &= include_str!("README.md").contains(&counts);
    }
    assert!(results.len() <= 1, "{step}: cells vary");
    assert!(
        documented || side != 256,
        "{step}: README.md has other counts"
    );
    Ok(())
}

async fn read(step: &str, world: &World, view: &View, side: usize) -> Result<Vec<f32>> {
    let grid = |level| viewport::grid(level, side);
    Ok(match step {
        "Window" => view.read(LAYER, viewport::window(side)?).await?,
        "Mosaic" => view.sample(LAYER, &grid(Level::M1)?).await?,
        "Overview" => {
            let grid = grid(Level::M5)?;
            view.sample_overview(LAYER, Level::M5, &grid).await?.values
        }
        _ => {
            let (before, after) = (view.id().clone(), world.latest().await?);
            let grid = grid(Level::M1)?;
            let pair = Comparison::sample(world, LAYER, Level::M1, before, after, grid).await?;
            let changes = pair.cells.iter().map(|cell| match cell {
                Cell::Measured(change) => *change as f32,
                _ => f32::NAN,
            });
            changes.collect()
        }
    })
}

async fn measure<T>(
    meter: &MeteringStorage,
    work: impl Future<Output = Result<T>>,
) -> Result<(T, Cost)> {
    meter.reset();
    let mut work = pin!(work);
    let mut longest_poll = Duration::ZERO;
    let start = Instant::now();
    let value = poll_fn(|cx| {
        let start = Instant::now();
        let poll = work.as_mut().poll(cx);
        longest_poll = longest_poll.max(start.elapsed());
        poll
    })
    .await?;
    let time = start.elapsed();
    let operations = meter.snapshot().per_op;
    let cost = Cost {
        requests: operations.values().map(|op| op.requests).sum(),
        downloaded: operations.values().map(|op| op.bytes_read).sum(),
        uploaded: operations.values().map(|op| op.bytes_written).sum(),
        time,
        longest_poll,
    };
    Ok((value, cost))
}

/// The most resident memory that this process has used, in MB. Linux only.
fn peak_memory() -> Option<f64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let peak = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?;
    let kib: f64 = peak.trim().strip_suffix(" kB")?.parse().ok()?;
    Some(kib * 1024. / 1e6)
}
