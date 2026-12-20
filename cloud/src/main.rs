//! Create and reopen a private Grid62 repository in an empty S3 prefix.

use std::{env, net::SocketAddr};

use grid62::{Level, Window, World, Zone};
use icechunk::{
    Repository,
    config::{S3Credentials, S3Options},
    new_s3_storage,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn required(name: &str) -> Result<String> {
    env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("set {name} as described in cloud/README.md").into())
}

fn options(endpoint: &str, region: &str) -> Result<S3Options> {
    // Plain HTTP is reserved for a disposable local service.
    let local = endpoint
        .strip_prefix("http://")
        .and_then(|address| address.parse::<SocketAddr>().ok())
        .is_some_and(|address| address.ip().is_loopback() && address.port() != 0);
    let https = endpoint
        .strip_prefix("https://")
        .is_some_and(|host| !host.is_empty() && !host.contains(['/', '@', '?', '#']));
    if !local && !https {
        return Err("GRID62_ENDPOINT must be https://HOST or http://127.0.0.1:PORT".into());
    }
    Ok(S3Options::default()
        .with_region(region)
        .with_endpoint_url(endpoint)
        .with_force_path_style(true)
        .with_allow_http(local))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let bucket = required("GRID62_BUCKET")?;
    let prefix = required("GRID62_PREFIX")?;
    if prefix
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("use a dedicated relative GRID62_PREFIX such as grid62-demo/run-1".into());
    }
    let config = options(&required("GRID62_ENDPOINT")?, &required("AWS_REGION")?)?;
    let storage = new_s3_storage(
        config,
        bucket,
        Some(prefix),
        Some(S3Credentials::FromEnv),
        Vec::new(),
        Vec::new(),
        None,
    )?;

    // The final true asks Icechunk to refuse a nonempty prefix.
    let repo = Repository::create(None, storage.clone(), Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("elevation", Level::Km1, "m").await?;
    let cell = Window::new(Zone::new(10)?, Level::Km1, 4120, 452, 1, 1)?;
    let original = world.write("elevation", cell, &[42.]).await?;
    drop(world);

    // Open a fresh repository handle and correct the same cell on main.
    let repo = Repository::open(None, storage, Default::default()).await?;
    let world = World::open(repo).await?;
    assert_eq!(world.latest().await?, original);
    let edited = world.write("elevation", cell, &[42.5]).await?;
    let before = world.read_at(&original, "elevation", cell).await?;
    let after = world.read("elevation", cell).await?;
    assert_eq!(before, [42.]);
    assert_eq!(after, [42.5]);
    println!("Original snapshot {original} has {} m", before[0]);
    println!("Edited snapshot {edited} has {} m", after[0]);
    Ok(())
}
