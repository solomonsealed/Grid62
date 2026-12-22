//! Continue a history written with Icechunk 2.2.2, then publish a new one.

#[path = "../history.rs"]
mod history;

use std::{env, fs, path::PathBuf};

use grid62::World;
use icechunk::{Repository, new_in_memory_storage, new_local_filesystem_storage};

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

    let repo = Repository::create(new_in_memory_storage().await?)
        .execute()
        .await?;
    let world = World::create(repo).await?;
    let snapshots = history::publish(&world).await?;
    history::check(&world, &snapshots).await?;
    println!("Published and updated a new repository");
    Ok(())
}
