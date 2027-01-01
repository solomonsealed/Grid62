//! Read one point through dated publications. The history example uses it too.

mod chart;
mod manifest;
#[cfg(test)]
mod tests;

use std::{
    fmt::Display,
    fs,
    io::{BufWriter, Write},
    path::Path,
    str::FromStr,
    sync::Arc,
};

use futures_util::{StreamExt, stream};
use grid62::{DataType, Level, Patch, SnapshotId, Window, World, Zone, icechunk};
use icechunk::{Repository, Store, repository::VersionInfo};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Query<'a> {
    lon: f64,
    lat: f64,
    from: &'a str,
    to: &'a str,
}

// Keep the original JSON field order for byte-for-byte replay. Borrow source
// records so a survey chosen many times is stored once in the manifest.
#[derive(Debug, PartialEq, Serialize)]
struct Report<'a> {
    from: &'a str,
    latitude: f64,
    layer: &'a str,
    longitude: f64,
    native: String,
    samples: Vec<Sample<'a>>,
    source_layer: Option<&'a str>,
    to: &'a str,
    vertical_reference: &'a str,
    zone: String,
}

#[derive(Debug, PartialEq, Serialize)]
struct Sample<'a> {
    change: &'static str,
    delta_m: Option<f64>,
    event: &'a str,
    height_m: Option<f64>,
    published: &'a str,
    snapshot: String,
    source: Option<&'a Value>,
    source_key: Option<u8>,
}

const DEMO: Query<'static> = Query {
    lon: 9.00005,
    lat: 0.0005,
    from: "2024-01-01",
    to: "2024-12-31",
};

// Store observations and the corresponding survey keys together. The sidecar
// describes publications and surveys, never the heights or the winning keys.
async fn seed(world: &World) -> Result<Value> {
    let level = Level::M10;
    world.create_layer("height", level, "m").await?;
    world
        .create_layer_with_type("source", level, "1", DataType::UInt8)
        .await?;
    let window = Window::new(Zone::new(32)?, level, 939_994, 40_000, 1, 1)?;
    let mut snapshots = Vec::new();
    for (published, event, height, source) in [
        ("2024-01-11", "survey", 0.0, 0.0),
        ("2024-03-08", "survey", 1.25, 1.0),
        ("2024-05-12", "survey", 3.5, 2.0),
        ("2024-05-18", "correction", 3.0, 3.0),
        ("2024-06-01", "withdrawal", 1.25, 1.0),
        ("2024-06-12", "withdrawal", f32::NAN, f32::NAN),
        ("2024-09-15", "survey", 2.25, 4.0),
        ("2024-12-04", "survey", 2.25, 5.0),
    ] {
        let id = world
            .update(&[
                Patch {
                    layer: "height",
                    window,
                    values: &[height],
                },
                Patch {
                    layer: "source",
                    window,
                    values: &[source],
                },
            ])
            .await?;
        snapshots.push(json!({"published":published, "event":event, "snapshot":id.to_string()}));
    }
    Ok(json!({
        "layer":"height", "vertical_reference":"Synthetic site datum",
        "source_layer":"source", "sources":[
            {"survey":"A","acquired":"2024-01-05","revision":1},
            {"survey":"B","acquired":"2024-03-01","revision":1},
            {"survey":"C","acquired":"2024-05-02","revision":1},
            {"survey":"C","acquired":"2024-05-02","revision":2},
            {"survey":"D","acquired":"2024-09-12","revision":1},
            {"survey":"E","acquired":"2024-11-18","revision":1}
        ],
        "snapshots":snapshots
    }))
}

// Publications to read at a time. Each holds up to two chunks in memory.
const IN_FLIGHT: usize = 8;

// The height and the source key of the cell at one publication.
struct Reading {
    cell: Window,
    height: f32,
    key: Option<f32>,
}

// Pin each publication once for both catalog entries and both value reads.
async fn publication(
    world: &World,
    id: &SnapshotId,
    layer: &str,
    keys: Option<&str>,
    q: &Query<'_>,
) -> Result<Reading> {
    let version = VersionInfo::SnapshotId(id.clone());
    let session = world.repository().readonly_session(&version).await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    let elevation = World::layer_info_in(&store, layer).await?;
    if elevation.units != "m" {
        return Err(format!("{layer} must use metres (m) at {id}").into());
    }
    if let Some(name) = keys {
        let source = World::layer_info_in(&store, name).await?;
        if source.native != elevation.native
            || source.data_type != DataType::UInt8
            || source.units != "1"
        {
            return Err(
                format!("expected a matching dimensionless uint8 source layer at {id}").into(),
            );
        }
    }
    let cell = Window::at_point(q.lon, q.lat, elevation.native)?;
    let height = World::read_in(&store, layer, cell);
    let (height, key) = match keys {
        Some(name) => {
            let (height, key) = tokio::try_join!(height, World::read_in(&store, name, cell))?;
            (height[0], Some(key[0]))
        }
        None => (height.await?[0], None),
    };
    Ok(Reading { cell, height, key })
}

