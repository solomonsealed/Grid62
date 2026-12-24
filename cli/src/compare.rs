//! Compare two immutable snapshots of one local elevation layer.

pub(crate) mod qgis;

use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::Path,
};

use grid62::{Level, MosaicGrid, MosaicPlan, SnapshotId, Zone};
use proj4rs::{Proj, adaptors::transform_xy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Result, common::Comparison, layer, open, raster, regions, sites::Masks, totals};

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const REQUEST_FILE: &str = "request.json";

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Threshold {
    metres: f64,
    source: String,
}

impl Default for Threshold {
    fn default() -> Self {
        Self {
            metres: 0.,
            source: "default, all nonzero differences".into(),
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    epsg: u32,
    west: f64,
    north: f64,
    cell_size_m: f64,
    rows: usize,
    cols: usize,
    before_date: Option<String>,
    after_date: Option<String>,
    vertical_reference: Option<String>,
    alignment: Option<String>,
    #[serde(default)]
    threshold: Threshold,
    #[serde(default)]
    sensitivity: Vec<Threshold>,
}

impl Request {
    fn load(path: &str) -> Result<(Self, Vec<u8>)> {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_REQUEST_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err("comparison request exceeds 64 KiB".into());
        }
        Ok((serde_json::from_slice(&bytes)?, bytes))
    }

    fn save_replay(&self, dir: &Path, input: &[u8], manifest: &mut Value) -> Result<()> {
        // Keep equivalent requests stable across formatting changes. Explicit
        // defaults may exceed the byte limit, and numbers must round-trip.
        let compact = serde_json::to_vec(self)?;
        let replay = if compact.len() <= MAX_REQUEST_BYTES
            && serde_json::from_slice::<Self>(&compact).is_ok_and(|copy| copy == *self)
        {
            compact.as_slice()
        } else {
            input
        };
        File::create_new(dir.join(REQUEST_FILE))?.write_all(replay)?;
        manifest["request_file"] = json!(REQUEST_FILE);
        manifest["files"]
            .as_array_mut()
            .ok_or("missing comparison file inventory")?
            .push(json!(REQUEST_FILE));
        Ok(())
    }

    pub(crate) fn grid(&self) -> Result<MosaicGrid> {
        if self
            .rows
            .checked_mul(self.cols)
            .is_none_or(|n| n == 0 || n > MosaicPlan::MAX_CELLS)
        {
            return Err("choose a comparison grid with 1 to 65536 cells".into());
        }
        if self.sensitivity.len() > 32 {
            return Err("provide at most 32 sensitivity thresholds".into());
        }
        for t in std::iter::once(&self.threshold).chain(&self.sensitivity) {
            if !t.metres.is_finite() || t.metres < 0. || t.source.trim().is_empty() {
                return Err("each threshold needs finite non-negative metres and a source".into());
            }
        }
        for text in [
            &self.before_date,
            &self.after_date,
            &self.vertical_reference,
            &self.alignment,
        ]
        .into_iter()
        .flatten()
        {
            if text.trim().is_empty() {
                return Err("omit unknown dates, vertical reference or alignment".into());
            }
        }
        // Allow a site to extend across a zone edge. Restrict the report to
        // conventional UTM coordinates, including false northing in the south.
        let (low, high) = match self.epsg {
            32601..=32660 => (0., 9_400_000.),
            32701..=32760 => (1_000_000., 10_000_000.),
            _ => return Err("comparison requires a WGS 84 UTM EPSG code".into()),
        };
        let d = self.cell_size_m;
        if d <= 0.
            || self.west + d == self.west
            || self.north - d == self.north
            || self.west < 100_000.
            || self.west + self.cols as f64 * d > 900_000.
            || self.north > high
            || self.north - self.rows as f64 * d < low
        {
            return Err("check UTM bounds, hemisphere and positive cell size in metres".into());
        }
        // The most poleward point is on the edge nearest the pole, as
        // close as possible to the central meridian.
        let x = 500_000_f64.clamp(self.west, self.west + self.cols as f64 * d);
        let y = if self.epsg < 32700 {
            self.north
        } else {
            self.north - self.rows as f64 * d
        };
        let geographic = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
        let (_, lat) = transform_xy(&regions::utm(self.epsg)?, &geographic, x, y)?;
        if !(-80.0..=84.0).contains(&lat.to_degrees()) {
            return Err("comparison extends outside the UTM latitude range".into());
        }
        Ok(MosaicGrid::new(
            self.epsg,
            [d, 0., self.west, 0., -d, self.north],
            [self.rows, self.cols],
        )?)
    }

    // Whether the output cell at a centre is a plain copy of a native cell. That
    // takes the native cell size, edges at whole multiples of it and a centre whose
    // primary zone is the zone of the grid. The cells of two zones do not line up.
    fn copies(&self, level: Level, (lon, lat): (f64, f64)) -> bool {
        let size = level.metres();
        let shift = |edge: f64| (edge - (edge / size).round() * size).abs();
        let stretch = (self.cell_size_m - size).abs() * self.rows.max(self.cols) as f64;
        // Ignore the rounding of a corner or a cell size that a script computed.
        shift(self.west).max(shift(self.north)) + stretch < 1e-6
            && Zone::at(lon, lat).is_ok_and(|zone| u32::from(zone.id()) == self.epsg % 100)
    }

    // What to check before relying on a report, always in this order. The entries
    // need the request and totals, never single cells.
    fn diagnostics(
        &self,
        manifest: &Value,
        area: f64,
        excluded: [usize; 2],
        resampled: usize,
    ) -> Vec<Value> {
        let mut entries = Vec::new();
        if self.vertical_reference.is_none() {
            entries.push(diagnostic(
                "vertical_reference.unknown",
                "The request names no vertical reference. Check that both surveys use the same one.",
                json!({}),
            ));
        }
        if self.alignment.is_none() {
            entries.push(diagnostic(
                "alignment.unverified",
                "The request does not say how the surveys were aligned. Check them on stable ground.",
                json!({}),
            ));
        }
        for (survey, cells) in ["before", "after"].into_iter().zip(excluded) {
            if cells > 0 {
                entries.push(diagnostic(
                    "coverage.retained",
                    &format!("The {survey} snapshot has stored heights outside its footprint. The comparison leaves them out."),
                    json!({"survey": survey, "cells": cells, "area_m2": cells as f64 * area}),
                ));
            }
        }
        if resampled > 0 {
            entries.push(diagnostic(
                "sampling.resampled",
                "Some output cells differ from the native cells in size or position. They use the nearest one.",
                json!({
                    "cells": resampled, "area_m2": resampled as f64 * area,
                    "native": manifest["native"], "grid": manifest["grid"], "sampling": manifest["sampling"]
                }),
            ));
        }
        entries
    }

    pub(crate) fn manifest(&self, survey: &Comparison, name: &str, level: Level) -> Value {
        // Existing readers rely on this text. New findings go into `diagnostics`.
        let warning = if self.vertical_reference.is_none() || self.alignment.is_none() {
            "Unknown vertical reference or alignment. Verify both before interpreting surface differences."
        } else {
            "Vertical reference and alignment supplied by caller. Grid62 has not verified either."
        };
        json!({
            "before": survey.before.to_string(), "after": survey.after.to_string(),
            "layer": name, "native": level.to_string(), "units": "m",
            "request": self, "warning": warning,
            "grid": {"epsg": survey.grid.epsg(), "transform": survey.grid.transform(), "shape": survey.grid.shape()},
            "sampling": "nearest native cell in the primary zone at each output centre",
            "difference": "after minus before in metres, float64 for statistics, float32 for change.tif",
            "coverage": {"0":"measured in both", "1":"new", "2":"lost", "3":"missing in both"},
            "files": ["change.tif", "coverage.tif", "regions.geojson", "volume.json"]
        })
    }

    pub(crate) fn threshold(&self) -> f64 {
        self.threshold.metres
    }

    pub(crate) fn volumes(&self, survey: &Comparison) -> Result<Value> {
        self.volume_rows(survey, false)
    }

    fn volume_rows(&self, survey: &Comparison, has_footprints: bool) -> Result<Value> {
        let area = survey.cell_area();
        let row = |t: &Threshold| -> Result<Value> {
            let totals = if has_footprints {
                totals::accumulate(&survey.cells, area, t.metres)?
            } else {
                totals::integrate(&survey.cells, area, t.metres)?
            };
            let mut report = totals.report(area, t.metres);
            if has_footprints {
                report["status"] = json!(if totals.measured == 0 {
                    "no_shared_coverage"
                } else {
                    "measured"
                });
            }
            report["threshold_source"] = json!(t.source);
            Ok(report)
        };
        let sensitivity = self
            .sensitivity
            .iter()
            .map(row)
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "rule": {"test": "abs(after_m - before_m) > threshold_m", "contribution_m3": "(after_m - before_m) * cell_area_m2", "missing": "exclude"},
            "raw": row(&Threshold::default())?,
            "selected": row(&self.threshold)?,
            "sensitivity": sensitivity
        }))
    }
}

