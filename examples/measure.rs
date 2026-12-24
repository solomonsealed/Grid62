//! Bounded, single-writer measurements. Run with `cargo run --locked --example measure`.

use std::time::Instant;

use grid62::{Level, MosaicGrid, Reduction, SnapshotId, Window, World, Zone, icechunk};
use icechunk::{format::ByteRange, repository::VersionInfo};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const LAYER: &str = "height";
const SINGLE: [f64; 4] = [3.44, 59.97, 3.56, 60.03];
const SEAM: [f64; 4] = [11.94, 59.97, 12.06, 60.03];

fn height(lon: f64, lat: f64) -> f32 {
    ((lon + lat - 60.0) * 1000.0).round() as f32
}

// Collect the transaction log and compressed payload sizes outside the timer.
async fn measure_write(
    world: &World,
    name: &str,
    operation: impl Future<Output = std::result::Result<SnapshotId, grid62::Error>>,
) -> Result<SnapshotId> {
    let from = VersionInfo::SnapshotId(world.latest().await?);
    let start = Instant::now();
    let id = operation.await?;
    let elapsed = start.elapsed();

    let to = VersionInfo::SnapshotId(id.clone());
    let diff = world.repository().diff(&from, &to).await?;
    let session = world.repository().readonly_session(&to).await?;
    let mut chunks = 0;
    let mut bytes = 0;
    for (path, indices) in diff.updated_chunks {
        chunks += indices.len();
        for index in indices {
            if let Some(payload) = session.get_chunk_ref(&path, &index).await? {
                bytes += payload.length();
            }
        }
    }
    println!("{name:<24} {elapsed:>10.2?}  chunks={chunks}  encoded_bytes={bytes}");
    Ok(id)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer(LAYER, Level::M100, "m").await?;

    println!("Icechunk in memory, float32, 100 m cells, 32 × 32 reads");
    for (name, bounds) in [("One-zone import", SINGLE), ("Overlap import", SEAM)] {
        let mut samples = 0;
        let import = world.write_from(LAYER, bounds, Level::M100, |lon, lat| {
            samples += 1;
            Some(height(lon, lat))
        });
        measure_write(&world, name, import).await?;
        println!("  {samples} sampled cells");
    }

    let original = world.latest().await?;
    let zone = Zone::new(31)?;
    let window = Window::new(zone, Level::M100, 27_468, 4262, 32, 32)?;
    let bounds = [11.95, 59.975, 12.05, 60.025];
    for pass in ["First", "Repeat"] {
        let start = Instant::now();
        let cells = world.read_at(&original, LAYER, window).await?;
        let aligned = start.elapsed();
        let start = Instant::now();
        let mosaic = world
            .at(&original)
            .await?
            .sample(LAYER, &MosaicGrid::geographic(bounds, [32, 32])?)
            .await?;
        let across = start.elapsed();
        println!("{pass} aligned read: {aligned:.2?}, mosaic: {across:.2?}");
        assert_eq!(cells.len(), 1024);
        assert_eq!(mosaic.len(), 1024);
        assert!(cells.iter().chain(&mosaic).all(|z| z.is_finite()));
        assert!(mosaic[0] < 12_000.0 && mosaic[31] > 12_000.0);
    }

    let initial = measure_write(
        &world,
        "Initial overviews",
        world.rebuild_overviews(LAYER, Reduction::Mean),
    )
    .await?;
    let cell = Window::new(zone, Level::M100, 27_484, 4278, 1, 1)?;
    let before = world.read_at(&initial, LAYER, cell).await?[0];
    let edited = measure_write(
        &world,
        "One-cell correction",
        world.write(LAYER, cell, &[before + 100.0]),
    )
    .await?;
    assert_eq!(world.read_at(&initial, LAYER, cell).await?, [before]);
    assert_eq!(world.read_at(&edited, LAYER, cell).await?, [before + 100.0]);

    let refreshed = measure_write(
        &world,
        "Refresh after edit",
        world.refresh_overviews(LAYER, Reduction::Mean),
    )
    .await?;
    // Force a full pass over the same native cells, including untouched zones.
    let rebuilt = measure_write(
        &world,
        "Rebuild after edit",
        world.rebuild_overviews(LAYER, Reduction::Mean),
    )
    .await?;
    // The edit is inside a complete 10 × 10 block at 1 km.
    let parent = Window::new(zone, Level::Km1, cell.row() / 10, cell.col() / 10, 1, 1)?;
    let old = world.read_overview_at(&initial, LAYER, parent).await?;
    let new = world.read_overview_at(&rebuilt, LAYER, parent).await?;
    assert_eq!(old.source, original);
    assert_eq!(
        world
            .read_overview_at(&refreshed, LAYER, parent)
            .await?
            .source,
        edited
    );
    assert_eq!(new.source, refreshed);
    assert!((new.values[0] - old.values[0] - 1.0).abs() < 0.001);

    // Compare the actual contents of every rebuilt chunk, outside the timers.
    let from = VersionInfo::SnapshotId(refreshed);
    let to = VersionInfo::SnapshotId(rebuilt);
    let repo = world.repository();
    let incremental = repo.readonly_session(&from).await?;
    let full = repo.readonly_session(&to).await?;
    let mut checked = 0;
    for (path, indices) in repo.diff(&from, &to).await?.updated_chunks {
        for index in indices {
            let a = incremental
                .get_chunk_reader(&path, &index, &ByteRange::ALL)
                .await?
                .ok_or("missing refreshed chunk")?
                .await?;
            let b = full
                .get_chunk_reader(&path, &index, &ByteRange::ALL)
                .await?
                .ok_or("missing rebuilt chunk")?
                .await?;
            assert!(a == b, "different payload at {path} {index:?}");
            checked += 1;
        }
    }
    assert_eq!(checked, 6);
    println!("Verified {checked} equal overview payloads");
    Ok(())
}
