//! Local Grid62 commands. Each successful operation prints one JSON object.

mod bundle;
mod compare;
mod comparison;
mod history;
mod sites;
mod storage;

use comparison::{fixture, raster, regions, sample as common, totals};
use history::number;
use storage::open;

use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fs::{self, File},
    io::{BufReader, BufWriter},
    iter,
    path::Path,
    process::ExitCode,
    time::UNIX_EPOCH,
};

use grid62::{
    DataType, GeoTiff, GeoTiffReader, Import, Level, MosaicGrid, NoDataPolicy, OverviewStatus,
    Reduction, SnapshotId, Window, World, Zone,
    icechunk::{format::Path as ZarrPath, repository::VersionInfo},
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tiff::encoder::colortype::Gray32Float;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "Grid62 local raster tools
  grid62 demo-bundle NEW_FILE.zip
  grid62 history demo NEW_DIR
  grid62 history read REPO MANIFEST LON LAT FROM TO NEW_DIR
  grid62 init NEW_DIR
  grid62 create-layer DIR NAME LEVEL UNITS [--type float32|uint8|int16|uint16]
  grid62 inspect DIR [--snapshot ID]
  grid62 import DIR NAME INPUT.tif --expect ID [--stream BYTES [--no-data preserve|clear]]
  grid62 compare DIR NAME BEFORE AFTER REQUEST.json NEW_DIR
      [--before-footprint A.geojson] [--after-footprint B.geojson] [--sites SITES.geojson] [--qgis]
  grid62 overviews DIR NAME mean|mode [--rebuild]
  grid62 export DIR NAME WEST SOUTH EAST NORTH ROWS COLS NEW_FILE.json|NEW_FILE.tif
      [--snapshot ID] [--level LEVEL]

DIR and REPO also accept s3://BUCKET/PREFIX in a build with S3 support.
LEVEL is a Grid62 cell size such as 1m, 50m or 1km. Bounds are WGS 84 degrees.
History uses YYYY-MM-DD publication dates. Set FROM and TO equal for one day.
Use inspect to get the current snapshot ID. Import updates main in one commit.
Overviews stores coarser levels for export --level. Run it again after an import.
Compare accepts a WGS 84 UTM analysis grid. See cli/README.md for the request.
Import fails if anything else is saved before it finishes.
Compare, export, history and init require a new path.";

fn level(text: &str) -> Result<Level> {
    Level::ALL
        .into_iter()
        .find(|l| l.to_string() == text)
        .ok_or_else(|| format!("unknown cell size {text:?}, use a Grid62 level such as 50m").into())
}

fn data_type(text: &str) -> Result<DataType> {
    Ok(match text {
        "float32" => DataType::Float32,
        "uint8" => DataType::UInt8,
        "int16" => DataType::Int16,
        "uint16" => DataType::UInt16,
        _ => {
            return Err(format!(
                "unknown storage type {text:?}, use float32, uint8, int16 or uint16"
            )
            .into());
        }
    })
}

fn id(text: &str) -> Result<SnapshotId> {
    SnapshotId::try_from(text).map_err(|_| format!("invalid snapshot ID {text:?}").into())
}

async fn selected(world: &World, options: &[&str]) -> Result<SnapshotId> {
    match options {
        [] => Ok(world.latest().await?),
        ["--snapshot", value] => id(value),
        _ => Err(USAGE.into()),
    }
}

// Only inspect needs the full catalog, including the raw Zarr descriptions.
async fn layers(world: &World, snapshot: &SnapshotId) -> Result<BTreeMap<String, Value>> {
    let session = world
        .repository()
        .readonly_session(&VersionInfo::SnapshotId(snapshot.clone()))
        .await?;
    let root = session.get_group(&ZarrPath::root()).await?;
    let metadata: Value = serde_json::from_slice(&root.user_data)?;
    if metadata["attributes"]["grid62:version"] != 1 {
        return Err(format!("snapshot {snapshot} does not contain a Grid62 v1 grid").into());
    }
    let parent = ZarrPath::try_from("/layers")?;
    let mut layers = BTreeMap::new();
    for node in session.list_nodes(&parent).await? {
        let node = node?;
        if node.path.parent().as_ref() != Some(&parent) {
            continue;
        }
        let name = node.path.name().ok_or("missing layer name")?;
        let metadata: Value = serde_json::from_slice(&node.user_data)?;
        let layer = &metadata["attributes"]["utm:layer"];
        if layer["name"] != name {
            return Err(format!("invalid layer description at {}", node.path).into());
        }
        layers.insert(name.to_owned(), layer.clone());
    }
    Ok(layers)
}

async fn layer(world: &World, snapshot: &SnapshotId, name: &str) -> Result<(Level, String)> {
    match world.layer_info_at(snapshot, name).await {
        Ok(info) => Ok((info.native, info.units)),
        Err(grid62::Error::NoLayer(_)) => Err(format!(
            "no layer {name:?} at {snapshot}, use grid62 inspect to list available layers"
        )
        .into()),
        Err(error) => Err(error.into()),
    }
}

// Returns the values and the fields that describe them in every output.
async fn sample_overview(
    world: &World,
    snapshot: &SnapshotId,
    name: &str,
    size: Level,
    grid: &MosaicGrid,
) -> Result<(Vec<f32>, Map<String, Value>)> {
    let view = world.at(snapshot).await?;
    let overview = match view.sample_overview(name, size, grid).await {
        Err(grid62::Error::NoLevel(..)) => {
            return Err(format!(
                "no {size} overview of {name:?} at {snapshot}, run grid62 overviews to store its levels"
            )
            .into());
        }
        overview => overview?,
    };
    let [level, source] = [size.to_string(), overview.source.to_string()];
    let entry = |code, finding| {
        let advice = "Export without --level, or run grid62 overviews and export the new snapshot.";
        let message = format!("{finding} {advice}");
        let facts = json!({"level": level, "source": source, "snapshot": snapshot.to_string()});
        json!([compare::diagnostic(code, &message, facts)])
    };
    let (status, diagnostics) = match view.overview_status(name).await? {
        OverviewStatus::Fresh => ("fresh", json!([])),
        OverviewStatus::Stale => {
            let finding = "Native cells were saved after the source of this overview, so it can show old values.";
            ("stale", entry("overview.stale", finding))
        }
        _ => {
            let finding =
                "The history does not show whether this overview matches the native cells.";
            ("unknown", entry("overview.unknown", finding))
        }
    };
    let reduction = overview.reduction.name();
    let mut fields = Map::new();
    fields.insert(
        "overview".into(),
        json!({"level": level, "source": source, "reduction": reduction, "status": status}),
    );
    fields.insert("diagnostics".into(), diagnostics);
    Ok((overview.values, fields))
}

fn check_expected(expected: &SnapshotId, actual: &SnapshotId) -> Result<()> {
    if actual != expected {
        return Err(
            format!("main is at {actual}, run grid62 inspect before retrying this import").into(),
        );
    }
    Ok(())
}

// Preparing a GeoTIFF can take time. Check the actual session before staging
// pixels and report its base even when the survey leaves the layer unchanged.
async fn checked_import(world: &World, expected: &SnapshotId) -> Result<(Import, SnapshotId)> {
    let writer = world.begin_import().await?;
    check_expected(expected, writer.base())?;
    let previous = writer.base().clone();
    Ok((writer, previous))
}

#[derive(Serialize)]
struct Raster<'a> {
    snapshot: String,
    layer: &'a str,
    units: String,
    crs: &'static str,
    bounds: [f64; 4],
    shape: [usize; 2],
    // The `overview` and its `diagnostics`, empty for native cells.
    #[serde(flatten)]
    origin: &'a Map<String, Value>,
    values: &'a [f32],
}

