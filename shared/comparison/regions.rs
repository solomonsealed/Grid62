//! Four-connected regions and WGS 84 footprints on north-up UTM grids.

use crate::common::Cell;
use grid62::{MosaicGrid, MosaicPlan};
use proj4rs::{Proj, adaptors::transform_xy};
use serde::Serialize;
use serde_json::Value;
use std::io::Write;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub type Point = [f64; 2];

// Keep fields in the key order of the original serde_json maps so that
// exporting the same surveys reproduces the original bytes.
#[derive(Serialize)]
struct Properties<'a> {
    delta_m: f64,
    direction: &'static str,
    region: &'a str,
}

#[derive(Serialize)]
struct Summary {
    area_m2: f64,
    bbox: [f64; 4],
    cells: usize,
    direction: &'static str,
    id: String,
    max_m: f64,
    mean_m: f64,
    min_m: f64,
}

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

// The flood visits diagonals at strides of one grid width. A prime limit
// avoids repeatedly evicting the same slots on power-of-two grids.
const MAX_ENCODED_POINTS: usize = 4093;

// Neighbouring rings reuse vertices, and the first point closes each ring.
// Check the full vertex index on every hit so collisions only cost time.
#[derive(Clone, Default)]
struct EncodedPoint {
    vertex: Option<usize>,
    bytes: Vec<u8>,
}

fn write_coordinates(
    out: &mut impl Write,
    vertices: [usize; 4],
    mut corners: [Point; 4],
    cache: &mut [EncodedPoint],
) -> Result<()> {
    if corners.iter().all(|p| p[0] > 180.) {
        for point in &mut corners {
            point[0] -= 360.;
        }
    } else if corners.iter().any(|p| p[0] >= 180.) {
        // Keep exact ties and intersections on the clipping path.
        serde_json::to_writer(out, &polygons(corners))?;
        return Ok(());
    }

    // One polygon with one exterior ring in the MultiPolygon.
    if cache.is_empty() {
        let [a, b, c, d] = corners;
        serde_json::to_writer(out, &[[[a, b, c, d, a]]])?;
        return Ok(());
    }
    out.write_all(b"[[[")?;
    for (n, i) in [0, 1, 2, 3, 0].into_iter().enumerate() {
        if n != 0 {
            out.write_all(b",")?;
        }
        let vertex = vertices[i];
        let slot = &mut cache[vertex % cache.len()];
        if slot.vertex != Some(vertex) {
            slot.bytes.clear();
            serde_json::to_writer(&mut slot.bytes, &corners[i])?;
            slot.vertex = Some(vertex);
        }
        out.write_all(&slot.bytes)?;
    }
    out.write_all(b"]]]")?;
    Ok(())
}