async fn trace<'a>(world: &World, input: &'a Value, q: &Query<'a>) -> Result<Report<'a>> {
    let catalog = manifest::load(input, q)?;
    let zone = Zone::at(q.lon, q.lat)?;
    let mut rows = Vec::with_capacity(catalog.entries.len());
    let mut previous = None;
    let mut native: Option<Level> = None;
    // Overlap the requests of several publications, but keep their order, so the
    // first one with a problem decides the error.
    let mut readings = stream::iter(&catalog.entries)
        .map(|entry| publication(world, &entry.id, catalog.layer, catalog.keys, q))
        .buffered(IN_FLIGHT);
    for entry in &catalog.entries {
        let id = &entry.id;
        let reading = readings.next().await.ok_or("missing publication")??;
        if *native.get_or_insert(reading.cell.level()) != reading.cell.level() {
            return Err(format!("native resolution changed at {id}").into());
        }
        let value = reading.height;
        if value.is_infinite() {
            return Err(format!("infinite elevation at {id}").into());
        }
        let height = value.is_finite().then_some(f64::from(value));
        let mut key = None;
        let mut source = None;
        if let Some(code) = reading.key {
            if code.is_nan() != value.is_nan() {
                return Err(format!("height and source coverage differ at {id}").into());
            }
            if code.is_finite() {
                let survey = catalog
                    .sources
                    .get(code as usize)
                    .ok_or_else(|| format!("unlisted source key {code} at {id}"))?;
                if manifest::field(survey, "acquired")? > entry.published {
                    return Err(format!("source acquired after publication at {id}").into());
                }
                key = Some(code as u8);
                source = Some(survey);
            }
        }
        let delta = previous.zip(height).map(|(a, b)| b - a);
        let change = match (previous, height) {
            (None, Some(_)) if rows.is_empty() => "baseline",
            (None, Some(_)) => "coverage_gained",
            (Some(_), None) => "coverage_lost",
            (None, None) => "missing",
            (Some(a), Some(b)) if b > a => "higher",
            (Some(a), Some(b)) if b < a => "lower",
            _ => "unchanged",
        };
        rows.push(Sample {
            snapshot: id.to_string(),
            published: entry.published,
            event: entry.event,
            height_m: height,
            delta_m: delta,
            change,
            source_key: key,
            source,
        });
        previous = height;
    }
    Ok(Report {
        longitude: q.lon,
        latitude: q.lat,
        zone: zone.to_string(),
        from: q.from,
        to: q.to,
        layer: catalog.layer,
        source_layer: catalog.keys,
        vertical_reference: catalog.reference,
        native: native.ok_or("empty history")?.to_string(),
        samples: rows,
    })
}

/// Parse the number that the usage text calls `name`.
pub(crate) fn number<T: FromStr<Err: Display>>(name: &str, text: &str) -> Result<T> {
    text.parse()
        .map_err(|e| format!("invalid {name} {text:?} ({e})").into())
}

fn create_output(dir: &str) -> Result<&Path> {
    fs::create_dir(dir)
        .map_err(|e| format!("cannot create {dir:?} ({e}), choose a new directory"))?;
    Ok(Path::new(dir))
}

// The caller opens the repository, since the CLI also accepts S3 addresses.
pub(crate) async fn run<'a>(
    args: &[&'a str],
    open: impl AsyncFn(&str) -> Result<World>,
) -> Result<(&'a Path, Value)> {
    let input;
    let (output, report) = match args {
        ["demo", dir] => {
            let root = create_output(dir)?;
            let storage = icechunk::new_local_filesystem_storage(&root.join("icechunk")).await?;
            let repo = Repository::create(storage).execute().await?;
            let world = World::create(repo).await?;
            input = seed(&world).await?;
            fs::write(
                root.join("manifest.json"),
                serde_json::to_vec_pretty(&input)?,
            )?;
            (root, trace(&world, &input, &DEMO).await?)
        }
        ["read", repo, file, lon, lat, from, to, dir] => {
            let q = Query {
                lon: number("LON", lon)?,
                lat: number("LAT", lat)?,
                from,
                to,
            };
            let read = || -> Result<Value> { Ok(serde_json::from_slice(&fs::read(file)?)?) };
            input = read().map_err(|e| format!("cannot read manifest {file:?} ({e})"))?;
            let report = trace(&open(repo).await?, &input, &q).await?;
            (create_output(dir)?, report)
        }
        _ => {
            return Err(
                "expected demo NEW_DIR or read REPO MANIFEST LON LAT FROM TO NEW_DIR".into(),
            );
        }
    };
    let mut json = BufWriter::new(fs::File::create(output.join("history.json"))?);
    serde_json::to_writer_pretty(&mut json, &report)?;
    json.flush()?;
    fs::write(output.join("history.svg"), chart::render(&report))?;
    let last = report.samples.last().ok_or("empty history")?;
    let summary = json!({
        "output": output, "sample_count": report.samples.len(),
        "snapshot": last.snapshot, "published": last.published,
        "height_m": last.height_m, "source_key": last.source_key
    });
    Ok((output, summary))
}