/// Write a new file. It gets its name once it is complete, so a command that fails or
/// is stopped leaves no part of it under `path`.
pub(crate) fn create(
    path: &str,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    // With the time in it, this name is new even if a stopped command has left a part.
    let part = format!("{path}.{}.part", UNIX_EPOCH.elapsed()?.as_nanos());
    let complete = || -> Result<()> {
        let mut file = BufWriter::new(File::create_new(&part)?);
        write(&mut file)?;
        file.into_inner()?;
        // Unlike a rename, a link never replaces a file. Some drives have no links.
        match fs::hard_link(&part, path) {
            Err(_) if fs::symlink_metadata(path).is_err() => Ok(fs::rename(&part, path)?),
            linked => Ok(linked?),
        }
    };
    let created = complete();
    let _ = fs::remove_file(&part);
    created.map_err(|e| format!("cannot create {path:?} ({e}), choose a new output path").into())
}

impl Raster<'_> {
    fn save_json(&self, path: &str) -> Result<()> {
        // JSON encodes NaN as null. Never conflate infinite measurements with gaps.
        if self.values.iter().any(|v| v.is_infinite()) {
            return Err("JSON cannot represent infinite samples, choose a different area".into());
        }
        create(path, |file| Ok(serde_json::to_writer(file, self)?))
    }

    // Describe the values in the same JSON fields as `save_json`. TIFF text
    // is ASCII, so escape every other character.
    fn save_geotiff(&self, path: &str, grid: &MosaicGrid) -> Result<()> {
        let mut fields =
            json!({"snapshot": self.snapshot, "layer": self.layer, "units": self.units});
        for (name, value) in self.origin {
            fields[name] = value.clone();
        }
        let mut description = String::new();
        for c in fields.to_string().chars() {
            if c.is_ascii() {
                description.push(c);
            } else {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    description += &format!("\\u{unit:04x}");
                }
            }
        }
        let values = self.values.iter().copied();
        create(path, |file| {
            raster::band::<Gray32Float>(file, grid, &description, Some("nan"), values)
        })
    }
}

