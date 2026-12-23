//! Trace one point through published Grid62 snapshots. See README.md for the manifest.

#[path = "../../cli/src/history/mod.rs"]
mod reader;

use std::path::Path;

use grid62::{
    World,
    icechunk::{self, Repository},
};

async fn open(dir: &str) -> Result<World, Box<dyn std::error::Error>> {
    if !Path::new(dir).is_dir() {
        return Err("missing local repository".into());
    }
    let storage = icechunk::new_local_filesystem_storage(Path::new(dir)).await?;
    Ok(World::open(Repository::open(storage).execute().await?).await?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let (output, _) = reader::run(&args, open).await?;
    println!("Wrote history.json and history.svg in {}", output.display());
    Ok(())
}
