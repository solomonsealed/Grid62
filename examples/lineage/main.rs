//! Withdraw a flight without losing the survey underneath it.
//! Run with `cargo run --locked --example lineage`.

mod catalog;
#[cfg(test)]
mod tests;

use catalog::{ARCHIVE, Footprint, Source};
use grid62::{DataType, Level, MosaicGrid, Patch, SnapshotId, World, icechunk};
use icechunk::repository::VersionInfo;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const LEVEL: Level = Level::M10;
const HEIGHT: &str = "height";
const WINNER: &str = "source";

struct Block {
    area: Footprint,
    heights: Vec<f32>,
    winners: Vec<f32>,
    source_reads: usize,
}

// Recompute from the surviving originals, including any lower-priority data
// hidden by a previous flight. Never use yesterday's winners as the fallback.
fn rebuild(area: Footprint, sources: &[(u8, &Source)]) -> Block {
    let mut block = Block {
        area,
        heights: vec![f32::NAN; area.rows * area.cols],
        winners: vec![f32::NAN; area.rows * area.cols],
        source_reads: 0,
    };
    for &(key, source) in sources {
        if !source.area.overlaps(area) {
            continue;
        }
        block.source_reads += 1;
        for i in 0..block.heights.len() {
            let row = area.row + i / area.cols;
            let col = area.col + i % area.cols;
            if let Some(j) = source.area.index(row, col)
                && source.samples[j] != 255
            {
                block.heights[i] = source.samples[j].into();
                block.winners[i] = key.into();
            }
        }
    }
    block
}

fn plan(catalog: &[Source], active: &[u8], next: &[u8]) -> Result<Vec<Block>> {
    let mut sources = Vec::new();
    for &key in next {
        let source = catalog.get(usize::from(key)).ok_or("missing source")?;
        if key == 255 || source.samples.len() != source.area.rows * source.area.cols {
            return Err("reserved key or incomplete source".into());
        }
        sources.push((key, source));
    }
    // Overlay in increasing priority, independent of the input order.
    sources.sort_by_key(|(_, source)| source.priority);
    for (i, (_, source)) in sources.iter().enumerate() {
        for (_, other) in &sources[..i] {
            if source.flight == other.flight
                || (source.priority == other.priority && source.area.overlaps(other.area))
            {
                return Err("ambiguous flight revision or priority".into());
            }
        }
    }

    // Include old footprints too, so a withdrawal can clear obsolete values.
    let mut dirty = Vec::new();
    for &key in active.iter().chain(next) {
        if active.contains(&key) != next.contains(&key) {
            let area = catalog.get(usize::from(key)).ok_or("missing source")?.area;
            if !dirty.contains(&area) {
                dirty.push(area);
            }
        }
    }
    Ok(dirty
        .into_iter()
        .map(|area| rebuild(area, &sources))
        .collect())
}

// One owner of the in-memory repository and the set of active revisions.
struct Mosaic {
    world: World,
    active: Vec<u8>,
}

impl Mosaic {
    async fn new() -> Result<Self> {
        let storage = icechunk::new_in_memory_storage().await?;
        let repo =
            icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
        let world = World::create(repo).await?;
        world.create_layer(HEIGHT, LEVEL, "m").await?;
        world
            .create_layer_with_type(WINNER, LEVEL, "1", DataType::UInt8)
            .await?;
        Ok(Self {
            world,
            active: Vec::new(),
        })
    }

    async fn publish(&mut self, next: &[u8]) -> Result<SnapshotId> {
        let blocks = plan(ARCHIVE, &self.active, next)?;
        let before = self.world.latest().await?;
        if blocks.is_empty() {
            return Ok(before);
        }
        let mut patches = Vec::new();
        for block in &blocks {
            for window in block.area.windows()? {
                for (layer, values) in [(HEIGHT, &block.heights), (WINNER, &block.winners)] {
                    patches.push(Patch {
                        layer,
                        window,
                        values,
                    });
                }
            }
        }
        let id = self.world.update(&patches).await?;
        self.active = next.to_vec();
        let reads: usize = blocks.iter().map(|block| block.source_reads).sum();
        println!(
            "{id} active={next:?} source_window_reads={reads} updates=1 patches={}",
            patches.len()
        );
        costs(&self.world, before, &id).await?;
        Ok(id)
    }

    async fn winner_at(
        &self,
        id: &SnapshotId,
        x: f64,
        y: f64,
    ) -> Result<Option<(f32, &'static Source)>> {
        let grid = MosaicGrid::new(32632, [10., 0., x - 5., 0., -10., y + 5.], [1, 1])?;
        let z = self.world.mosaic_on_at(id, HEIGHT, LEVEL, &grid).await?[0];
        let key = self.world.mosaic_on_at(id, WINNER, LEVEL, &grid).await?[0];
        if z.is_nan() && key.is_nan() {
            return Ok(None);
        }
        if !z.is_finite() || !key.is_finite() {
            return Err("inconsistent height and source coverage".into());
        }
        let source = ARCHIVE.get(key as usize).ok_or("unknown source key")?;
        Ok(Some((z, source)))
    }
}

async fn costs(world: &World, before: SnapshotId, after: &SnapshotId) -> Result<()> {
    let repo = world.repository();
    let end = VersionInfo::SnapshotId(after.clone());
    let diff = repo.diff(&VersionInfo::SnapshotId(before), &end).await?;
    let session = repo.readonly_session(&end).await?;
    let mut chunks = 0;
    let mut height_bytes = 0;
    let mut winner_bytes = 0;
    for (path, indices) in diff.updated_chunks {
        chunks += indices.len();
        let total = if path.name() == Some(WINNER) {
            &mut winner_bytes
        } else {
            &mut height_bytes
        };
        for index in indices {
            if let Some(payload) = session.get_chunk_ref(&path, &index).await? {
                *total += payload.length();
            }
        }
    }
    println!("  touched_chunks={chunks} height_bytes={height_bytes} source_bytes={winner_bytes}");
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    catalog::print_catalog()?;
    let mut mosaic = Mosaic::new().await?;
    let first = mosaic.publish(&[0]).await?;
    let flight = mosaic.publish(&[0, 1]).await?;
    let correction = mosaic.publish(&[0, 2]).await?;
    let withdrawal = mosaic.publish(&[0]).await?;

    // Query history after the winning flight has been withdrawn.
    println!("At 833975 E, 75 N in EPSG:32632");
    for id in [first, flight, correction, withdrawal] {
        let (z, source) = mosaic
            .winner_at(&id, 833_975., 75.)
            .await?
            .ok_or("expected coverage")?;
        println!(
            "{id}  {z} m  {} revision {} acquired {}",
            source.flight, source.revision, source.acquired
        );
    }
    Ok(())
}
