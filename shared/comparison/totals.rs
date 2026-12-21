//! Projected cut and fill from measured cells on the comparison grid.

use crate::common::Cell;
use serde_json::{Value, json};

#[derive(Default)]
pub struct Totals {
    pub fill_m3: f64,
    pub cut_m3: f64,
    pub measured: usize,
    pub changed: usize,
    new: usize,
    lost: usize,
    missing: usize,
}

impl Totals {
    pub fn net_m3(&self) -> f64 {
        self.fill_m3 - self.cut_m3
    }

    pub fn excluded(&self) -> usize {
        self.new + self.lost + self.missing
    }
}

// Each input cell represents one projected location, even in a UTM overlap.
pub fn integrate(cells: &[Cell], area: f64, threshold_m: f64) -> Result<Totals, &'static str> {
    let totals = accumulate(cells, area, threshold_m)?;
    if totals.measured == 0 {
        return Err("the surveys have no shared measurements");
    }
    Ok(totals)
}

// An individual site or a pair of observation footprints can lack shared coverage.
pub fn accumulate(cells: &[Cell], area: f64, threshold_m: f64) -> Result<Totals, &'static str> {
    if !threshold_m.is_finite() || threshold_m < 0. {
        return Err("expected a finite, non-negative threshold in metres");
    }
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
    Ok(totals)
}

impl Totals {
    pub fn coverage(&self, area: f64) -> Value {
        json!({
            "measured_area_m2": self.measured as f64 * area,
            "excluded_area_m2": self.excluded() as f64 * area,
            "new_area_m2": self.new as f64 * area,
            "lost_area_m2": self.lost as f64 * area,
            "missing_both_area_m2": self.missing as f64 * area,
        })
    }

    pub fn report(&self, area: f64, threshold_m: f64) -> Value {
        let mut report = self.coverage(area);
        report["area_method"] = json!("absolute determinant of the projected grid transform");
        report["cell_area_m2"] = json!(area);
        report["total_area_m2"] = json!((self.measured + self.excluded()) as f64 * area);
        // No shared samples cannot establish zero change.
        let paired = self.measured > 0;
        report["changed_area_m2"] = json!(paired.then_some(self.changed as f64 * area));
        report["threshold_m"] = json!(threshold_m);
        report["rule"] = json!(
            "absolute height difference > threshold, fill for rises, cut for drops, net = fill - cut"
        );
        report["fill_m3"] = json!(paired.then_some(self.fill_m3));
        report["cut_m3"] = json!(paired.then_some(self.cut_m3));
        report["net_m3"] = json!(paired.then_some(self.net_m3()));
        report
    }
}
