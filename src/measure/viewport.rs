//! One map view at 12°E. The counters in src/measure.rs and the example in
//! examples/viewport read and edit the same cells.

use crate::{Level, MosaicGrid, Reduction, SnapshotId, Window, World, Zone};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const LAYER: &str = "elevation";

// The centre of the view in zone 32, on a corner between four chunks. Zone 33
// begins 21 m to the west.
const EAST: f64 = 834_000.;
const NORTH: f64 = 5_000.;
const ROW: usize = 9_395_000;
const COL: usize = 734_000;

fn height(lon: f64, lat: f64) -> Option<f32> {
    // Without data in the north-east, one of the four chunks is never stored.
    if lon > 12. && lat > 0.045 {
        return None;
    }
    let height = 200. + 30. * (lon * 1237.).sin() + 20. * (lat * 1580.).cos();
    Some((height * 100.).round() as f32 / 100.)
}

/// Import 1 m heights for a view of `side` × `side` cells and build overviews.
pub async fn survey(world: &World, side: usize) -> Result<SnapshotId> {
    world.create_layer(LAYER, Level::M1, "m").await?;
    // The same number of 5 m cells shows five times the width.
    let half = side as f64 * 2.5 + 5.;
    let zone = Zone::new(32)?.projector()?;
    let (west, south) = zone.unproject(EAST - half, NORTH - half)?;
    let (east, north) = zone.unproject(EAST + half, NORTH + half)?;
    let bounds = [west, south, east, north];
    world.write_from(LAYER, bounds, Level::M1, height).await?;
    Ok(world.rebuild_overviews(LAYER, Reduction::Mean).await?)
}

/// The view in the native cells of zone 32.
pub fn window(side: usize) -> Result<Window> {
    cells(ROW - side / 2, COL - side / 2, side)
}

/// One cell of the view to edit, just west of zone 33.
pub fn cell() -> Result<Window> {
    cells(ROW + 10, COL - 50, 1)
}

fn cells(row: usize, col: usize, side: usize) -> Result<Window> {
    let zone = Zone::new(32)?;
    Ok(Window::new(zone, Level::M1, row, col, side, side)?)
}

/// The view on the grid of zone 32, with cells from both zones.
pub fn grid(level: Level, side: usize) -> Result<MosaicGrid> {
    let size = level.metres();
    let half = (side / 2) as f64 * size;
    let transform = [size, 0., EAST - half, 0., -size, NORTH + half];
    Ok(MosaicGrid::new(32632, transform, [side; 2])?)
}
