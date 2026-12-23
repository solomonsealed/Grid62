//! Publish a history with Grid62 0.1.3, or continue it after the current version did.

#[path = "../history.rs"]
mod history;

use std::{env, fs, path::PathBuf};

use grid62::{
    World,
    icechunk::{Repository, new_in_memory_storage, new_local_filesystem_storage},
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        env::var_os("GRID62_HISTORY_DIR").ok_or("set GRID62_HISTORY_DIR to a new path")?,
    );
    let begins = !dir.exists();
    fs::create_dir_all(&dir)?;
    let storage = new_local_filesystem_storage(&dir.join("icechunk")).await?;
    if begins {
        let repo = Repository::create(None, storage, Default::default(), None, true).await?;
        let snapshots = history::publish(&World::create(repo).await?).await?;
        fs::write(dir.join("history.json"), serde_json::to_vec(&snapshots)?)?;
        println!("Grid62 0.1.3 published a history");

        let repo = Repository::create(
            None,
            new_in_memory_storage().await?,
            Default::default(),
            None,
            true,
        );
        let world = World::create(repo.await?).await?;
        let snapshots = history::publish(&world).await?;
        history::check(&world, &snapshots).await?;
        println!("Grid62 0.1.3 passes the same checks");
    } else {
        let repo = Repository::open(None, storage, Default::default()).await?;
        history::extend(&World::open(repo).await?).await?;
        println!("Grid62 0.1.3 continued the history of the current version");
    }
    Ok(())
}
