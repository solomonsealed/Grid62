//! An immutable source archive small enough to include every original byte.

use grid62::{Window, Zone};
use serde_json::json;

use super::{LEVEL, Result};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Footprint {
    pub row: usize,
    pub col: usize,
    pub rows: usize,
    pub cols: usize,
}

impl Footprint {
    // These two windows have a one-to-one nearest-centre mapping ONLY for
    // this 80 × 50 m fixture at the equator. See the independent import test.
    pub fn windows(self) -> Result<[Window; 2]> {
        let window = |zone, col: usize| {
            Window::new(
                Zone::new(zone)?,
                LEVEL,
                939_990 + self.row,
                col + self.col,
                self.rows,
                self.cols,
            )
        };
        Ok([window(32, 73_394)?, window(33, 6_598)?])
    }

    pub fn index(self, row: usize, col: usize) -> Option<usize> {
        let r = row.checked_sub(self.row)?;
        let c = col.checked_sub(self.col)?;
        (r < self.rows && c < self.cols).then_some(r * self.cols + c)
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.row < other.row + other.rows
            && self.col < other.col + other.cols
            && other.row < self.row + self.rows
            && other.col < self.col + self.cols
    }
}

#[derive(Clone, Copy)]
pub(super) struct Source {
    pub flight: &'static str,
    pub revision: u8,
    pub acquired: &'static str,
    pub priority: u8,
    pub area: Footprint,
    pub samples: &'static [u8],
}

const APRIL: Source = Source {
    flight: "west",
    revision: 1,
    acquired: "2025-04-20",
    priority: 10,
    area: Footprint {
        row: 0,
        col: 0,
        rows: 4,
        cols: 6,
    },
    samples: &[
        10, 11, 12, 13, 14, 15, 20, 21, 22, 23, 24, 25, 30, 31, 32, 33, 34, 35, 40, 41, 42, 43, 44,
        255,
    ],
};

const MAY: Source = Source {
    flight: "east",
    revision: 1,
    acquired: "2025-05-04",
    priority: 20,
    area: Footprint {
        row: 1,
        col: 3,
        rows: 4,
        cols: 5,
    },
    samples: &[
        23, 255, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69,
    ],
};

const REPROCESSED: Source = Source {
    revision: 2,
    samples: &[
        23, 0, 52, 53, 255, 51, 255, 57, 58, 59, 60, 61, 255, 63, 64, 65, 66, 67, 68, 69,
    ],
    ..MAY
};

// Array indices are permanent revision keys. Never reorder or reuse one.
pub(super) const ARCHIVE: &[Source] = &[APRIL, MAY, REPROCESSED];

pub(super) fn print_catalog() -> Result<()> {
    for (key, source) in ARCHIVE.iter().enumerate() {
        let [grid, _] = source.area.windows()?;
        println!(
            "{}",
            json!({
                "key": key, "flight": source.flight, "revision": source.revision,
                "acquired": source.acquired, "priority": source.priority,
                "epsg": grid.zone().epsg(), "transform": grid.transform(),
                "shape": [grid.rows(), grid.cols()], "vertical_reference": "WGS 84 ellipsoid",
                "units": "m", "validity": "255 falls through to the next valid source",
                "content_u8_row_major": source.samples,
            })
        );
    }
    Ok(())
}
