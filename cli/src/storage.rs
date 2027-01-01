//! Create and open repositories in a local directory or an S3 prefix.

use std::{fs, path::Path, sync::Arc};

use grid62::{
    World,
    icechunk::{self, Repository, RepositoryConfig, Storage, config::CachingConfig},
};

use crate::{Result, describe};

type Location = Arc<dyn Storage + Send + Sync>;

// The tiles of a report share chunks, and so do the publications of a history. Keep
// the compressed bytes of the last ones, so that a command downloads each once. Local
// files are not worth the memory.
const KEPT_BYTES: u64 = 64 << 20;

pub(crate) async fn create(location: &str) -> Result<World> {
    let storage = match location.strip_prefix("s3://") {
        Some(address) => s3(address)?,
        None => {
            fs::create_dir(location)
                .map_err(|e| format!("cannot create {location:?} ({e}), choose a new directory"))?;
            icechunk::new_local_filesystem_storage(Path::new(location)).await?
        }
    };
    // The final true makes Icechunk refuse a prefix that already holds data.
    let repo = Repository::create(storage).execute().await.map_err(|e| {
        format!(
            "cannot create a repository at {location:?} ({})",
            describe(&e)
        )
    })?;
    Ok(World::create(repo).await?)
}

pub(crate) async fn open(location: &str) -> Result<World> {
    let mut config = RepositoryConfig::default();
    let storage = match location.strip_prefix("s3://") {
        Some(address) => {
            config.caching = Some(CachingConfig {
                num_bytes_chunks: Some(KEPT_BYTES),
                ..CachingConfig::default()
            });
            s3(address)?
        }
        None => {
            let path = Path::new(location);
            if !path.is_dir() {
                return Err(format!(
                    "missing repository directory {location:?}, use grid62 init to create one"
                )
                .into());
            }
            icechunk::new_local_filesystem_storage(path).await?
        }
    };
    let open = Repository::open(storage).config(config);
    let repo = open.execute().await.map_err(|e| {
        format!(
            "cannot open Icechunk repository {location:?} ({})",
            describe(&e)
        )
    })?;
    Ok(World::open(repo).await?)
}

#[cfg(not(feature = "s3"))]
fn s3(_: &str) -> Result<Location> {
    Err("this build has no S3 support, build it again with --features s3".into())
}

// Region and credentials come from the AWS SDK's own environment and profile
// lookup. Neither they nor the endpoint are ever arguments.
#[cfg(feature = "s3")]
fn s3(address: &str) -> Result<Location> {
    use icechunk::config::{S3Credentials, S3Options};

    let (bucket, prefix) = split(address)?;
    let mut options = S3Options::default();
    if let Some(endpoint) = std::env::var_os("GRID62_ENDPOINT") {
        let endpoint = endpoint.into_string().unwrap_or_default();
        options = options
            .with_allow_http(checked(&endpoint)?)
            .with_endpoint_url(endpoint)
            .with_force_path_style(true);
    }
    Ok(icechunk::new_s3_storage(
        options,
        bucket.into(),
        Some(prefix.into()),
        Some(S3Credentials::FromEnv),
        Vec::new(),
        Vec::new(),
        None,
    )?)
}

// Leave the address out of the message in case someone put a key in it.
#[cfg(any(feature = "s3", test))]
fn split(address: &str) -> Result<(&str, &str)> {
    address
        .split_once('/')
        .filter(|(bucket, prefix)| {
            let name = |b: u8| b.is_ascii_alphanumeric() || b"-._".contains(&b);
            !bucket.is_empty()
                && bucket.bytes().all(name)
                && !prefix
                    .split('/')
                    .any(|part| matches!(part, "" | "." | ".."))
        })
        .ok_or_else(|| "expected s3://BUCKET/PREFIX without a trailing slash".into())
}

/// Whether the endpoint may use plain HTTP, which only a local service can.
#[cfg(any(feature = "s3", test))]
fn checked(endpoint: &str) -> Result<bool> {
    let local = endpoint
        .strip_prefix("http://")
        .and_then(|address| address.parse::<std::net::SocketAddr>().ok())
        .is_some_and(|address| address.ip().is_loopback() && address.port() != 0);
    let https = endpoint
        .strip_prefix("https://")
        .is_some_and(|host| !host.is_empty() && !host.contains(['/', '@', '?', '#']));
    if !local && !https {
        return Err("GRID62_ENDPOINT must be https://HOST or http://127.0.0.1:PORT".into());
    }
    Ok(local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_name_a_bucket_and_a_dedicated_prefix() -> Result<()> {
        assert_eq!(split("surveys/site-1/dem")?, ("surveys", "site-1/dem"));
        for address in [
            "surveys",
            "surveys/",
            "/site",
            "surveys/site/",
            "surveys//site",
            "surveys/../site",
            "key:secret@surveys/site",
        ] {
            let message = split(address).unwrap_err().to_string();
            assert!(!message.contains(address), "{message}");
        }
        Ok(())
    }

    #[test]
    fn plain_http_is_limited_to_this_computer() -> Result<()> {
        assert!(checked("http://127.0.0.1:9000")?);
        assert!(checked("http://[::1]:9000")?);
        assert!(!checked("https://s3.us-west-2.amazonaws.com")?);
        for endpoint in [
            "",
            "s3.us-west-2.amazonaws.com",
            "http://s3.us-west-2.amazonaws.com",
            "http://localhost.example.com:9000",
            "https://",
            "https://host/bucket",
            "https://key:secret@host",
        ] {
            assert!(checked(endpoint).is_err(), "{endpoint}");
        }
        Ok(())
    }
}
