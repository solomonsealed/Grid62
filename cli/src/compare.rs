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

use crate::{
    Result,
    common::{Cell, Comparison, visit_pairs},
    layer, open, raster, regions,
    sites::Masks,
    totals::Totals,
};

const MAX_REQUEST_BYTES: usize = 64 * 1024;
// 512 x 512 cells, for example. By default GDAL opens about 127,000 regions in one GeoJSON file.
// A larger report could have more, since noise makes up to one for every four cells.
const MAX_CELLS: usize = 4 * MosaicPlan::MAX_CELLS;
const REQUEST_FILE: &str = "request.json";

#[derive(Clone, Deserialize, Serialize, PartialEq)]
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
            .is_none_or(|n| n == 0 || n > MAX_CELLS)
        {
            return Err(format!("choose a comparison grid with 1 to {MAX_CELLS} cells").into());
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

    pub(crate) fn volumes(&self, area: f64) -> Volumes {
        let rows = [Threshold::default(), self.threshold.clone()]
            .into_iter()
            .chain(self.sensitivity.iter().cloned())
            .map(|threshold| (threshold, Totals::default()))
            .collect();
        Volumes { area, rows }
    }
}

/// Cut and fill at each threshold of a request, added up cell by cell.
pub(crate) struct Volumes {
    area: f64,
    // All differences, then the selected threshold and the sensitivity values.
    rows: Vec<(Threshold, Totals)>,
}

impl Volumes {
    pub(crate) fn add(&mut self, cell: Cell) -> Result<()> {
        for (threshold, totals) in &mut self.rows {
            totals.add(cell, self.area, threshold.metres)?;
        }
        Ok(())
    }

