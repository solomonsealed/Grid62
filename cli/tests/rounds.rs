//! Count how often a point history and a comparison wait for storage, with simulated
//! latency and a paused clock.

#[allow(dead_code)]
#[path = "../src/history/mod.rs"]
mod history;
#[allow(dead_code)]
#[path = "../src/comparison/sample.rs"]
mod sample;

use std::{env, fs, path::PathBuf, process, sync::Arc, time::Duration};

use grid62::{
    Level, MosaicGrid, Window, World, Zone,
    icechunk::{self, Repository, Storage, storage::latency::LatencyStorage},
};
use tokio::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Backend = Arc<dyn Storage + Send + Sync>;

const ROUND: Duration = Duration::from_secs(1);

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Every read of this repository takes one round. Nothing is cached yet.
async fn remote(backend: &Backend) -> Result<World> {
    let slow = LatencyStorage::new(backend.clone(), 0, ROUND.as_millis() as u64);
    let repo = Repository::open(Arc::new(slow)).execute().await?;
    Ok(World::open(repo).await?)
}

fn rounds(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() / ROUND.as_secs_f64()
}

#[tokio::test(start_paused = true)]
async fn publications_of_a_history_wait_together() -> Result<()> {
    let scratch = Scratch(env::temp_dir().join(format!("grid62-rounds-{}", process::id())));
    let path = |name: &str| scratch.0.join(name).to_str().unwrap().to_owned();
    // The demo has eight publications of a height and a source layer.
    let site = scratch.0.to_str().unwrap();
    history::run(&["demo", site], async |_| unreachable!()).await?;
    let files = icechunk::new_local_filesystem_storage(path("icechunk").as_ref()).await?;
    let (manifest, output) = (path("manifest.json"), path("again"));
    let (from, to) = ("2024-01-01", "2024-12-31");
    let args = [
        "read", "repo", &manifest, "9.00005", "0.0005", from, to, &output,
    ];
    let start = Instant::now();
    history::run(&args, async |_| remote(&files).await).await?;
    let waits = rounds(start);
    let report = |name| fs::read(path(name));
    assert!(report("history.json")? == report("again/history.json")?);
    // Some of these open the repository. In turn, each publication would take four.
    assert!(waits < 10., "{waits} rounds for 8 publications");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn both_surveys_of_a_comparison_wait_together() -> Result<()> {
    let backend = icechunk::new_in_memory_storage().await?;
    let world = World::create(Repository::create(backend.clone()).execute().await?).await?;
    world.create_layer("height", Level::M1, "m").await?;
    // Rough ground, too large for the chunk index.
    let window = Window::new(Zone::new(32)?, Level::M1, 4_000_100, 400_100, 64, 64)?;
    let ground: Vec<f32> = (0..64_u32 * 64)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 16) as f32 / 65_536.)
        .collect();
    let before = world.write("height", window, &ground).await?;
    let raised: Vec<f32> = ground.iter().map(|h| h + 1.).collect();
    let after = world.write("height", window, &raised).await?;

    // Four tiles, as in the largest grid of `grid62 compare`.
    let [size, _, west, _, _, north] = window.transform();
    let grid = MosaicGrid::new(32632, [size, 0., west, 0., -size, north], [64, 64])?;
    let world = remote(&backend).await?;
    let views = [&world.at(&before).await?, &world.at(&after).await?];
    let start = Instant::now();
    let mut rises = 0;
    let visit = |_, a: f32, b: f32| {
        rises += usize::from(b > a);
        Ok(())
    };
    sample::visit_pairs(views, "height", Level::M1, &grid, 1024, visit).await?;
    assert_eq!(rises, 64 * 64);
    let waits = rounds(start);
    assert!(waits < 5., "{waits} rounds for 4 tiles");
    Ok(())
}