async fn run(args: &[&str]) -> Result<Value> {
    match args {
        ["demo-bundle", output] => bundle::run(output).await,
        ["history", options @ ..] => {
            let (_, summary) = history::run(options, open).await?;
            Ok(summary)
        }
        ["init", dir] => {
            let world = storage::create(dir).await?;
            Ok(json!({"snapshot": world.latest().await?.to_string()}))
        }
        ["create-layer", dir, name, size, units, options @ ..] => {
            let ty = match options {
                [] => DataType::Float32,
                ["--type", ty] => data_type(ty)?,
                _ => return Err(USAGE.into()),
            };
            let size = level(size)?;
            let world = open(dir).await?;
            let snapshot = world.create_layer_with_type(name, size, units, ty).await?;
            Ok(json!({"snapshot": snapshot.to_string(), "layer": name}))
        }
        ["inspect", dir, options @ ..] => {
            let world = open(dir).await?;
            let snapshot = selected(&world, options).await?;
            let info = world.repository().lookup_snapshot(&snapshot).await?;
            let catalog = layers(&world, &snapshot).await?;
            Ok(json!({
                "snapshot": snapshot.to_string(),
                "parent": info.parent_id.map(|p| p.to_string()),
                "message": info.message,
                "layers": catalog
            }))
        }
        [
            "compare",
            dir,
            name,
            before,
            after,
            request,
            output,
            options @ ..,
        ] => {
            let ids = [id(before)?, id(after)?];
            compare::run(
                dir,
                name,
                ids,
                request,
                Path::new(output),
                options,
                common::TILE_CELLS,
            )
            .await
        }
        [
            "import",
            dir,
            name,
            input,
            "--expect",
            expected,
            options @ ..,
        ] => {
            let world = open(dir).await?;
            let expected = id(expected)?;
            check_expected(&expected, &world.latest().await?)?;
            let (size, _) = layer(&world, &expected, name).await?;
            let file = File::open(input).map_err(|e| format!("cannot open {input:?} ({e})"))?;
            let reader = BufReader::new(file);
            let failed = |e: &dyn Error| format!("cannot import {input:?} ({})", describe(e));
            let (previous, snapshot) = match options {
                [] => {
                    let raster = GeoTiff::read(reader).map_err(|e| failed(&e))?;
                    let (writer, previous) = checked_import(&world, &expected).await?;
                    let snapshot = writer
                        .write_from(name, raster.bounds(), size, |lon, lat| {
                            raster.sample(lon, lat)
                        })
                        .await
                        .map_err(|e| failed(&e))?;
                    (previous, snapshot)
                }
                ["--stream", bytes, policy @ ..] => {
                    let policy = match policy {
                        [] | ["--no-data", "preserve"] => NoDataPolicy::Preserve,
                        ["--no-data", "clear"] => NoDataPolicy::Clear,
                        _ => return Err(USAGE.into()),
                    };
                    let mut raster = GeoTiffReader::new(reader, number("BYTES", bytes)?)
                        .map_err(|e| failed(&e))?;
                    let (writer, previous) = checked_import(&world, &expected).await?;
                    let snapshot = writer
                        .write_geotiff_with_policy(name, size, &mut raster, policy)
                        .await
                        .map_err(|e| failed(&e))?;
                    (previous, snapshot)
                }
                _ => return Err(USAGE.into()),
            };
            Ok(
                json!({"snapshot": snapshot.to_string(), "previous": previous.to_string(), "layer": name}),
            )
        }
        ["overviews", dir, name, method, options @ ..] => {
            let method = [Reduction::Mean, Reduction::Mode]
                .into_iter()
                .find(|r| r.name() == *method)
                .ok_or_else(|| format!("unknown reduction {method:?}, use mean or mode"))?;
            let world = open(dir).await?;
            let (native, _) = layer(&world, &world.latest().await?, name).await?;
            let snapshot = match options {
                [] => world.refresh_overviews(name, method).await?,
                ["--rebuild"] => world.rebuild_overviews(name, method).await?,
                _ => return Err(USAGE.into()),
            };
            // Every zone and level of a build records the same source.
            let cell = Window::new(Zone::new(1)?, Level::Km1, 0, 0, 1, 1)?;
            let source = world.read_overview_at(&snapshot, name, cell).await?.source;
            let levels: Vec<_> = iter::successors(native.parent(), |(level, _)| level.parent())
                .map(|(level, _)| level.to_string())
                .collect();
            Ok(json!({
                "snapshot": snapshot.to_string(),
                "source": source.to_string(),
                "layer": name,
                "reduction": method.name(),
                "levels": levels
            }))
        }
        [
            "export",
            dir,
            name,
            w,
            s,
            e,
            n,
            rows,
            cols,
            output,
            options @ ..,
        ] => {
            let bounds = [
                number("WEST", w)?,
                number("SOUTH", s)?,
                number("EAST", e)?,
                number("NORTH", n)?,
            ];
            let shape = [number("ROWS", rows)?, number("COLS", cols)?];
            let geotiff = Path::new(output)
                .extension()
                .is_some_and(|ext| ["tif", "tiff"].iter().any(|t| ext.eq_ignore_ascii_case(t)));
            let [west, _, east, _] = bounds;
            if geotiff && (east < west || west < -180. || east > 180.) {
                return Err(
                    "a GeoTIFF cannot cross the date line, export each side to its own file".into(),
                );
            }
            if Path::new(output).exists() {
                return Err(format!("{output:?} exists, choose a new output path").into());
            }
            let (size, options) = match options {
                ["--level", size, rest @ ..] | [rest @ .., "--level", size] => {
                    (Some(level(size)?), rest)
                }
                _ => (None, options),
            };
            let world = open(dir).await?;
            let snapshot = selected(&world, options).await?;
            let (native, units) = layer(&world, &snapshot, name).await?;
            let grid = MosaicGrid::geographic(bounds, shape)?;
            let size = size.unwrap_or(native);
            let (values, origin) = if size == native {
                let values = world.at(&snapshot).await?.sample(name, &grid).await?;
                (values, Map::new())
            } else {
                sample_overview(&world, &snapshot, name, size, &grid).await?
            };
            let raster = Raster {
                snapshot: snapshot.to_string(),
                layer: name,
                units,
                crs: "EPSG:4326",
                bounds,
                shape,
                origin: &origin,
                values: &values,
            };
            if geotiff {
                raster.save_geotiff(output, &grid)?;
            } else {
                raster.save_json(output)?;
            }
            let mut summary =
                json!({"snapshot": snapshot.to_string(), "output": output, "shape": shape});
            for (name, value) in origin {
                summary[name] = value;
            }
            Ok(summary)
        }
        _ => Err(USAGE.into()),
    }
}

