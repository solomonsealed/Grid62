//! Group a synthetic elevation comparison into areas for field inspection.

#[path = "../terrain/common.rs"]
mod common;

use std::{
    env,
    io::{self, Write},
    path::Path,
};

use common::Cell;
use grid62::MosaicGrid;
use proj4rs::{Proj, adaptors::transform_xy};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Point = [f64; 2];

// Each component starts at its first row-major cell. Flood only through
// shared sides, never across a gap or a change of sign.
fn components([rows, cols]: [usize; 2], cells: &[Cell], threshold: f64) -> Vec<Vec<(usize, f64)>> {
    let mut remaining: Vec<_> = cells
        .iter()
        .map(|cell| match *cell {
            Cell::Measured(dz) if dz.abs() > threshold => dz,
            _ => 0.,
        })
        .collect();
    let mut patches = Vec::new();
    for seed in 0..remaining.len() {
        let first = remaining[seed];
        if first == 0. {
            continue;
        }
        remaining[seed] = 0.;
        let mut patch = vec![(seed, first)];
        let mut next = 0;
        while next < patch.len() {
            let index = patch[next].0;
            next += 1;
            let (r, c) = (index / cols, index % cols);
            for (row, col) in [
                (r.wrapping_sub(1), c),
                (r + 1, c),
                (r, c.wrapping_sub(1)),
                (r, c + 1),
            ] {
                if row >= rows || col >= cols {
                    continue;
                }
                let i = row * cols + col;
                if remaining[i].signum() == first.signum() && remaining[i] != 0. {
                    patch.push((i, remaining[i]));
                    remaining[i] = 0.;
                }
            }
        }
        patches.push(patch);
    }
    patches
}

// Clip each cell to the two sides of 180°. Crossing cells remain a single
// feature so splitting them for display never alters the reported area.
fn polygons(corners: [Point; 4]) -> Vec<[Vec<Point>; 1]> {
    let mut parts = Vec::new();
    for east in [false, true] {
        let mut ring = Vec::new();
        let mut prev = corners[3];
        for p in corners {
            // Interpolate from the same end on either side of a shared edge.
            let [a, b] = if prev[0] < p[0] { [prev, p] } else { [p, prev] };
            if a[0] < 180. && b[0] > 180. {
                let t = (180. - a[0]) / (b[0] - a[0]);
                ring.push([180., a[1] + t * (b[1] - a[1])]);
            }
            if p[0] == 180. || (p[0] > 180.) == east {
                ring.push(p);
            }
            prev = p;
        }
        if ring.len() >= 3 {
            if east {
                for p in &mut ring {
                    p[0] -= 360.;
                }
            }
            ring.push(ring[0]);
            parts.push([ring]);
        }
    }
    parts
}

fn export(
    grid: &MosaicGrid,
    cells: &[Cell],
    cell_area: f64,
    threshold: f64,
    table: &mut impl Write,
) -> Result<Value> {
    if !threshold.is_finite() || threshold < 0. {
        return Err("threshold must be a finite, non-negative number of metres".into());
    }
    let [dx, b, x0, d, dy, y0] = grid.transform();
    if !(32601..=32660).contains(&grid.epsg()) || dx <= 0. || dy >= 0. || b != 0. || d != 0. {
        return Err("expected a north-up northern UTM comparison".into());
    }
    let zone = grid.epsg() - 32600;
    let utm = Proj::from_proj_string(&format!("+proj=utm +zone={zone} +datum=WGS84"))?;
    let geographic = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
    let corner = |row: usize, col: usize| -> Result<Point> {
        let x = x0 + dx * col as f64;
        let y = y0 + dy * row as f64;
        let (lon, lat) = transform_xy(&utm, &geographic, x, y)?;
        // Keep neighbouring corners near the date line on the same turn.
        let mut lon = lon.to_degrees();
        if zone == 1 || zone == 60 {
            lon = lon.rem_euclid(360.);
        }
        Ok([lon, lat.to_degrees()])
    };

    let [_, cols] = grid.shape();
    let mut features = Vec::new();
    let mut regions = Vec::new();
    writeln!(table, "Synthetic surveys, |change| > {threshold} m")?;
    writeln!(
        table,
        "Region           Cells   Area m²    Min m   Mean m    Max m   West South East North (degrees)"
    )?;
    for patch in components(grid.shape(), cells, threshold) {
        let (seed, first) = patch[0];
        let direction = if first > 0. { "gain" } else { "loss" };
        let id = format!("{direction}-r{}-c{}", seed / cols, seed % cols);
        let (mut low, mut high, mut sum) = (first, first, 0.);
        let (mut west, mut south, mut east, mut north) = (360_f64, 90_f64, -180_f64, -90_f64);
        for &(index, dz) in &patch {
            let (r, c) = (index / cols, index % cols);
            let corners = [
                corner(r, c)?,
                corner(r + 1, c)?,
                corner(r + 1, c + 1)?,
                corner(r, c + 1)?,
            ];
            for [lon, lat] in corners {
                west = west.min(lon);
                east = east.max(lon);
                south = south.min(lat);
                north = north.max(lat);
            }
            low = low.min(dz);
            high = high.max(dz);
            sum += dz;
            features.push(json!({
                "type": "Feature",
                "id": index,
                "properties": {"region": id, "direction": direction, "delta_m": dz},
                "geometry": {"type": "MultiPolygon", "coordinates": polygons(corners)}
            }));
        }
        if west >= 180. {
            west -= 360.;
        }
        if east > 180. {
            east -= 360.;
        }
        let count = patch.len();
        let area = cell_area * count as f64;
        let mean = sum / count as f64;
        regions.push(json!({
            "id": id, "direction": direction, "bbox": [west, south, east, north],
            "cells": count, "area_m2": area, "min_m": low, "mean_m": mean, "max_m": high
        }));
        writeln!(
            table,
            "{id:<16} {count:>5} {area:>9.0} {low:>+8.3} {mean:>+8.3} {high:>+8.3}   {west:.7} {south:.7} {east:.7} {north:.7}"
        )?;
    }
    Ok(json!({
        "type": "FeatureCollection", "features": features, "regions": regions,
        "threshold_m": threshold, "connectivity": 4
    }))
}

const HELP: &str = "regions <survey-dir> [threshold-metres]
Use the directory created by the terrain example. Group changes whose magnitude
exceeds the threshold (default 0 m). Writes GeoJSON to stdout and a table to stderr.";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (dir, threshold) = match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        [dir] => (dir, 0.),
        [dir, value] => (dir, value.to_str().ok_or(HELP)?.parse()?),
        _ => return Err(HELP.into()),
    };
    let survey = common::read(Path::new(dir)).await?;
    eprintln!("Survey {} → {}", survey.before, survey.after);
    let mut output = export(
        &survey.grid,
        &survey.cells,
        survey.cell_area(),
        threshold,
        &mut io::stderr().lock(),
    )?;
    output["comparison"] = survey.metadata();
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &output)?;
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests;
