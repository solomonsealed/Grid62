//! Count how often one command downloads the same chunk from object storage.
#![cfg(feature = "s3")]

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{self, Command},
    sync::{Arc, Mutex},
    thread,
};

use grid62::{
    Level, Window, World, Zone,
    icechunk::{self, Repository},
};
use serde_json::json;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
/// Requests for each chunk.
type Log = Arc<Mutex<BTreeMap<String, usize>>>;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Answer GET requests for objects in s3://bucket from the files in a directory.
fn answer(mut stream: TcpStream, dir: &Path, log: &Log) -> io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?);
    loop {
        let mut line = String::new();
        if lines.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let path = line.split([' ', '?']).nth(1).unwrap_or_default().to_owned();
        let mut range = None;
        while line.trim() != "" {
            line.clear();
            lines.read_line(&mut line)?;
            if let Some(bytes) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                let (first, last) = bytes.trim().split_once('-').unwrap();
                range = Some((first.parse().unwrap(), last.parse::<usize>().unwrap() + 1));
            }
        }
        let key = path.trim_start_matches("/bucket/");
        let Ok(object) = fs::read(dir.join(key)) else {
            let body = "<Error><Code>NoSuchKey</Code></Error>";
            let size = body.len();
            write!(
                stream,
                "HTTP/1.1 404 Not Found\r\nContent-Length: {size}\r\n\r\n{body}"
            )?;
            continue;
        };
        let status = range.map_or("200 OK", |_| "206 Partial Content");
        let (first, end) = range.unwrap_or((0, object.len()));
        write!(
            stream,
            "HTTP/1.1 {status}\r\nETag: \"1\"\r\nLast-Modified: Tue, 29 Dec 2026 12:00:00 GMT\r\n\
             Content-Length: {}\r\nContent-Range: bytes {first}-{}/{}\r\n\r\n",
            end - first,
            end - 1,
            object.len()
        )?;
        stream.write_all(&object[first..end])?;
        if key.contains("/chunks/") {
            *log.lock().unwrap().entry(key.to_owned()).or_default() += 1;
        }
    }
}

// Two surveys of rough ground around a corner where four chunks meet, and then an
// edit of one cell in the chunk in the south-east.
async fn surveys(dir: &Path) -> Result<[String; 3]> {
    let storage = icechunk::new_local_filesystem_storage(dir).await?;
    let world = World::create(Repository::create(storage).execute().await?).await?;
    world.create_layer("height", Level::M1, "m").await?;
    let window = Window::new(Zone::new(32)?, Level::M1, 4_000_700, 400_700, 600, 600)?;
    let mut ids = Vec::new();
    for survey in 0..2_u32 {
        let height = |i: u32| ((i ^ survey).wrapping_mul(2_654_435_761) >> 16) as f32 / 65_536.;
        let heights: Vec<_> = (0..360_000).map(height).collect();
        ids.push(world.write("height", window, &heights).await?.to_string());
    }
    let cell = Window::new(window.zone(), Level::M1, 4_001_200, 401_200, 1, 1)?;
    ids.push(world.write("height", cell, &[5.]).await?.to_string());
    Ok(ids.try_into().unwrap())
}

#[tokio::test]
async fn a_command_downloads_each_chunk_once() -> Result<()> {
    let dir = env::temp_dir().join(format!("grid62-downloads-{}", process::id()));
    fs::create_dir(&dir)?;
    let scratch = Scratch(dir.clone());
    let [before, after, edited] = surveys(&dir.join("surveys")).await?;

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let log = Log::default();
    let (bucket, sent) = (dir.clone(), log.clone());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (bucket, sent) = (bucket.clone(), sent.clone());
            thread::spawn(move || answer(stream, &bucket, &sent));
        }
    });
    let run = |args: &[&str]| -> Result<BTreeMap<String, usize>> {
        log.lock().unwrap().clear();
        let output = Command::new(env!("CARGO_BIN_EXE_grid62"))
            .current_dir(&scratch.0)
            .env("GRID62_ENDPOINT", &endpoint)
            .envs([
                ("AWS_ACCESS_KEY_ID", "test"),
                ("AWS_SECRET_ACCESS_KEY", "test"),
            ])
            .envs([("AWS_REGION", "us-east-1"), ("NO_PROXY", "127.0.0.1")])
            .args(args)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(log.lock().unwrap().clone())
    };
    let once = |name: &str, chunks: usize, requests: BTreeMap<String, usize>| {
        assert_eq!(requests.len(), chunks, "{name}: {requests:?}");
        assert!(requests.values().all(|&n| n == 1), "{name}: {requests:?}");
    };

    // The largest comparison takes several tiles, which share the four chunks of each survey.
    let grid = json!({
        "epsg": 32632, "west": 500_744, "north": 5_399_256, "cell_size_m": 1, "rows": 512, "cols": 512
    });
    fs::write(dir.join("grid.json"), grid.to_string())?;
    let (site, grid) = ("s3://bucket/surveys", "grid.json");
    let compare = ["compare", site, "height", &before, &after, grid, "change"];
    once("compare", 8, run(&compare)?);

    // The publications of a history share the chunks that did not change.
    let days = [
        ("2026-05-01", &before),
        ("2026-06-01", &after),
        ("2026-07-01", &edited),
    ];
    let snapshots =
        days.map(|(day, id)| json!({"published": day, "event": "update", "snapshot": id}));
    let manifest = json!({
        "layer": "height", "vertical_reference": "test", "snapshots": snapshots
    });
    fs::write(dir.join("manifest.json"), manifest.to_string())?;
    let (lon, lat) = Zone::new(32)?
        .projector()?
        .unproject(500_900.5, 5_399_100.5)?;
    let (lon, lat, manifest) = (lon.to_string(), lat.to_string(), "manifest.json");
    let (from, to) = ("2026-05-01", "2026-07-31");
    let read = [
        "history", "read", site, manifest, &lon, &lat, from, to, "history",
    ];
    once("history read", 2, run(&read)?);
    Ok(())
}
