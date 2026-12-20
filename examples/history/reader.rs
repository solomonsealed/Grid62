//! Shared point history reader for the CLI and standalone example.

#[path = "chart.rs"]
mod chart;
#[path = "manifest.rs"]
mod manifest;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;

use std::{fs, path::Path};

use grid62::{DataType, Level, MosaicGrid, Patch, SnapshotId, Window, World, Zone, icechunk};
use icechunk::{Repository, repository::VersionInfo};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Query<'a> {
    lon: f64,
    lat: f64,
    from: &'a str,
    to: &'a str,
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

// Resolve native resolution and units on the same snapshot as the sample.
// Grid62 also checks the complete layer and array metadata when reading.
async fn native(world: &World, id: &SnapshotId, layer: &str, keys: Option<&str>) -> Result<Level> {
    let version = VersionInfo::SnapshotId(id.clone());
    let session = world.repository().readonly_session(&version).await?;
    let metadata = async |name: &str| -> Result<Value> {
        let path = icechunk::format::Path::try_from(format!("/layers/{name}").as_str())?;
        let group = session.get_group(&path).await?;
        let node: Value = serde_json::from_slice(&group.user_data)?;
        Ok(node["attributes"]["utm:layer"].clone())
    };
    let elevation = metadata(layer).await?;
    if elevation["variables"][0]["units"] != "m" {
        return Err(format!("{layer} must use metres (m) at {id}").into());
    }
    if let Some(name) = keys {
        let source = metadata(name).await?;
        let variable = &source["variables"][0];
        if source["native"] != elevation["native"]
            || variable["data_type"] != "uint8"
            || variable["units"] != "1"
        {
            return Err(
                format!("expected a matching dimensionless uint8 source layer at {id}").into(),
            );
        }
    }
    Level::ALL
        .into_iter()
        .find(|l| elevation["native"] == l.to_string())
        .ok_or_else(|| format!("unknown native resolution at {id}").into())
}

async fn trace(world: &World, input: &Value, q: &Query<'_>) -> Result<Value> {
    let catalog = manifest::load(input, q)?;
    let zone = Zone::at(q.lon, q.lat)?;
    // Only the centre is sampled. A tiny symmetric affine keeps the extent
    // within geographic bounds even at a pole (at f64 precision).
    let half = f64::EPSILON;
    let grid = MosaicGrid::new(
        4326,
        [2. * half, 0., q.lon - half, 0., -2. * half, q.lat + half],
        [1, 1],
    )?;
    let mut rows = Vec::new();
    let mut previous = None;
    let mut level = None;
    for entry in &catalog.entries {
        let id = &entry.id;
        let native = native(world, id, catalog.layer, catalog.keys).await?;
        if level.replace(native).is_some_and(|old| old != native) {
            return Err(format!("native resolution changed at {id}").into());
        }
        let value = world.mosaic_on_at(id, catalog.layer, native, &grid).await?[0];
        if value.is_infinite() {
            return Err(format!("infinite elevation at {id}").into());
        }
        let height = value.is_finite().then_some(f64::from(value));
        let mut key = None;
        let mut source = None;
        if let Some(name) = catalog.keys {
            let code = world.mosaic_on_at(id, name, native, &grid).await?[0];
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
        rows.push(json!({
            "snapshot":id.to_string(), "published":entry.published, "event":entry.event,
            "height_m":height, "delta_m":delta, "change":change, "source_key":key, "source":source
        }));
        previous = height;
    }
    Ok(json!({
        "longitude":q.lon, "latitude":q.lat, "zone":zone.to_string(),
        "from":q.from, "to":q.to, "layer":catalog.layer, "source_layer":catalog.keys,
        "vertical_reference":catalog.reference, "native":level.unwrap().to_string(), "samples":rows
    }))
}

fn create_output(dir: &str) -> Result<&Path> {
    fs::create_dir(dir)
        .map_err(|e| format!("cannot create {dir:?} ({e}), choose a new directory"))?;
    Ok(Path::new(dir))
}

pub(crate) async fn run<'a>(args: &[&'a str]) -> Result<(&'a Path, Value)> {
    let (output, report) = match args {
        ["demo", dir] => {
            let root = create_output(dir)?;
            let storage = icechunk::new_local_filesystem_storage(&root.join("icechunk")).await?;
            let repo = Repository::create(None, storage, Default::default(), None, true).await?;
            let world = World::create(repo).await?;
            let input = seed(&world).await?;
            fs::write(
                root.join("manifest.json"),
                serde_json::to_vec_pretty(&input)?,
            )?;
            (root, trace(&world, &input, &DEMO).await?)
        }
        ["read", path, file, lon, lat, from, to, dir] => {
            let path = Path::new(path);
            if !path.is_dir() {
                return Err("missing local repository".into());
            }
            let q = Query {
                lon: lon.parse()?,
                lat: lat.parse()?,
                from,
                to,
            };
            let input = serde_json::from_slice(&fs::read(file)?)?;
            let storage = icechunk::new_local_filesystem_storage(path).await?;
            let world =
                World::open(Repository::open(None, storage, Default::default()).await?).await?;
            let report = trace(&world, &input, &q).await?;
            (create_output(dir)?, report)
        }
        _ => {
            return Err(
                "expected demo NEW_DIR or read REPO MANIFEST LON LAT FROM TO NEW_DIR".into(),
            );
        }
    };
    fs::write(
        output.join("history.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    fs::write(output.join("history.svg"), chart::render(&report))?;
    Ok((output, report))
}
