//! Portable QGIS projects for comparison directories and the synthetic demo.

use std::{fs::File, io::Write, path::Path};

use serde_json::{Value, json};

use super::Request;
use crate::{Result, common::Cell};

pub(crate) const COVERAGE: &str = include_str!("../../styles/coverage.qml");

// The project embeds the same renderers as the two standalone styles.
fn pipe(style: &str) -> Result<&str> {
    let start = style.find("<pipe>").ok_or("missing raster style")?;
    let end = style.find("</pipe>").ok_or("incomplete raster style")? + "</pipe>".len();
    Ok(&style[start..end])
}

enum Map {
    Demo,
    Report { inspection: bool },
}

fn project(req: &Request, change: &str, map: Map) -> Result<String> {
    // Keep the original demo's framing. Other reports use the exact outer
    // bounds of the north-up grid and identify the CRS by EPSG authority.
    let (title, pad, srs_id, inspection) = match map {
        Map::Demo => (
            "Grid62 · Two surveys across 12°E",
            req.cell_size_m,
            "<srsid>3116</srsid>",
            true,
        ),
        Map::Report { inspection } => ("Grid62 · Survey comparison", 0., "", inspection),
    };
    let epsg = req.epsg;
    let crs = format!("<spatialrefsys>{srs_id}<authid>EPSG:{epsg}</authid></spatialrefsys>");
    // An empty GeoJSON collection has no geometry type for OGR to infer.
    let (entry, layer) = if inspection {
        let name = format!("Inspection cells · |Δ| &gt; {} m", req.threshold());
        (
            format!(
                r#"<layer-tree-layer id="inspection_regions" name="{name}" expanded="0" checked="Qt::Unchecked"/>"#
            ),
            format!(include_str!("../../styles/regions.xml.in"), name = name),
        )
    } else {
        (String::new(), String::new())
    };

    // Only fixed labels, internal styles and validated numbers enter XML.
    Ok(format!(
        include_str!("../../styles/project.qgs.in"),
        title = title,
        epsg = epsg,
        crs = crs,
        west = req.west - pad,
        south = req.north - req.cell_size_m * req.rows as f64 - pad,
        east = req.west + req.cell_size_m * req.cols as f64 + pad,
        north = req.north + pad,
        inspection_entry = entry,
        inspection_layer = layer.trim_end(),
        change = pipe(change)?,
        coverage = pipe(COVERAGE)?,
    ))
}

pub(crate) fn demo(request: &Request, style: &str) -> Result<String> {
    project(request, style, Map::Demo)
}

pub(super) fn write(dir: &Path, req: &Request, cells: &[Cell], manifest: &mut Value) -> Result<()> {
    // Scale the unfiltered float32 TIFF. The inspection overlay uses the
    // original float64 differences and the same strict test as regions.
    let mut limit = 0_f32;
    let mut inspection = false;
    for &cell in cells {
        if let Cell::Measured(delta) = cell {
            limit = limit.max(delta.abs() as f32);
            inspection |= delta.abs() > req.threshold();
        }
    }
    if limit == 0. {
        limit = 1.; // Nondegenerate display range for all-zero or absent pairs.
    }
    let change = format!(
        include_str!("../../styles/continuous.qml.in"),
        limit = limit
    );
    let xml = project(req, &change, Map::Report { inspection })?;
    let files = manifest["files"]
        .as_array_mut()
        .ok_or("missing comparison file inventory")?;
    for (name, text) in [
        ("Grid62.qgs", xml.as_str()),
        ("change.qml", change.as_str()),
        ("coverage.qml", COVERAGE),
    ] {
        File::create_new(dir.join(name))?.write_all(text.as_bytes())?;
        files.push(json!(name));
    }
    manifest["qgis"] = json!({
        "project":"Grid62.qgs",
        "change_scale_m":[-limit, limit],
        "inspection_layer":inspection,
    });
    Ok(())
}