// Scripts match on the code and read the facts. The message is for people.
pub(crate) fn diagnostic(code: &str, message: &str, facts: Value) -> Value {
    json!({"code": code, "message": message, "facts": facts})
}

pub(crate) fn save(path: &Path, value: &Value) -> Result<()> {
    let mut file = BufWriter::new(File::create_new(path)?);
    serde_json::to_writer_pretty(&mut file, value)?;
    writeln!(file)?;
    file.flush()?;
    Ok(())
}

fn parse_options(mut args: &[&str], grid: &MosaicGrid) -> Result<(Masks, bool)> {
    let mut masks = Masks::default();
    let mut qgis = false;
    while !args.is_empty() {
        match args {
            ["--qgis", rest @ ..] => {
                if qgis {
                    return Err("duplicate option --qgis".into());
                }
                qgis = true;
                args = rest;
            }
            [flag, path, rest @ ..] => {
                masks.load(flag, path, grid)?;
                args = rest;
            }
            _ => return Err(crate::USAGE.into()),
        }
    }
    Ok((masks, qgis))
}

pub async fn run(
    dir: &str,
    name: &str,
    before: SnapshotId,
    after: SnapshotId,
    request: &str,
    output: &Path,
    options: &[&str],
) -> Result<Value> {
    let (request, input) = Request::load(request)?;
    let grid = request.grid()?;
    if output.try_exists()? {
        return Err("choose a new output directory".into());
    }
    let (mut masks, with_qgis) = parse_options(options, &grid)?;
    let world = open(dir).await?;
    let (level, units) = layer(&world, &before, name).await?;
    let (other_level, other_units) = layer(&world, &after, name).await?;
    if units != "m" || other_units != "m" || level != other_level {
        return Err("both snapshots need the same native cell size and units m".into());
    }

    let mut resampled = 0;
    let survey =
        Comparison::sample_with(&world, name, level, before, after, grid, |point, a, b| {
            resampled += usize::from(!request.copies(level, point));
            masks.filter(point, a, b)
        })
        .await?;
    let mut volumes = request.volume_rows(&survey, masks.has_footprints())?;
    let mut manifest = request.manifest(&survey, name, level);
    manifest["diagnostics"] = request
        .diagnostics(&manifest, survey.cell_area(), masks.excluded(), resampled)
        .into();
    eprintln!("{}", manifest["warning"].as_str().unwrap());
    // Atomically reserve a new directory even if another writer raced us.
    // Leave any incomplete files for diagnosis. The manifest is written last.
    fs::create_dir(output)?;
    request.save_replay(output, &input, &mut manifest)?;
    raster::write(output, &survey)?;
    if with_qgis {
        qgis::write(output, &request, &survey.cells, &mut manifest)?;
    }
    masks.write(output, &survey, request.threshold(), &mut manifest)?;
    let mut out = BufWriter::new(File::create_new(output.join("regions.geojson"))?);
    regions::export(
        &survey.grid,
        &survey.cells,
        survey.cell_area(),
        request.threshold.metres,
        &mut io::sink(),
        &mut out,
        &manifest,
    )?;
    out.flush()?;
    volumes["comparison"] = manifest.clone();
    save(&output.join("volume.json"), &volumes)?;
    save(&output.join("manifest.json"), &manifest)?;
    let mut summary = json!({
        "before": manifest["before"], "after": manifest["after"], "output": output,
        "net_m3": volumes["selected"]["net_m3"], "measured_area_m2": volumes["selected"]["measured_area_m2"],
        "diagnostics": manifest["diagnostics"]
    });
    if masks.has_footprints() {
        summary["observations"] = manifest["observations"].clone();
        summary["status"] = volumes["selected"]["status"].clone();
        summary["excluded_area_m2"] = volumes["selected"]["excluded_area_m2"].clone();
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid62::Window;

    #[test]
    fn a_plain_copy_has_the_corners_of_the_native_cell_at_its_centre() -> Result<()> {
        for case @ (epsg, west, north, size, level, resampled) in [
            (32632, 500_000., 300., 10., Level::M10, 0),
            (32732, 500_000.3, 9_999_999.9, 0.1, Level::Cm10, 0),
            // Computed values that miss 816,136.7 and 0.1 by their rounding.
            (32632, 810_878.9 + 52_578. * 0.1, 300., 0.1, Level::Cm10, 0),
            (32632, 816_136.7, 300., 0.3 - 0.2, Level::Cm10, 0),
            // Half of each grid lies in the next zone, at 12°E and at 180°.
            (32632, 833_820., 300., 10., Level::M10, 320),
            (32633, 165_860., 300., 10., Level::M10, 320),
            (32760, 833_820., 9_999_910., 10., Level::M10, 320),
            // Coarser, finer, and shifted to the east or to the south.
            (32632, 500_000., 400., 20., Level::M10, 640),
            (32632, 500_000., 300., 5., Level::M10, 640),
            (32632, 500_005., 300., 10., Level::M10, 640),
            (32632, 500_000., 299.9, 10., Level::M10, 640),
            // Ten micrometres are more than rounding.
            (32632, 500_000.000_01, 300., 0.1, Level::Cm10, 640),
        ] {
            let request: Request = serde_json::from_value(json!({
                "epsg": epsg, "west": west, "north": north, "cell_size_m": size,
                "rows": 20, "cols": 32
            }))?;
            let false_northing = if epsg > 32700 { 1e7 } else { 0. };
            let mut count = 0;
            for (i, &(lon, lat)) in request.grid()?.plan(level)?.centres().iter().enumerate() {
                let native = Window::at_point(lon, lat, level)?;
                let [side, _, x, _, _, y] = native.transform();
                let (col, row) = ((i % 32) as f64, (i / 32) as f64);
                let same = u32::from(native.zone().id()) == epsg % 100
                    && [0., 1.].iter().all(|corner| {
                        let dx = x + corner * side - (west + (col + corner) * size);
                        let dy =
                            y - corner * side + false_northing - (north - (row + corner) * size);
                        dx.abs().max(dy.abs()) < 1e-6
                    });
                assert_eq!(
                    request.copies(level, (lon, lat)),
                    same,
                    "{case:?}, cell {i}"
                );
                count += usize::from(!same);
            }
            assert_eq!(count, resampled, "{case:?}");
        }
        // Half a micrometre too much per cell adds up to 2 cm over 40,000 cells.
        for (rows, cols) in [(1, 40_000), (40_000, 1)] {
            let request: Request = serde_json::from_value(json!({
                "epsg": 32632, "west": 500_000, "north": 5_000, "cell_size_m": 0.1 + 5e-7,
                "rows": rows, "cols": cols
            }))?;
            let centre = request.grid()?.plan(Level::Cm10)?.centres()[0];
            assert!(!request.copies(Level::Cm10, centre), "{rows} x {cols}");
        }
        Ok(())
    }
}
