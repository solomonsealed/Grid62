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
    if totals.measured == 0 {
        return Err("the surveys have no shared measurements");
    }
    Ok(totals)
}

impl Totals {
    pub fn report(&self, area: f64, threshold_m: f64) -> Value {
        json!({
            "area_method": "absolute determinant of the projected grid transform",
            "cell_area_m2": area,
            "total_area_m2": (self.measured + self.excluded()) as f64 * area,
            "measured_area_m2": self.measured as f64 * area,
            "excluded_area_m2": self.excluded() as f64 * area,
            "new_area_m2": self.new as f64 * area,
            "lost_area_m2": self.lost as f64 * area,
            "missing_both_area_m2": self.missing as f64 * area,
            "changed_area_m2": self.changed as f64 * area,
            "threshold_m": threshold_m,
            "rule": "absolute height difference > threshold, fill for rises, cut for drops, net = fill - cut",
            "fill_m3": self.fill_m3,
            "cut_m3": self.cut_m3,
            "net_m3": self.net_m3(),
        })
    }
}
