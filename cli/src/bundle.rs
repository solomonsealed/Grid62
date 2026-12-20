//! Assemble only the public synthetic pair. There is no input path to scan.

#[path = "../../examples/terrain/fixture.rs"]
mod fixture;

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Cursor, Write},
    path::Path,
};

use grid62::{Level, World, icechunk};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zip::{ZipWriter, write::SimpleFileOptions};

use crate::{Result, common::Comparison, compare::Request, raster, regions};

const GRID: &str = include_str!("../demo/grid.json");
const CHANGE: &str = include_str!("../styles/change.qml");
const COVERAGE: &str = include_str!("../styles/coverage.qml");

// QGIS reads embedded renderers when opening a project and sidecars when
// opening TIFFs directly. Generate both from the same two style files.
fn project() -> Result<String> {
    let mut xml = include_str!("../demo/Grid62.qgs").to_owned();
    for (name, qml) in [("change", CHANGE), ("coverage", COVERAGE)] {
        let start = qml.find("<pipe>").ok_or("missing raster style")?;
        let end = qml.find("</pipe>").ok_or("incomplete raster style")? + "</pipe>".len();
        xml = xml.replace(&format!("<!-- {name} -->"), &qml[start..end]);
    }
    Ok(xml)
}

fn archive(files: BTreeMap<&str, Vec<u8>>) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut sums = Vec::new();
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in files {
        writeln!(sums, "{:x}  {name}", Sha256::digest(&bytes))?;
        zip.start_file(format!("Grid62/{name}"), options)?;
        zip.write_all(&bytes)?;
    }
    zip.start_file("Grid62/SHA256SUMS", options)?;
    zip.write_all(&sums)?;
    Ok(zip.finish()?.into_inner())
}

pub async fn run(output: &Path) -> Result<Value> {
    if output.try_exists()? {
        return Err("choose a new ZIP path".into());
    }
    let request: Request = serde_json::from_str(GRID)?;
    let grid = request.grid()?;
    let layer = "elevation";
    let level = Level::M10;
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    let (before, after) = fixture::surveys(&world, layer, level, &grid).await?;
    let survey = Comparison::sample(&world, layer, level, before, after, grid).await?;

    let mut manifest = request.manifest(&survey, layer, level);
    manifest["bundle"] = json!({
        "source":"Grid62 contributors, synthetic terrain example v1, Apache-2.0",
        "recipe":"grid62 demo-bundle NEW_FILE.zip",
        "inventory":"SHA256SUMS", "request":"grid.json", "project":"Grid62.qgs",
        "limitations":"Synthetic surveys only. Reruns generate new snapshot IDs. The source store is not included."
    });
    let mut volumes = request.volumes(&survey)?;
    volumes["comparison"] = manifest.clone();
    let mut features = Vec::new();
    regions::export(
        &survey.grid,
        &survey.cells,
        survey.cell_area(),
        request.threshold(),
        &mut io::sink(),
        &mut features,
        &manifest,
    )?;
    let mut change = Cursor::new(Vec::new());
    let mut coverage = Cursor::new(Vec::new());
    raster::encode(&survey, &mut change, &mut coverage)?;

    let files = BTreeMap::from([
        ("change.tif", change.into_inner()),
        ("coverage.tif", coverage.into_inner()),
        ("regions.geojson", features),
        ("manifest.json", serde_json::to_vec_pretty(&manifest)?),
        ("volume.json", serde_json::to_vec_pretty(&volumes)?),
        ("grid.json", GRID.as_bytes().to_vec()),
        (
            "change.svg",
            include_bytes!("../../examples/terrain/change.svg").to_vec(),
        ),
        ("change.qml", CHANGE.as_bytes().to_vec()),
        ("coverage.qml", COVERAGE.as_bytes().to_vec()),
        ("Grid62.qgs", project()?.into_bytes()),
        ("README.txt", include_bytes!("../demo/README.txt").to_vec()),
    ]);
    let bytes = archive(files)?;
    File::create_new(output)?.write_all(&bytes)?;
    Ok(json!({
        "before": manifest["before"], "after": manifest["after"], "output": output,
        "bytes":bytes.len(), "sha256":format!("{:x}", Sha256::digest(&bytes))
    }))
}