    pub(crate) fn report(&self, has_footprints: bool) -> Result<Value> {
        let mut rows = Vec::new();
        for (threshold, totals) in &self.rows {
            let mut row = totals.report(self.area, threshold.metres);
            if has_footprints {
                row["status"] = json!(if totals.measured == 0 {
                    "no_shared_coverage"
                } else {
                    "measured"
                });
            } else if totals.measured == 0 {
                return Err("the surveys have no shared measurements".into());
            }
            row["threshold_source"] = json!(threshold.source);
            rows.push(row);
        }
        Ok(json!({
            "rule": {"test": "abs(after_m - before_m) > threshold_m", "contribution_m3": "(after_m - before_m) * cell_area_m2", "missing": "exclude"},
            "raw": rows[0],
            "selected": rows[1],
            "sensitivity": rows[2..]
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
    [before, after]: [SnapshotId; 2],
    request: &str,
    output: &Path,
    options: &[&str],
    tile_cells: usize,
) -> Result<Value> {
    let (request, input) =
        Request::load(request).map_err(|e| format!("cannot read request {request:?} ({e})"))?;
    let grid = request.grid()?;
    if output.exists() {
        return Err(format!("{output:?} exists, choose a new output directory").into());
    }
    let (mut masks, with_qgis) = parse_options(options, &grid)?;
    let world = open(dir).await?;
    let views = tokio::try_join!(world.at(&before), world.at(&after))?;
    let (level, units) = layer(&views.0, name).await?;
    let (other_level, other_units) = layer(&views.1, name).await?;
    if units != "m" || other_units != "m" || level != other_level {
        return Err("both snapshots need the same native cell size and units m".into());
    }

    let views = [&views.0, &views.1];
    // Regions can span the whole grid, so finding them needs every cell. The
    // rasters come from the same cells.
    let cells = Vec::new();
    let mut survey = Comparison {
        before,
        after,
        grid,
        cells,
    };
    let area = survey.cell_area();
    let mut volumes = request.volumes(area);
    let mut resampled = 0;
    visit_pairs(
        views,
        name,
        level,
        &survey.grid,
        tile_cells,
        |centre, a, b| {
            resampled += usize::from(!request.copies(level, centre));
            let (a, b) = masks.filter(centre, a, b);
            let cell = Cell::difference(a, b)?;
            masks.count(centre, cell, area, request.threshold())?;
            volumes.add(cell)?;
            survey.cells.push(cell);
            Ok(())
        },
    )
    .await?;
    let mut volumes = volumes.report(masks.has_footprints())?;
    let mut manifest = request.manifest(&survey, name, level);
    manifest["diagnostics"] = request
        .diagnostics(&manifest, area, masks.excluded(), resampled)
        .into();
    eprintln!("{}", manifest["warning"].as_str().unwrap());
    // Both surveys have been read, so a cancelled read leaves no directory.
    // Atomically reserve a new one even if another writer raced us. Leave any
    // incomplete files for diagnosis. The manifest is written last.
    fs::create_dir(output)
        .map_err(|e| format!("cannot create {output:?} ({e}), choose a new output directory"))?;
    request.save_replay(output, &input, &mut manifest)?;
    raster::write(output, &survey)?;
    if with_qgis {
        qgis::write(output, &request, &survey.cells, &mut manifest)?;
    }
    masks.write(output, area, request.threshold(), &mut manifest)?;
    let mut out = BufWriter::new(File::create_new(output.join("regions.geojson"))?);
    regions::export(
        &survey.grid,
        &survey.cells,
        area,
        request.threshold.metres,
        &mut io::sink(),
        &mut out,
        &manifest,
    )?;
    out.flush()?;
    volumes["comparison"] = manifest.clone();
    save(&output.join("volume.json"), &volumes)?;
    // Stopped in the middle of this, the report must not look complete.
    let unfinished = output.join("manifest.json.part");
    save(&unfinished, &manifest)?;
    fs::rename(unfinished, output.join("manifest.json"))?;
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
    use std::{
        collections::BTreeMap,
        env,
        future::poll_fn,
        path::PathBuf,
        pin::{Pin, pin},
        process,
        sync::mpsc,
        task::{Context, Poll},
    };

    use super::*;
    use crate::{common::TILE_CELLS, fixture, storage};
    use grid62::{Window, World};
    use tokio::{runtime::Builder, task::spawn_blocking};

    const GRID: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/demo/grid.json");
    // A pad with a hole on both sides of 12°E, and two corners of the grid.
    const SITES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/sites.geojson");

    // The two surveys of the terrain example in a local repository.
    struct Site {
        dir: PathBuf,
        repo: String,
        world: World,
        ids: [SnapshotId; 2],
    }

    impl Site {
        async fn new(name: &str) -> Result<Self> {
            let dir = env::temp_dir().join(format!("grid62-{name}-{}", process::id()));
            fs::create_dir(&dir)?;
            let repo = dir.join("repo").into_os_string().into_string().unwrap();
            let world = storage::create(&repo).await?;
            let grid = Request::load(GRID)?.0.grid()?;
            let (before, after) = fixture::surveys(&world, "elevation", Level::M10, &grid).await?;
            Ok(Self {
                dir,
                repo,
                world,
                ids: [before, after],
            })
        }

        async fn compare(
            &self,
            request: &str,
            output: &str,
            options: &[&str],
            tile: usize,
        ) -> Result<Value> {
            let (repo, ids) = (&self.repo, self.ids.clone());
            let output = self.dir.join(output);
            run(repo, "elevation", ids, request, &output, options, tile).await
        }

        fn files(&self, report: &str) -> Result<BTreeMap<String, Vec<u8>>> {
            fs::read_dir(self.dir.join(report))?
                .map(|entry| {
                    let entry = entry?;
                    let name = entry.file_name().into_string().unwrap();
                    Ok((name, fs::read(entry.path())?))
                })
                .collect()
        }
    }

    impl Drop for Site {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn tiles_give_the_same_files_as_one_plan() -> Result<()> {
        let mut site = Site::new("tiles").await?;
        let dir = site.dir.clone();
        let save = |name: &str, value: Value| -> Result<String> {
            fs::write(dir.join(name), value.to_string())?;
            Ok(dir.join(name).into_os_string().into_string().unwrap())
        };
        // The area of these cells is not a round number, so the last digits of
        // each sum depend on the order.
        let mut uneven: Value = serde_json::from_slice(&fs::read(GRID)?)?;
        uneven["cell_size_m"] = json!(7.3);
        uneven["rows"] = json!(27);
        uneven["cols"] = json!(43);
        let uneven = &save("uneven.json", uneven)?;
        let footprint = |name: &str, [w, e]: [f64; 2]| {
            let ring = json!([[w, 0], [e, 0], [e, 0.01], [w, 0.01], [w, 0]]);
            save(name, json!({"type": "Polygon", "coordinates": [ring]}))
        };
        let west = &footprint("west.geojson", [11.9, 12.])?;
        let east = &footprint("east.geojson", [12.001, 12.1])?;
        let cases = [
            (GRID, vec!["--sites", SITES], Value::Null),
            (uneven, vec!["--qgis", "--sites", SITES], Value::Null),
            (
                uneven,
                vec!["--after-footprint", SITES, "--sites", SITES],
                json!("measured"),
            ),
            (
                GRID,
                vec!["--before-footprint", west, "--after-footprint", east],
                json!("no_shared_coverage"),
            ),
        ];
        for (i, (request, options, status)) in cases.iter().enumerate() {
            let whole = format!("report-{i}");
            let summary = site.compare(request, &whole, options, TILE_CELLS).await?;
            assert_eq!(summary["status"], *status);
            // Parts of a row, then a few rows at a time.
            for tile in [20, 100] {
                let tiled = format!("report-{i}-{tile}");
                site.compare(request, &tiled, options, tile).await?;
                assert!(site.files(&tiled)? == site.files(&whole)?, "{tiled}");
            }
        }
        // The documented results of the terrain example and its sites.
        let read = |name: &str| -> Result<Value> {
            Ok(serde_json::from_slice(&site.files("report-0-20")?[name])?)
        };
        let volume = read("volume.json")?;
        let raw = &volume["raw"];
        assert_eq!([&raw["fill_m3"], &raw["cut_m3"]], [11_300., 6_300.]);
        assert_eq!(raw["measured_area_m2"], 59_100.);
        assert_eq!(raw["excluded_area_m2"], 4_900.);
        assert_eq!(volume["selected"]["net_m3"], 4_600.);
        let [pad, corners] = [0, 1].map(|i| read("sites.json").unwrap()["sites"][i].clone());
        assert_eq!(pad["inside_cells"], 137);
        assert_eq!(pad["volumes"]["net_m3"], 8_600.);
        assert_eq!(corners["measured_area_m2"], 1_800.);
        assert_eq!(corners["excluded_area_m2"], 3_200.);

        // The snapshot before both surveys has no heights at all.
        let repo = site.world.repository();
        site.ids[0] = repo.lookup_snapshot(&site.ids[0]).await?.parent_id.unwrap();
        for tile in [20, TILE_CELLS] {
            let error = site.compare(GRID, "none", &[], tile).await.unwrap_err();
            assert_eq!(error.to_string(), "the surveys have no shared measurements");
            assert!(!dir.join("none").exists());
        }
        Ok(())
    }

    #[tokio::test]
    async fn regions_join_across_tiles() -> Result<()> {
        let mut site = Site::new("regions").await?;
        // Up or down by 1 m, up by the threshold (=), unchanged (.) or lost ( ).
        let map = [
            "..+--....",
            "+.+.....+",
            "+.+..+.+=",
            "+++..-..+",
            "- ----...",
        ];
        let later: Vec<f32> = map
            .concat()
            .bytes()
            .map(|cell| match cell {
                b'+' => 101.,
                b'-' => 99.,
                b'=' => 100.5,
                b'.' => 100.,
                _ => f32::NAN,
            })
            .collect();
        let window = Window::new(Zone::new(32)?, Level::M10, 939_970, 73_382, 5, 9)?;
        let world = &site.world;
        let before = world.write("elevation", window, &[100.; 45]).await?;
        let after = world.write("elevation", window, &later).await?;
        site.ids = [before, after];
        let mut grid: Value = serde_json::from_slice(&fs::read(GRID)?)?;
        grid["rows"] = json!(5);
        grid["cols"] = json!(9);
        let request = site.dir.join("map.json");
        fs::write(&request, grid.to_string())?;
        let request = request.to_str().unwrap();

        site.compare(request, "whole", &["--qgis"], TILE_CELLS)
            .await?;
        // Parts of a row, single rows, and three rows above the one that joins the arms.
        for tile in [4, 9, 27] {
            let tiled = format!("tiles-{tile}");
            site.compare(request, &tiled, &["--qgis"], tile).await?;
            assert!(site.files(&tiled)? == site.files("whole")?, "{tiled}");
        }
        let map: Value = serde_json::from_slice(&site.files("whole")?["regions.geojson"])?;
        let regions = map["regions"].as_array().unwrap().iter();
        let regions: Vec<_> = regions.map(|r| json!([r["id"], r["cells"]])).collect();
        let expected = json!([
            ["gain-r0-c2", 8],
            ["loss-r0-c3", 2],
            ["gain-r1-c8", 1],
            ["gain-r2-c5", 1],
            ["gain-r2-c7", 1],
            ["loss-r3-c5", 5],
            ["gain-r3-c8", 1],
            ["loss-r4-c0", 1]
        ]);
        assert_eq!(json!(regions), expected);
        Ok(())
    }

    // Files are read on another thread. The runtime below has only one, and this keeps
    // it busy during a poll. So the command waits for each read, however quick it is.
    fn poll<T>(work: Pin<&mut impl Future<Output = T>>, cx: &mut Context) -> Poll<T> {
        let (busy, done) = mpsc::channel::<()>();
        spawn_blocking(move || done.recv());
        let result = work.poll(cx);
        drop(busy);
        result
    }

    #[test]
    fn a_cancelled_comparison_leaves_nothing_and_can_be_repeated() -> Result<()> {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()?;
        runtime.block_on(async {
            let site = Site::new("cancel").await?;
            site.compare(GRID, "expected", &[], TILE_CELLS).await?;
            // Drop the command where it waits, a bit later each time.
            for waits in 0.. {
                let mut work = pin!(site.compare(GRID, "report", &[], 320));
                let mut left = waits;
                let end = poll_fn(|cx| match poll(work.as_mut(), cx) {
                    Poll::Ready(end) => Poll::Ready(Some(end)),
                    Poll::Pending if left == 0 => Poll::Ready(None),
                    Poll::Pending => {
                        left -= 1;
                        Poll::Pending
                    }
                });
                if let Some(end) = end.await {
                    end?;
                    // Each of the two tiles waits for both surveys.
                    assert!(waits >= 4, "{waits}");
                    break;
                }
                assert!(!site.dir.join("report").exists());
            }
            assert!(site.files("report")? == site.files("expected")?);

            // Now let it finish, but save other heights on main wherever it waits.
            let window = Window::new(Zone::new(32)?, Level::M10, 939_970, 73_382, 30, 32)?;
            let mut work = pin!(site.compare(GRID, "later", &[], 320));
            let mut saves = 0;
            loop {
                let next = poll_fn(|cx| Poll::Ready(poll(work.as_mut(), cx))).await;
                if let Poll::Ready(end) = next {
                    end?;
                    break;
                }
                saves += 1;
                let heights = [saves as f32; 30 * 32];
                site.world.write("elevation", window, &heights).await?;
            }
            assert!(saves >= 4, "{saves}");
            assert!(site.files("later")? == site.files("expected")?);
            Ok(())
        })
    }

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
