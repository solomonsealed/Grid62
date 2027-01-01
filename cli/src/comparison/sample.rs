//! Shared calculation for the CLI and synthetic survey examples.

use grid62::{Level, MosaicGrid, MosaicPlan, SnapshotId, View, World};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Cells to read at a time. Tiles that share a chunk each decode it, so use
/// the largest that one plan can hold. Only tests need smaller ones.
pub const TILE_CELLS: usize = MosaicPlan::MAX_CELLS;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cell {
    Measured(f64),
    New,
    Lost,
    Missing,
}

impl Cell {
    pub fn difference(before: f32, after: f32) -> Result<Self> {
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

/// Read both surveys tile by tile. `visit` gets the centre and the two heights of
/// each cell in row-major order of the whole grid, since sums of f64 depend on it.
///
/// Holds the centres and heights of one tile at a time, besides the chunks that
/// it reads. Dropping this future ends its requests.
pub async fn visit_pairs(
    [before, after]: [&View; 2],
    layer: &str,
    level: Level,
    grid: &MosaicGrid,
    tile_cells: usize,
    mut visit: impl FnMut((f64, f64), f32, f32) -> Result<()>,
) -> Result<()> {
    let [rows, cols] = grid.shape();
    // Whole rows, or a part of one row if even that has too many cells.
    let width = cols.min(tile_cells);
    let height = tile_cells / width;
    for top in (0..rows).step_by(height) {
        for left in (0..cols).step_by(width) {
            let plan = grid.plan_part(
                level,
                top..rows.min(top + height),
                left..cols.min(left + width),
            )?;
            // Both surveys wait for storage at the same time.
            let (a, b) = tokio::try_join!(before.sample(layer, &plan), after.sample(layer, &plan))?;
            for (&centre, (a, b)) in plan.centres().iter().zip(a.into_iter().zip(b)) {
                visit(centre, a, b)?;
            }
        }
    }
    Ok(())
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
        let views = tokio::try_join!(world.at(&before), world.at(&after))?;
        let views = [&views.0, &views.1];
        let mut cells = Vec::new();
        visit_pairs(views, layer, level, &grid, TILE_CELLS, |_, a, b| {
            cells.push(Cell::difference(a, b)?);
            Ok(())
        })
        .await?;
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
