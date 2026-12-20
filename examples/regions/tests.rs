use super::{Result, common::Cell, export, regions::Point};
use Cell::{Lost, Measured as M, Missing, New};
use grid62::MosaicGrid;
use serde_json::{Value, json};
use std::io;

fn map(grid: &MosaicGrid, cells: &[Cell], threshold: f64) -> Result<Value> {
    let mut bytes = Vec::new();
    export(
        grid,
        cells,
        100.,
        threshold,
        &mut io::sink(),
        &mut bytes,
        &Value::Null,
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[test]
fn separate_signs_diagonals_and_rows() -> Result<()> {
    let grid = MosaicGrid::new(32632, [10., 0., 500_000., 0., -10., 100.], [2, 4])?;
    // Diagonals cannot join. Nor can the last column wrap to the next row.
    let cells = [M(2.), M(-2.), New, M(1.), M(1.), M(-2.), M(2.), M(0.5)];
    let first = map(&grid, &cells, 0.5)?;
    let regions = first["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 4);
    assert_eq!(regions[0]["id"], "gain-r0-c0");
    assert_eq!(regions[0]["cells"], 2);
    assert_eq!(regions[1]["id"], "loss-r0-c1");
    assert_eq!(regions[1]["mean_m"], -2.);
    assert_eq!(regions[2]["id"], "gain-r0-c3");
    assert_eq!(regions[3]["id"], "gain-r1-c2");
    assert_eq!(first, map(&grid, &cells, 0.5)?);
    Ok(())
}

#[test]
fn a_hole_stays_out_of_the_area_and_geometry() -> Result<()> {
    let grid = MosaicGrid::new(32632, [10., 0., 500_000., 0., -10., 100.], [3, 3])?;
    let mut cells = [M(1.); 9];
    cells[4] = Missing;
    let result = map(&grid, &cells, 0.)?;
    assert_eq!(result["regions"].as_array().unwrap().len(), 1);
    assert_eq!(result["regions"][0]["area_m2"], 800.);
    let features = result["features"].as_array().unwrap();
    assert_eq!(features.len(), 8);
    assert!(features.iter().all(|f| f["id"] != 4));
    Ok(())
}

#[test]
fn a_patch_crossing_twelve_degrees_east_counts_each_cell_once() -> Result<()> {
    // Near the equator, 12°E projects to easting 833978.56 m in zone 32N.
    let grid = MosaicGrid::new(32632, [10., 0., 833_970., 0., -10., 100.], [1, 2])?;
    let result = map(&grid, &[M(2.), M(1.)], 0.)?;
    assert_eq!(result["regions"].as_array().unwrap().len(), 1);
    let region = &result["regions"][0];
    assert_eq!(region["area_m2"], 200.);
    assert_eq!(region["mean_m"], 1.5);
    let [west, south, east, north]: [f64; 4] = serde_json::from_value(region["bbox"].clone())?;
    assert!(west < 12. && 12. < east);
    assert!(south > 0. && north < 0.001);
    Ok(())
}

#[test]
fn exclude_gaps_and_ties_and_reject_invalid_thresholds() -> Result<()> {
    let grid = MosaicGrid::new(32632, [10., 0., 500_000., 0., -10., 100.], [1, 6])?;
    let cells = [New, Lost, Missing, M(0.), M(-1.), M(1.)];
    let unchanged = map(&grid, &[M(0.); 6], 0.)?;
    assert_eq!(unchanged["features"], json!([]));
    let result = map(&grid, &cells, 1.)?;
    assert_eq!(result["regions"], json!([]));
    assert_eq!(result["features"], json!([]));
    for threshold in [-0.1, f64::NAN, f64::INFINITY] {
        assert!(map(&grid, &cells, threshold).is_err());
    }
    Ok(())
}

#[test]
fn crossing_the_date_line_splits_only_the_geometry() -> Result<()> {
    for (epsg, west) in [(32660, 833_970.), (32601, 166_020.)] {
        let grid = MosaicGrid::new(epsg, [10., 0., west, 0., -10., 100.], [1, 2])?;
        let result = map(&grid, &[M(-1.), M(-1.)], 0.)?;
        assert_eq!(result["regions"].as_array().unwrap().len(), 1);
        let region = &result["regions"][0];
        assert_eq!(region["area_m2"], 200.);
        let [west, _, east, _]: [f64; 4] = serde_json::from_value(region["bbox"].clone())?;
        assert!(west > 179.99 && east < -179.99);
        let features = result["features"].as_array().unwrap();
        assert_eq!(features.len(), 2);
        for (feature, parts) in features.iter().zip([2, 1]) {
            let polygons: Vec<[Vec<Point>; 1]> =
                serde_json::from_value(feature["geometry"]["coordinates"].clone())?;
            assert_eq!(polygons.len(), parts);
            for [ring] in polygons {
                assert_eq!(ring.first(), ring.last());
                assert!(ring.len() >= 4);
                assert!(ring.iter().all(|p| p[0].abs() <= 180.));
                assert!(
                    ring.windows(2)
                        .all(|edge| (edge[0][0] - edge[1][0]).abs() < 0.001)
                );
            }
        }
    }
    Ok(())
}

#[test]
fn southern_cells_use_standard_false_northing() -> Result<()> {
    let grid = MosaicGrid::new(32757, [10., 0., 317_200., 0., -10., 7_759_890.], [1, 1])?;
    let result = map(&grid, &[M(1.)], 0.)?;
    let [west, south, east, north]: [f64; 4] =
        serde_json::from_value(result["regions"][0]["bbox"].clone())?;
    assert!(west < 157.25 && 157.25 < east);
    assert!(south < -20.25 && -20.25 < north);
    Ok(())
}
