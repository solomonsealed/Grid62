//! Save the two surveys of the terrain example and a control, and record the
//! heights Grid62 reads from them for `check.py` and `rustgis_check.py`.

use std::{env, fs, path::PathBuf};

use grid62::{
    Level::M10,
    MosaicGrid, Patch, Window, World,
    icechunk::{self, Repository},
};
use serde_json::json;

#[path = "../../cli/src/comparison/fixture.rs"]
mod terrain;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let usage = "usage: cross-zone-fixture NEW_DIRECTORY";
    let dir = PathBuf::from(env::args_os().nth(1).ok_or(usage)?);
    fs::create_dir(&dir)?;
    let storage = icechunk::new_local_filesystem_storage(&dir.join("icechunk")).await?;
    let repo = Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    let grid = MosaicGrid::new(32632, [10., 0., 833_820., 0., -10., 300.], [20, 32])?;
    let (before, after) = terrain::surveys(&world, "elevation", M10, &grid).await?;

    // Both zones hold the same heights, so the surveys cannot show which copy
    // a reader took. The control clears the primary copy of every output cell
    // and keeps the copy in the other zone.
    let plan = grid.plan(M10)?;
    let mut patches = Vec::new();
    for &(lon, lat) in plan.centres() {
        patches.push(Patch {
            layer: "elevation",
            window: Window::at_point(lon, lat, M10)?,
            values: &[f32::NAN],
        });
    }
    let control = world.update(&patches).await?;

    let mut snapshots = json!({});
    for (name, id) in [("before", before), ("after", after), ("control", control)] {
        let heights = world.at(&id).await?.sample("elevation", &plan).await?;
        snapshots[name] = json!({"id": id.to_string(), "heights": heights});
    }
    let survey = json!({
        "layer": "elevation", "native": M10.to_string(), "units": "m",
        "grid": {"epsg": grid.epsg(), "transform": grid.transform(), "shape": grid.shape()},
        "centres": plan.centres(), "snapshots": snapshots,
    });
    serde_json::to_writer(fs::File::create_new(dir.join("expected.json"))?, &survey)?;
    Ok(())
}