fn write_feature(
    out: &mut impl Write,
    index: usize,
    properties: Properties<'_>,
    vertices: [usize; 4],
    corners: [Point; 4],
    cache: &mut [EncodedPoint],
) -> Result<()> {
    out.write_all(br#"{"geometry":{"coordinates":"#)?;
    write_coordinates(out, vertices, corners, cache)?;
    out.write_all(br#","type":"MultiPolygon"},"id":"#)?;
    serde_json::to_writer(&mut *out, &index)?;
    out.write_all(br#","properties":"#)?;
    serde_json::to_writer(&mut *out, &properties)?;
    out.write_all(br#","type":"Feature"}"#)?;
    Ok(())
}

pub fn utm(epsg: u32) -> Result<Proj> {
    let south = match epsg {
        32601..=32660 => "",
        32701..=32760 => " +south",
        _ => return Err("expected WGS 84 UTM coordinates".into()),
    };
    let zone = epsg % 100;
    Ok(Proj::from_proj_string(&format!(
        "+proj=utm +zone={zone}{south} +datum=WGS84"
    ))?)
}

pub fn export(
    grid: &MosaicGrid,
    cells: &[Cell],
    cell_area: f64,
    threshold: f64,
    table: &mut impl Write,
    out: &mut impl Write,
    metadata: &Value,
) -> Result<()> {
    if !threshold.is_finite() || threshold < 0. {
        return Err("threshold must be a finite, non-negative number of metres".into());
    }
    let [dx, b, x0, d, dy, y0] = grid.transform();
    if dx <= 0. || dy >= 0. || b != 0. || d != 0. {
        return Err("expected a north-up UTM comparison".into());
    }
    let zone = grid.epsg() % 100;
    let utm = utm(grid.epsg())?;
    let geographic = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
    let patches = components(grid.shape(), cells, threshold);
    let [rows, cols] = grid.shape();
    // Only allocate a cache when there are more visits than grid vertices.
    // Sparse reports project selected corners directly.
    let vertices = (rows + 1) * (cols + 1);
    let selected: usize = patches.iter().map(Vec::len).sum();
    let mut corners = if rows * cols <= MosaicPlan::MAX_CELLS && 4 * selected > vertices {
        vec![None; vertices]
    } else {
        Vec::new()
    };
    let mut encoded = vec![EncodedPoint::default(); corners.len().min(MAX_ENCODED_POINTS)];
    let stride = cols + 1;
    let mut corner = |vertex: usize| -> Result<Point> {
        let slot = corners.get_mut(vertex);
        if let Some(Some(point)) = &slot {
            return Ok(*point);
        }
        let (row, col) = (vertex / stride, vertex % stride);
        let x = x0 + dx * col as f64;
        let y = y0 + dy * row as f64;
        let (lon, lat) = transform_xy(&utm, &geographic, x, y)?;
        // Use [0, 360) for zones closer to the date line than to
        // Greenwich, keeping neighbouring corners on the same turn.
        let mut lon = lon.to_degrees();
        if !(16..=45).contains(&zone) {
            lon = lon.rem_euclid(360.);
        }
        let point = [lon, lat.to_degrees()];
        if let Some(entry) = slot {
            *entry = Some(point);
        }
        Ok(point)
    };

    // Stream the geometries and retain one summary per connected region.
    let mut first_feature = true;
    let mut regions = Vec::with_capacity(patches.len());
    out.write_all(br#"{"type":"FeatureCollection","comparison":"#)?;
    serde_json::to_writer(&mut *out, metadata)?;
    write!(
        out,
        r#","threshold_m":{threshold},"connectivity":4,"features":["#
    )?;
    writeln!(table, "Survey comparison, |change| > {threshold} m")?;
    writeln!(
        table,
        "Region           Cells   Area m²    Min m   Mean m    Max m   West South East North (degrees)"
    )?;
    for patch in patches {
        let (seed, first) = patch[0];
        let direction = if first > 0. { "gain" } else { "loss" };
        let id = format!("{direction}-r{}-c{}", seed / cols, seed % cols);
        let (mut low, mut high, mut sum) = (first, first, 0.);
        let (mut west, mut south, mut east, mut north) = (360_f64, 90_f64, -180_f64, -90_f64);
        for &(index, dz) in &patch {
            // Vertex rows have one more column than cell rows.
            let nw = index + index / cols;
            let vertices = [nw, nw + stride, nw + stride + 1, nw + 1];
            let [a, b, c, d] = vertices.map(&mut corner);
            let corners = [a?, b?, c?, d?];
            for [lon, lat] in corners {
                west = west.min(lon);
                east = east.max(lon);
                south = south.min(lat);
                north = north.max(lat);
            }
            low = low.min(dz);
            high = high.max(dz);
            sum += dz;
            if !first_feature {
                out.write_all(b",")?;
            }
            first_feature = false;
            let properties = Properties {
                delta_m: dz,
                direction,
                region: &id,
            };
            write_feature(out, index, properties, vertices, corners, &mut encoded)?;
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
        writeln!(
            table,
            "{id:<16} {count:>5} {area:>9.0} {low:>+8.3} {mean:>+8.3} {high:>+8.3}   {west:.7} {south:.7} {east:.7} {north:.7}"
        )?;
        regions.push(Summary {
            area_m2: area,
            bbox: [west, south, east, north],
            cells: count,
            direction,
            id,
            max_m: high,
            mean_m: mean,
            min_m: low,
        });
    }
    out.write_all(br#"],"regions":"#)?;
    serde_json::to_writer(&mut *out, &regions)?;
    out.write_all(b"}\n")?;
    Ok(())
}

#[test]
fn encoded_rings_match_clipping_even_when_vertices_collide() -> Result<()> {
    for (west, east) in [
        (-0., 1.),
        (181., 182.),
        (179., 181.),
        (179., 180.),
        (180., 181.),
    ] {
        let corners = [[west, 1.], [west, 0.], [east, 0.], [east, 1.]];
        let expected = serde_json::to_vec(&polygons(corners))?;
        // No cache, every vertex colliding, and all four vertices retained.
        for size in [0, 1, 4] {
            let mut cache = vec![EncodedPoint::default(); size];
            let mut bytes = Vec::new();
            write_coordinates(&mut bytes, [0, 2, 3, 1], corners, &mut cache)?;
            assert_eq!(bytes, expected);
        }
    }
    Ok(())
}
