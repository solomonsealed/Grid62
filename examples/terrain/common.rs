//! Sample two saved surveys on one grid. The volume and region examples use
//! this same reader so each output cell has the same location and coverage.

use std::{fs, path::Path};

use grid62::{
    Level, MosaicGrid, SnapshotId, World,
    icechunk::{self, Repository},
};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const LAYER: &str = "elevation";
pub const LEVEL: Level = Level::M10;

pub fn grid() -> Result<MosaicGrid> {
    Ok(MosaicGrid::new(
        32632,
        [10., 0., 833_820., 0., -10., 300.],
        [20, 32],
    )?)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cell {
    Measured(f64),
    New,
    Lost,
    Missing,
}

impl Cell {
    fn difference(before: f32, after: f32) -> Result<Self> {
        if before.is_infinite() || after.is_infinite() {
            return Err("infinite survey elevation".into());
        }
        Ok(match (before.is_nan(), after.is_nan()) {
            (true, true) => Self::Missing,
            (true, false) => Self::New,
            (false, true) => Self::Lost,
            (false, false) => Self::Measured(f64::from(after) - f64::from(before)),
        })
    }
}

pub struct Comparison {
    pub before: SnapshotId,
    pub after: SnapshotId,
    pub grid: MosaicGrid,
    pub cells: Vec<Cell>,
}

impl Comparison {
    pub async fn between(world: &World, before: SnapshotId, after: SnapshotId) -> Result<Self> {
        let grid = grid()?;
        let a = world.mosaic_on_at(&before, LAYER, LEVEL, &grid).await?;
        let b = world.mosaic_on_at(&after, LAYER, LEVEL, &grid).await?;
        let cells = a
            .into_iter()
            .zip(b)
            .map(|(a, b)| Cell::difference(a, b))
            .collect::<Result<_>>()?;
        Ok(Self {
            before,
            after,
            grid,
            cells,
        })
    }

    pub fn cell_area(&self) -> f64 {
        let [a, b, _, d, e, _] = self.grid.transform();
        (a * e - b * d).abs()
    }

    pub fn metadata(&self) -> Value {
        manifest(&self.before, &self.after, &self.grid)
    }
}

pub fn manifest(before: &SnapshotId, after: &SnapshotId, grid: &MosaicGrid) -> Value {
    json!({
        "before": before.to_string(),
        "after": after.to_string(),
        "source": "Grid62 synthetic pad and excavation, fixture v1",
        "layer": LAYER,
        "units": "m",
        "vertical_reference": "shared arbitrary synthetic zero",
        "difference": "after minus before",
        "sampling": "nearest native cell in the primary zone at each output centre",
        "grid": {
            "epsg": grid.epsg(),
            "transform": grid.transform(),
            "shape": grid.shape()
        }
    })
}

// Reopen the original pair even if the branch has advanced since generation.
// This reader expects the specific fixture above, with a fixed layer and grid.
pub async fn read(dir: &Path) -> Result<Comparison> {
    let meta: Value = serde_json::from_slice(&fs::read(dir.join("comparison.json"))?)?;
    let id = |key: &str| -> Result<SnapshotId> {
        Ok(SnapshotId::try_from(
            meta[key].as_str().ok_or("missing snapshot ID")?,
        )?)
    };
    let before = id("before")?;
    let after = id("after")?;
    let path = dir.join("icechunk");
    if !path.is_dir() {
        return Err("missing survey repository".into());
    }
    let storage = icechunk::new_local_filesystem_storage(&path).await?;
    let repo = Repository::open(None, storage, Default::default()).await?;
    let world = World::open(repo).await?;
    let comparison = Comparison::between(&world, before, after).await?;
    if meta != comparison.metadata() {
        return Err("survey metadata does not match the synthetic fixture".into());
    }
    Ok(comparison)
}