// Add the innermost cause, which names a missing S3 region or credential.
// Icechunk ends its own messages with a trace that is empty here.
fn describe(error: &dyn Error) -> String {
    let text = |error: &dyn Error| {
        let text = error.to_string();
        text.split("\n\ncontext:")
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let message = text(error);
    let mut cause = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    let cause = text(cause);
    if message.contains(&cause) {
        message
    } else {
        format!("{message}, {cause}")
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Ok(args) = env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect::<std::result::Result<Vec<_>, _>>()
    else {
        eprintln!("Grid62 expects UTF-8 arguments");
        return ExitCode::FAILURE;
    };
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if matches!(args.as_slice(), ["-h" | "--help"]) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(&args).await {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("grid62 failed with {}", describe(&*error));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grid62::icechunk::{self, Repository};

    #[tokio::test]
    async fn named_lookup_skips_unrelated_malformed_layers() -> Result<()> {
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let storage = icechunk::new_in_memory_storage().await?;
        let repo = Repository::create(storage).execute().await?;
        let world = World::create(repo).await?;
        world.create_layer("height", Level::M10, "m").await?;
        let session = world.repository().writable_session("main").await?;
        let store = icechunk::Store::from_session(Arc::new(RwLock::new(session))).await;
        let group = r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#;
        store.set("layers/broken/zarr.json", group.into()).await?;
        let id = store
            .session()
            .write()
            .await
            .commit("Add an incomplete layer")
            .execute()
            .await?;
        assert_eq!(
            layer(&world, &id, "height").await?,
            (Level::M10, "m".into())
        );
        assert!(layer(&world, &id, "broken").await.is_err());
        assert!(layers(&world, &id).await.is_err());
        Ok(())
    }

    #[test]
    fn a_file_that_appears_during_an_export_stays() -> Result<()> {
        let path = env::temp_dir().join(format!("grid62-export-{}", std::process::id()));
        let path = path.to_str().unwrap();
        let export = create(path, |_| Ok(fs::write(path, "other")?));
        let left = fs::read(path)?;
        fs::remove_file(path)?;
        assert_eq!(left, b"other");
        assert!(export.unwrap_err().to_string().contains("new output path"));
        Ok(())
    }

    #[tokio::test]
    async fn import_rechecks_the_writer_after_main_moves() -> Result<()> {
        let store = icechunk::new_in_memory_storage().await?;
        let repo = Repository::create(store).execute().await?;
        let world = World::create(repo).await?;
        let expected = world.create_layer("height", Level::M10, "m").await?;
        check_expected(&expected, &world.latest().await?)?;

        // Simulate another commit while the CLI prepares its input.
        let newer = world.create_layer("depth", Level::M10, "m").await?;
        let Err(error) = checked_import(&world, &expected).await else {
            panic!("accepted an import based on an unexpected snapshot");
        };
        assert!(error.to_string().contains(&format!("main is at {newer}")));
        assert_eq!(world.latest().await?, newer);
        Ok(())
    }
}
