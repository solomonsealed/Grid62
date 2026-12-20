//! Map a synthetic survey correction in Seattle. Run with `cargo run --example changes`.

use grid62::{Level, Window, World, icechunk};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("elevation", Level::M1, "m").await?;

    // One small site away from zone overlaps. Start with a flat surface and one gap.
    let site = Window::around([-122.309, 47.656, -122.306, 47.658])?;
    let plot = Window::new(site.zone(), site.level(), site.row(), site.col(), 5, 7)?;
    let mut survey = [42.; 35];
    survey[plot.cols() + 1] = f32::NAN;
    let before = world.write("elevation", plot, &survey).await?;

    let patch = Window::new(
        plot.zone(),
        plot.level(),
        plot.row() + 1,
        plot.col() + 1,
        3,
        5,
    )?;
    let correction = [
        [42.0, 42.5, 42.5, 42.0, 42.0],
        [42.0, 42.5, 43.0, 41.5, 42.0],
        [42.0, 42.0, 41.5, 41.5, f32::NAN],
    ];
    let after = world
        .write("elevation", patch, correction.as_flattened())
        .await?;
    let touched = world.changed_windows(&before, &after, "elevation").await?;
    let edits = world
        .cell_changes(&before, &after, "elevation", plot)
        .await?;
    println!(
        "Storage chunks touched {}. Cells changed in the plot {}.",
        touched.len(),
        edits.len()
    );

    // Include only cells measured in both surveys in the projected volume estimate.
    let mut map = vec![".".to_string(); survey.len()];
    let area = plot.level().metres().powi(2);
    let mut volume = 0.;
    for edit in edits {
        let index = (edit.row - plot.row()) * plot.cols() + (edit.col - plot.col());
        map[index] = match edit.delta() {
            Some(dz) => {
                volume += dz * area;
                format!("{dz:+.1}")
            }
            None if edit.before.is_none() => "new".into(),
            None => "lost".into(),
        };
    }
    println!("Height change in metres, north up. A dot means unchanged.");
    for row in map.chunks_exact(plot.cols()) {
        for cell in row {
            print!("{cell:>6}");
        }
        println!();
    }
    println!("Net change over shared coverage {volume:+.1} m³.");
    Ok(())
}
