//! Write a synthetic survey in Seattle and read it back before and after an edit.

use grid62::{Level, Window, World, icechunk};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("elevation", Level::M1, "m").await?;

    let quad = Window::around([-122.309, 47.656, -122.306, 47.658])?;
    let survey = vec![42.0; quad.rows() * quad.cols()];
    let original = world.write("elevation", quad, &survey).await?;

    // Correct the northwest cell without rewriting the rest of the survey.
    let cell = Window::new(quad.zone(), quad.level(), quad.row(), quad.col(), 1, 1)?;
    world.write("elevation", cell, &[42.5]).await?;
    let before = world.read_at(&original, "elevation", cell).await?;
    let after = world.read("elevation", cell).await?;
    assert_eq!(before, [42.0]);
    assert_eq!(after, [42.5]);
    println!(
        "Zone {}, {} × {} cells. Northwest cell changed from {} m to {} m.",
        quad.zone(),
        quad.cols(),
        quad.rows(),
        before[0],
        after[0]
    );
    Ok(())
}
