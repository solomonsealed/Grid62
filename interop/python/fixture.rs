//! Publish a survey and an edit, and record the windows Grid62 reads from them
//! for `check.py`.

use std::{array, env, fs, path::PathBuf};

use grid62::{
    DataType,
    Level::M10,
    Patch, Window, World, Zone,
    icechunk::{self, Repository},
};
use serde_json::json;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let usage = "usage: python-fixture NEW_DIRECTORY";
    let dir = PathBuf::from(env::args_os().nth(1).ok_or(usage)?);
    fs::create_dir(&dir)?;
    let storage = icechunk::new_local_filesystem_storage(&dir.join("icechunk")).await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", M10, "m").await?;
    world
        .create_layer_with_type("cover", M10, "1", DataType::UInt8)
        .await?;

    // An EPSG code and a position in it, then the zone, first cell and side of
    // the square that reaches two cells from that position.
    let places = [
        // Four storage chunks meet here.
        (32610, [550_003., 5_269_996.], 10, [412_998, 44_998], 5),
        // Sydney, stored at a northing of -3,747,704 m.
        (32756, [334_904., 6_252_296.], 56, [1_314_768, 23_488], 5),
        // The South Pole.
        (5042, [2_000_003., 1_999_996.], 62, [199_998, 199_998], 5),
        // The northwest corner of an array cuts the square to three cells.
        (32610, [100_004., 9_399_996.], 10, [0, 0], 3),
    ];
    let mut heights: [f32; 25] = array::from_fn(|i| i as f32 / 4. - 2.5);
    heights[3] = f32::NAN;
    // Both ends of the valid range, next to the fill code that NaN becomes.
    let cover: [f32; 25] = array::from_fn(|i| [0., 254., f32::NAN][i % 3]);

    let mut windows = Vec::new();
    let mut survey = Vec::new();
    let mut edit = Vec::new();
    for (epsg, position, zone, [row, col], side) in places {
        let zone = Zone::new(zone)?;
        let window = Window::new(zone, M10, row, col, side, side)?;
        windows.push((epsg, position, window));
        for (layer, values) in [("height", &heights), ("cover", &cover)] {
            survey.push(Patch {
                layer,
                window,
                values: &values[..side * side],
            });
        }
        // Clear the first cell and raise the second.
        edit.push(Patch {
            layer: "height",
            window: Window::new(zone, M10, row, col, 1, 2)?,
            values: &[f32::NAN, 99.5],
        });
    }
    let snapshots = [world.update(&survey).await?, world.update(&edit).await?];

    let mut cases = Vec::new();
    for snapshot in &snapshots {
        for &(epsg, position, window) in &windows {
            let [size, _, west, _, _, mut north] = window.transform();
            if epsg == 32756 {
                north += 10_000_000.;
            }
            let centre = |cell: usize| (cell as f64 + 0.5) * size;
            let x: Vec<_> = (0..window.cols()).map(|col| west + centre(col)).collect();
            let y: Vec<_> = (0..window.rows()).map(|row| north - centre(row)).collect();
            for layer in ["height", "cover"] {
                let values = world.read_at(snapshot, layer, window).await?;
                cases.push(json!({
                    "snapshot": snapshot.to_string(), "layer": layer,
                    "epsg": epsg, "position": position, "x": x, "y": y,
                    "values": values.chunks(window.cols()).collect::<Vec<_>>(),
                }));
            }
        }
    }
    serde_json::to_writer(fs::File::create_new(dir.join("expected.json"))?, &cases)?;
    Ok(())
}
