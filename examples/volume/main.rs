//! Cut and fill on the common projected grid from the terrain example.

#[path = "../terrain/common.rs"]
mod common;

use std::{env, io::Write, path::Path};

use common::Cell;
use serde_json::json;

const HELP: &str = "volume <survey-dir> [threshold-metres]
Use the directory created by the terrain example. Count changes whose magnitude
exceeds the threshold (default 0 m). Writes JSON to stdout and a summary to stderr.";

fn threshold(text: &str) -> Result<f64, &'static str> {
    text.parse::<f64>()
        .ok()
        .filter(|m| m.is_finite() && *m >= 0.)
        .ok_or("expected a finite, non-negative threshold in metres")
}

#[derive(Default)]
struct Totals {
    fill_m3: f64,
    cut_m3: f64,
    measured: usize,
    changed: usize,
    new: usize,
    lost: usize,
    missing: usize,
}

impl Totals {
    fn net_m3(&self) -> f64 {
        self.fill_m3 - self.cut_m3
    }

    fn excluded(&self) -> usize {
        self.new + self.lost + self.missing
    }
}

// Each input cell represents one projected location, even in a UTM overlap.
fn integrate(cells: &[Cell], area: f64, threshold_m: f64) -> Result<Totals, &'static str> {
    let mut totals = Totals::default();
    for &cell in cells {
        match cell {
            Cell::Measured(dz) => {
                if !dz.is_finite() {
                    return Err("expected a finite height difference");
                }
                totals.measured += 1;
                if dz.abs() <= threshold_m {
                    continue;
                }
                totals.changed += 1;
                if dz > 0. {
                    totals.fill_m3 += dz * area;
                } else {
                    totals.cut_m3 += -dz * area;
                }
            }
            Cell::New => totals.new += 1,
            Cell::Lost => totals.lost += 1,
            Cell::Missing => totals.missing += 1,
        }
    }
    if totals.measured == 0 {
        return Err("the surveys have no shared measurements");
    }
    Ok(totals)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (dir, threshold_m) = match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        [dir] => (dir, 0.),
        [dir, value] => (dir, threshold(value.to_str().ok_or(HELP)?)?),
        _ => return Err(HELP.into()),
    };

    let survey = common::read(Path::new(dir)).await?;
    let area = survey.cell_area();
    let totals = integrate(&survey.cells, area, threshold_m)?;
    let measured = totals.measured as f64 * area;
    let excluded = totals.excluded() as f64 * area;
    let net = totals.net_m3();
    eprintln!("Survey {} → {}", survey.before, survey.after);
    let [rows, cols] = survey.grid.shape();
    eprintln!(
        "{rows} × {cols} cells in EPSG:{}, {area} m² per cell",
        survey.grid.epsg()
    );
    eprintln!("Measured {measured} m², excluded {excluded} m², count |Δh| > {threshold_m} m");
    eprintln!(
        "Fill {} m³, cut {} m³, net {net:+} m³",
        totals.fill_m3, totals.cut_m3
    );

    let report = json!({
        "comparison": survey.metadata(),
        "area_method": "absolute determinant of the projected grid transform",
        "cell_area_m2": area,
        "total_area_m2": survey.cells.len() as f64 * area,
        "measured_area_m2": measured,
        "excluded_area_m2": excluded,
        "new_area_m2": totals.new as f64 * area,
        "lost_area_m2": totals.lost as f64 * area,
        "missing_both_area_m2": totals.missing as f64 * area,
        "changed_area_m2": totals.changed as f64 * area,
        "threshold_m": threshold_m,
        "rule": "absolute height difference > threshold, fill for rises, cut for drops, net = fill - cut",
        "fill_m3": totals.fill_m3,
        "cut_m3": totals.cut_m3,
        "net_m3": net,
    });
    let mut out = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, &report)?;
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cell::*, integrate, threshold};

    #[test]
    fn cut_and_fill_exchange_when_reversing_the_surveys() {
        let cells = [
            Measured(2.),
            Measured(-1.),
            Measured(0.),
            New,
            Lost,
            Missing,
        ];
        let forward = integrate(&cells, 100., 0.).unwrap();
        assert_eq!(forward.fill_m3, 200.);
        assert_eq!(forward.cut_m3, 100.);
        assert_eq!(forward.net_m3(), 100.);
        assert_eq!(forward.measured, 3);
        assert_eq!(forward.changed, 2);
        assert_eq!(forward.excluded(), 3);

        let reverse = [
            Measured(-2.),
            Measured(1.),
            Measured(0.),
            Lost,
            New,
            Missing,
        ];
        let back = integrate(&reverse, 100., 0.).unwrap();
        assert_eq!(back.fill_m3, forward.cut_m3);
        assert_eq!(back.cut_m3, forward.fill_m3);
        assert_eq!(back.net_m3(), -forward.net_m3());
    }

    #[test]
    fn threshold_is_strict_and_keeps_the_full_detected_height() {
        let cells = [Measured(0.5), Measured(-0.5), Measured(1.), Measured(-2.)];
        let totals = integrate(&cells, 100., threshold("0.5").unwrap()).unwrap();
        assert_eq!(totals.measured, 4);
        assert_eq!(totals.changed, 2);
        assert_eq!(totals.fill_m3, 100.);
        assert_eq!(totals.cut_m3, 200.);
        for invalid in ["-1", "NaN", "inf", "five"] {
            assert!(threshold(invalid).is_err());
        }
    }

    #[test]
    fn no_shared_coverage_is_distinct_from_zero_change() {
        assert!(integrate(&[Lost, New, Missing], 100., 0.).is_err());
        assert!(integrate(&[Measured(f64::INFINITY)], 100., 0.).is_err());
        let same = integrate(&[Measured(0.)], 100., 0.).unwrap();
        assert_eq!(same.measured, 1);
        assert_eq!(same.net_m3(), 0.);
    }
}
