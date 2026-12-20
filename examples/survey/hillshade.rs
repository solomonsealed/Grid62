//! North-up shaded relief with a separate colour for missing cells.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

// Use a one-sided difference at the edge of a survey or a gap in coverage.
fn slope(before: f64, centre: f64, after: f64, step: f64) -> f64 {
    match (before.is_finite(), after.is_finite()) {
        (true, true) => (after - before) / (2.0 * step),
        (true, false) => (centre - before) / step,
        (false, true) => (after - centre) / step,
        (false, false) => 0.0,
    }
}

fn blend(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn shade(height: f64, east: f64, south: f64) -> [u8; 3] {
    // Dot the unit surface normal with light from the northwest, 45° above the horizon.
    let light = (std::f64::consts::FRAC_1_SQRT_2 + 0.5 * (east + south))
        / (1.0 + east * east + south * south).sqrt();
    let teal = [46., 180., 174.];
    let colour = if height < 0.5 {
        blend([22., 75., 119.], teal, 2.0 * height)
    } else {
        blend(teal, [255., 245., 210.], 2.0 * height - 1.0)
    };
    let brightness = 0.12 + 0.88 * light.max(0.0).powi(2);
    blend([8., 18., 36.], colour, brightness).map(|v| v.round() as u8)
}

/// Write a binary PPM, using horizontal and vertical cell spacing in metres.
pub(super) fn render(
    path: &Path,
    cells: &[f32],
    [rows, cols]: [usize; 2],
    spacing_m: [f64; 2],
) -> io::Result<()> {
    if cells.is_empty()
        || rows.checked_mul(cols) != Some(cells.len())
        || spacing_m.iter().any(|s| !s.is_finite() || *s <= 0.0)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (low, high) = cells
        .iter()
        .copied()
        .filter(|z| z.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), z| {
            (lo.min(z.into()), hi.max(z.into()))
        });
    let span = (high - low).max(1.0);
    let mut out = BufWriter::new(File::create(path)?);
    writeln!(out, "P6\n{cols} {rows}\n255")?;
    for (i, &z) in cells.iter().enumerate() {
        if !z.is_finite() {
            out.write_all(&[7, 11, 20])?;
            continue;
        }
        let z = f64::from(z);
        let (row, col) = (i / cols, i % cols);
        let west = if col > 0 { cells[i - 1] } else { f32::NAN };
        let east = if col + 1 < cols {
            cells[i + 1]
        } else {
            f32::NAN
        };
        let north = if row > 0 { cells[i - cols] } else { f32::NAN };
        let south = if row + 1 < rows {
            cells[i + cols]
        } else {
            f32::NAN
        };
        let dx = slope(west.into(), z, east.into(), spacing_m[0]);
        let dy = slope(north.into(), z, south.into(), spacing_m[1]);
        out.write_all(&shade((z - low) / span, dx, dy))?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn northwest_facing_slopes_are_brighter() {
        let flat = shade(0.5, 0.0, 0.0);
        assert!(shade(0.5, 0.5, 0.5)[1] > flat[1]);
        assert!(shade(0.5, -0.5, -0.5)[1] < flat[1]);
    }

    #[test]
    fn gaps_do_not_create_cliffs() {
        assert_eq!(slope(f64::NAN, 100., 110., 20.), 0.5);
        assert_eq!(slope(90., 100., f64::NAN, 20.), 0.5);
        assert_eq!(slope(f64::NAN, 100., f64::NAN, 20.), 0.);
    }
}
