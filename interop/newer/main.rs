//! Continue a history written with Icechunk 2.2.2, then publish a new one.

#[path = "../history.rs"]
mod history;

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use futures_util::future::try_join_all;
use grid62::{Level, Window, World, Zone};
use icechunk::{Repository, new_in_memory_storage, new_local_filesystem_storage};

// Icechunk alone loses or refuses some of these saves.
async fn share(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let cell = |i| Window::new(Zone::new(1)?, Level::M500, 0, i * 200, 1, 1);
    let mut writers = Vec::new();
    for _ in 0..8 {
        let storage = new_local_filesystem_storage(dir).await?;
        writers.push(World::open(Repository::open(storage).execute().await?).await?);
    }
    for value in [1., 2., 3.] {
        let saves = writers
            .iter()
            .enumerate()
            .map(async |(i, world)| world.write("height", cell(i)?, &[value]).await);
        try_join_all(saves).await?;
        for i in 0..8 {
            assert_eq!(writers[0].read("height", cell(i)?).await?, [value]);
        }
    }
    assert!(dir.join("grid62.lock").exists());
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        env::var_os("GRID62_HISTORY_DIR").ok_or("set GRID62_HISTORY_DIR to the saved history")?,
    );
    let snapshots = serde_json::from_reader(fs::File::open(dir.join("history.json"))?)?;
    let storage = new_local_filesystem_storage(&dir.join("icechunk")).await?;
    let repo = Repository::open(storage).execute().await?;
    history::check(&World::open(repo).await?, &snapshots).await?;
    println!("Read and updated the repository written with Icechunk 2.2.2");
    share(&dir.join("icechunk")).await?;
    println!("Kept every change of eight simultaneous writers in a local folder");

    let repo = Repository::create(new_in_memory_storage().await?)
        .execute()
        .await?;
    let world = World::create(repo).await?;
    let snapshots = history::publish(&world).await?;
    history::check(&world, &snapshots).await?;
    println!("Published and updated a new repository");
    Ok(())
}
