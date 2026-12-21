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
fn feature_and_summary_bytes_match_the_json_value_writer() -> Result<()> {
    use proj4rs::{Proj, adaptors::transform_xy};

    let grid = MosaicGrid::new(32632, [10., 0., 600_000., 0., -10., 6_000_000.], [2, 2])?;
    let cells = [M(0.5), M(-2.), M(1.5), M(-0.25)];
    let metadata = json!({"survey":"A \"quoted\" name"});
    let (mut table, mut out) = (io::sink(), Vec::new());
    export(&grid, &cells, 100., 0.125, &mut table, &mut out, &metadata)?;

    // Project the nine vertices locally so the byte comparison depends on
    // the serializer, without assuming platform-specific last digits.
    let utm = super::regions::utm(32632)?;
    let geo = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
    let mut points = [[0.; 2]; 9];
    for (i, point) in points.iter_mut().enumerate() {
        let x = 600_000. + (i % 3) as f64 * 10.;
        let y = 6_000_000. - (i / 3) as f64 * 10.;
        let (lon, lat) = transform_xy(&utm, &geo, x, y)?;
        *point = [lon.to_degrees(), lat.to_degrees()];
    }
    // The flood visits the whole gain column before the loss column.
    let feature = |id: usize, direction: &str, dz: f64| {
        let nw = id + id / 2;
        let ring = [0, 3, 4, 1, 0].map(|offset| points[nw + offset]);
        json!({
            "type":"Feature", "id":id,
            "properties":{"region":format!("{direction}-r0-c{}", id % 2), "direction":direction, "delta_m":dz},
            "geometry":{"type":"MultiPolygon", "coordinates":[[ring]]}
        })
    };
    let features = json!([
        feature(0, "gain", 0.5),
        feature(2, "gain", 1.5),
        feature(1, "loss", -2.),
        feature(3, "loss", -0.25)
    ]);
    // East of the central meridian, west and south are at the lower corners.
    let bbox = |c: usize| {
        [
            points[c + 6][0],
            points[c + 7][1],
            points[c + 1][0],
            points[c][1],
        ]
    };
    let regions = json!([
        {"id":"gain-r0-c0","direction":"gain","bbox":bbox(0),"cells":2,
         "area_m2":200.0,"min_m":0.5,"mean_m":1.0,"max_m":1.5},
        {"id":"loss-r0-c1","direction":"loss","bbox":bbox(1),"cells":2,
         "area_m2":200.0,"min_m":-2.0,"mean_m":-1.125,"max_m":-0.25}
    ]);
    let expected = format!(
        r#"{{"type":"FeatureCollection","comparison":{metadata},"threshold_m":0.125,"connectivity":4,"features":{features},"regions":{regions}}}"#
    );
    assert_eq!(String::from_utf8(out)?, expected + "\n");
    Ok(())
}

#[test]
fn propagate_short_writes_during_a_feature_and_in_the_table() -> Result<()> {
    let grid = MosaicGrid::new(32632, [10., 0., 500_000., 0., -10., 100.], [1, 1])?;
    // Enough for the collection header but not the first polygon.
    let mut short = [0u8; 128];
    let mut sink = io::sink();
    let cells = [M(1.)];
    let mut out = short.as_mut_slice();
    assert!(export(&grid, &cells, 100., 0., &mut sink, &mut out, &Value::Null).is_err());
    let mut table = short.as_mut_slice();
    assert!(export(&grid, &cells, 100., 0., &mut table, &mut sink, &Value::Null).is_err());
    Ok(())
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

#[test]
#[ignore = "manual comparison of region export costs"]
fn measure_export() -> Result<()> {
    use std::{env, fs::File, io::Write, path::Path, time::Instant};

    // A fresh directory lets two builds compare every output byte. By
    // default the workload streams both files to a sink.
    let dir = env::var_os("GRID62_REGIONS_DIR");
    let writer = |name: &str| -> io::Result<io::BufWriter<Box<dyn Write>>> {
        let out: Box<dyn Write> = match &dir {
            Some(dir) => Box::new(File::create_new(Path::new(dir).join(name))?),
            None => Box::new(io::sink()),
        };
        Ok(io::BufWriter::new(out))
    };
    let grid = MosaicGrid::new(32632, [1., 0., 500_000., 0., -1., 256.], [256, 256])?;
    for case in ["sparse", "masked", "dense", "checker"] {
        let cells: Vec<_> = (0..256 * 256)
            .map(|i| {
                let (row, col) = (i / 256, i % 256);
                match case {
                    "sparse" if row != col => M(0.),
                    "masked" if col >= 128 => Lost,
                    "checker" if (row + col) % 2 == 1 => M(-1.),
                    _ => M(1.),
                }
            })
            .collect();
        let mut table = writer(&format!("{case}.txt"))?;
        let mut out = writer(&format!("{case}.geojson"))?;
        let start = Instant::now();
        export(&grid, &cells, 1., 0., &mut table, &mut out, &Value::Null)?;
        out.flush()?;
        table.flush()?;
        println!("{case}: {:.2?}", start.elapsed());
    }
    Ok(())
}
