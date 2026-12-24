//! Shared calculation for the CLI and synthetic survey examples.

use grid62::{Level, MosaicGrid, SnapshotId, World};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
    pub async fn sample(
        world: &World,
        layer: &str,
        level: Level,
        before: SnapshotId,
        after: SnapshotId,
        grid: MosaicGrid,
    ) -> Result<Self> {
        Self::sample_with(world, layer, level, before, after, grid, |_, a, b| (a, b)).await
    }

    // Visit each row-major pair before classifying coverage. Callers can
    // replace unobserved heights with NaN without editing either snapshot.
    pub async fn sample_with(
        world: &World,
        layer: &str,
        level: Level,
        before: SnapshotId,
        after: SnapshotId,
        grid: MosaicGrid,
        mut filter: impl FnMut((f64, f64), f32, f32) -> (f32, f32),
    ) -> Result<Self> {
        let plan = grid.plan(level)?;
        let a = world.mosaic_from_plan_at(&before, layer, &plan).await?;
        let b = world.mosaic_from_plan_at(&after, layer, &plan).await?;
        let cells = plan
            .centres()
            .iter()
            .zip(a.into_iter().zip(b))
            .map(|(&point, (a, b))| {
                let (a, b) = filter(point, a, b);
                Cell::difference(a, b)
            })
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
}
