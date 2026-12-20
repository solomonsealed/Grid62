//! Apply observation footprints and summarize fixed work boundaries on one grid.

mod geometry;
mod masks;

pub use masks::Masks;

use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

use grid62::MosaicGrid;
use proj4rs::{Proj, adaptors::transform_xy};
use serde_json::{Value, json};

use crate::{
    Result,
    common::{Cell, Comparison},
    regions, totals,
};

const MAX_BYTES: u64 = 1 << 20;
const MAX_TESTS: usize = 32_000_000;

struct Boundaries {
    input: Vec<u8>,
    sites: Vec<geometry::Site>,
}

impl Boundaries {
    fn read(path: &str, grid: &MosaicGrid, kind: geometry::Kind) -> Result<Self> {
        let mut input = Vec::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut input)?;
        if input.len() as u64 > MAX_BYTES {
            return Err("GeoJSON exceeds 1 MiB".into());
        }
        let sites = geometry::parse(&input, kind)?;
        let vertices: usize = sites.iter().map(geometry::Site::vertices).sum();
        let [rows, cols] = grid.shape();
        if sites.len() > 256 || vertices > MAX_TESTS / (rows * cols) {
            return Err("use at most 256 features and 32 million grid cells × vertices".into());
        }
        Ok(Self { input, sites })
    }

    fn policy() -> Value {
        json!({
            "crs":"WGS 84 longitude, latitude in degrees",
            "mask":"grid centre inside exterior or on its edge, excluding holes and their edges",
            "edge_tolerance_degrees": 1e-10,
            "longitude":"unwrap each ring within 180 degrees of its first vertex",
            "area":"projected whole cells within the analysis grid only"
        })
    }

    fn write_sites(
        &self,
        dir: &Path,
        survey: &Comparison,
        threshold: f64,
        manifest: &mut Value,
        centres: &[(f64, f64)],
    ) -> Result<()> {
        File::create_new(dir.join("sites.geojson"))?.write_all(&self.input)?;
        let mut policy = Self::policy();
        policy["input"] = json!("sites.geojson");
        policy["output"] = json!("sites.json");
        policy["count"] = json!(self.sites.len());
        policy["overlap"] = json!("count once within each feature, independently across features");
        manifest["sites"] = policy;
        manifest["files"]
            .as_array_mut()
            .ok_or("missing comparison file inventory")?
            .extend([json!("sites.geojson"), json!("sites.json")]);
        let mut rows = Vec::new();
        for site in &self.sites {
            let cells: Vec<_> = centres
                .iter()
                .zip(&survey.cells)
                .filter_map(|(&(lon, lat), &cell)| site.contains(lon, lat).then_some(cell))
                .collect();
            let mut row = summarize(&cells, survey.cell_area(), threshold)?;
            row["id"] = site.id.clone();
            rows.push(row);
        }
        let mut report = json!({"comparison": manifest, "threshold_m":threshold});
        report["sites"] = Value::Array(rows);
        crate::compare::save(&dir.join("sites.json"), &report)
    }
}

// Share one projection per centre across both footprints and every site.
fn centres(grid: &MosaicGrid) -> Result<Vec<(f64, f64)>> {
    let projected = regions::utm(grid.epsg())?;
    let geographic = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
    let [dx, _, west, _, dy, north] = grid.transform();
    let [rows, cols] = grid.shape();
    let mut points = Vec::with_capacity(rows * cols);
    for row in 0..rows {
        for col in 0..cols {
            let x = west + (col as f64 + 0.5) * dx;
            let y = north + (row as f64 + 0.5) * dy;
            let (lon, lat) = transform_xy(&projected, &geographic, x, y)?;
            points.push((lon.to_degrees(), lat.to_degrees()));
        }
    }
    Ok(points)
}

fn summarize(cells: &[Cell], area: f64, threshold: f64) -> Result<Value> {
    let totals = totals::accumulate(cells, area, threshold)?;
    let mut row = totals.coverage(area);
    row["inside_cells"] = json!(cells.len());
    row["inside_area_m2"] = json!(cells.len() as f64 * area);
    if totals.measured == 0 {
        row["status"] = json!(if cells.is_empty() {
            "no_centres"
        } else {
            "no_shared_coverage"
        });
        row["difference_m"] = Value::Null;
        row["volumes"] = Value::Null;
        return Ok(row);
    }
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    let mut sum = 0.;
    for &cell in cells {
        if let Cell::Measured(dz) = cell {
            low = low.min(dz);
            high = high.max(dz);
            sum += dz;
        }
    }
    row["status"] = json!("measured");
    row["difference_m"] = json!({"min":low, "max":high, "mean":sum / totals.measured as f64});
    row["volumes"] = json!({
        "changed_area_m2": totals.changed as f64 * area,
        "fill_m3": totals.fill_m3, "cut_m3": totals.cut_m3, "net_m3":totals.net_m3()
    });
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Cell::{Lost, Measured as M, Missing, New};

    #[test]
    fn partial_coverage_and_a_tie() -> Result<()> {
        let row = summarize(&[New, Lost, Missing, M(1.), M(-2.), M(0.)], 100., 1.)?;
        assert_eq!(row["inside_area_m2"], 600.);
        assert_eq!(row["measured_area_m2"], 300.);
        assert_eq!(row["excluded_area_m2"], 300.);
        assert_eq!(
            row["difference_m"],
            json!({"min":-2.0,"max":1.0,"mean":-1./3.})
        );
        assert_eq!(row["volumes"]["net_m3"], -200.);
        assert_eq!(row["volumes"]["changed_area_m2"], 100.);
        assert_eq!(summarize(&[M(0.)], 100., 0.)?["volumes"]["net_m3"], 0.);
        let gaps = summarize(&[New, Lost], 100., 0.)?;
        assert_eq!(gaps["status"], "no_shared_coverage");
        assert_eq!(gaps["volumes"], Value::Null);
        assert_eq!(gaps["lost_area_m2"], 100.);
        assert_eq!(summarize(&[], 100., 0.)?["status"], "no_centres");
        Ok(())
    }

    #[test]
    fn centres_on_both_sides_of_the_date_line_share_one_site() -> Result<()> {
        let grid = MosaicGrid::new(32660, [10., 0., 833960., 0., -10., 100.], [1, 4])?;
        let points = centres(&grid)?;
        let sites = geometry::parse(
            br#"{"type":"FeatureCollection","features":[
            {"type":"Feature","id":"dock","properties":null,
             "geometry":{"type":"Polygon","coordinates":[[
             [179.99992,0],[-179.99992,0],[-179.99992,0.001],[179.99992,0.001],[179.99992,0]]]}}
        ]}"#,
            geometry::Kind::Sites,
        )?;
        assert_eq!(
            points
                .into_iter()
                .map(|(lon, lat)| sites[0].contains(lon, lat))
                .collect::<Vec<_>>(),
            [false, true, true, false]
        );
        Ok(())
    }
}
