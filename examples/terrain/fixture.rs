//! Two synthetic surveys near 12°E. Sample both zone copies from the same
//! terrain, expressed on a local UTM 32N grid.

use grid62::{Level, MosaicGrid, SnapshotId, World, Zone};

use crate::Result;

fn elevation(row: i32, col: i32, later: bool) -> f32 {
    // Lost coverage in the north-west, new in the south-east and a gap
    // in both flights. An explicit NaN clears an earlier measurement.
    if (later && row + col < 5)
        || (!later && row + col >= 45)
        || (row - 4).pow(2) + (col - 27).pow(2) <= 4
    {
        return f32::NAN;
    }
    let base = 100.0 + (row * 2 + col) as f32 / 8.;
    if !later {
        return base;
    }

    // Stepped fill straddles 12°E. A second, elongated patch is excavated.
    let x = col - 17;
    let y = row - 6;
    let pad = (3 * x + y).abs().max((4 * y - x).abs());
    let x = col - 8;
    let y = row - 14;
    let pit = (x + y).pow(2) + (2 * y - x).pow(2);
    let change = if pad <= 10 {
        2.
    } else if pad <= 14 {
        1.
    } else if pad <= 17 {
        0.5
    } else if pit <= 12 {
        -2.
    } else if pit <= 36 {
        -1.
    } else if pit <= 64 {
        -0.5
    } else {
        0.
    };
    base + change
}

pub async fn surveys(
    world: &World,
    layer: &str,
    level: Level,
    grid: &MosaicGrid,
) -> Result<(SnapshotId, SnapshotId)> {
    world.create_layer(layer, level, "m").await?;
    let projector = Zone::new(32)?.projector()?;
    let [dx, _, west, _, dy, north] = grid.transform();
    // Pad the analysis area so the nearest source centre is always inside.
    let bounds = [11.998, 0.0005, 12.002, 0.0035];
    let sample = |later| {
        let projector = &projector;
        move |lon: f64, lat: f64| {
            let (x, y) = projector
                .project(lon, lat)
                .expect("fixture lies within the UTM 32N projection");
            let col = ((x - west) / dx).floor() as i32;
            let row = ((y - north) / dy).floor() as i32;
            Some(elevation(row, col, later))
        }
    };
    let before = world
        .write_from(layer, bounds, level, sample(false))
        .await?;
    let after = world.write_from(layer, bounds, level, sample(true)).await?;
    Ok((before, after))
}
