//! Drive the installed-style binary against a fresh local Icechunk repository.

#[path = "../../tests/support/geotiff.rs"]
mod geotiff;

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use grid62::{
    GeoTiff,
    icechunk::{self, ops::expiration::ExpiredRefAction},
};
use serde_json::{Value, json};
use tiff::{decoder::Decoder, tags::Tag};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        // The tests start together, and two of them can read the same time.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("grid62-cli-{}-{stamp}-{next}", process::id());
        let dir = env::temp_dir().join(name);
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_grid62"))
            .current_dir(&self.0)
            .args(args)
            .output()?)
    }

    fn success(&self, args: &[&str]) -> Result<Value> {
        let output = self.run(args)?;
        assert!(
            output.status.success(),
            "{args:?} failed with {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn failure(&self, args: &[&str], expected: &str) -> Result<()> {
        let output = self.run(args)?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let message = String::from_utf8(output.stderr)?;
        assert!(message.contains(expected), "{args:?} produced {message:?}");
        Ok(())
    }

    fn raster(&self, name: &str) -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(self.0.join(name))?)?)
    }

    fn description(&self, name: &str) -> Result<Value> {
        let mut tiff = Decoder::new(fs::File::open(self.0.join(name))?)?;
        let text = tiff.get_tag_ascii_string(Tag::ImageDescription)?;
        Ok(serde_json::from_str(&text)?)
    }

    fn check_replay(&self, original: &str, replay: &str) -> Result<()> {
        let manifest = self.raster(&format!("{original}/manifest.json"))?;
        assert_eq!(manifest["request_file"], "request.json");
        let files = manifest["files"].as_array().unwrap();
        assert!(files.contains(&json!("request.json")));
        let names: BTreeSet<_> = files
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .chain(["manifest.json".to_owned()])
            .collect();
        for report in [original, replay] {
            let found: std::io::Result<BTreeSet<_>> = fs::read_dir(self.0.join(report))?
                .map(|entry| Ok(entry?.file_name().into_string().unwrap()))
                .collect();
            assert_eq!(found?, names, "{report}");
        }
        for name in &names {
            assert!(
                fs::read(self.0.join(original).join(name))?
                    == fs::read(self.0.join(replay).join(name))?,
                "{name} changed on replay"
            );
        }
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn import_across_a_seam_and_compare_pinned_exports() -> Result<()> {
    let cli = Scratch::new()?;
    let input = geotiff::fixture(4326, 1, geotiff::STEP, 0., [12.5, -8., 37., -9999.])?;
    fs::write(cli.0.join("dem.tif"), input.into_inner())?;

    cli.failure(&["inspect", "repo"], "grid62 init")?;
    assert!(!cli.0.join("repo").exists());
    let init = cli.success(&["init", "repo"])?;
    cli.failure(&["init", "repo"], "new directory")?;
    let created = cli.success(&["create-layer", "repo", "height", "1km", "m"])?;
    let before = created["snapshot"].as_str().unwrap();
    let empty = cli.success(&["inspect", "repo"])?;
    assert_eq!(empty["snapshot"], before);
    assert_eq!(empty["parent"], init["snapshot"]);
    let layer = &empty["layers"]["height"];
    assert_eq!(layer["native"], "1km");
    assert_eq!(layer["variables"][0]["units"], "m");

    let import = ["import", "repo", "height", "dem.tif", "--expect", before];
    let imported = cli.success(&import)?;
    let after = imported["snapshot"].as_str().unwrap();
    assert_ne!(after, before);
    assert_eq!(imported["previous"], before);
    assert_eq!(
        cli.success(&["inspect", "repo", "--snapshot", before])?,
        empty
    );

    let export = [
        "export",
        "repo",
        "height",
        "11.984375",
        "-0.015625",
        "12.015625",
        "0.015625",
        "2",
        "2",
    ];
    let mut previous = export.to_vec();
    previous.extend(["old.json", "--snapshot", before]);
    cli.success(&previous)?;
    let original = cli.raster("old.json")?;
    assert_eq!(original["values"], json!([null, null, null, null]));
    assert_eq!(original["snapshot"], before);

    let mut latest = export.to_vec();
    latest.push("new.json");
    let summary = cli.success(&latest)?;
    assert_eq!(summary["snapshot"], after);
    let raster = cli.raster("new.json")?;
    assert_eq!(raster["values"], json!([12.5, -8.0, 37.0, null]));
    assert_eq!(raster["snapshot"], after);
    assert_eq!(raster["shape"], json!([2, 2]));
    assert_eq!(raster["crs"], "EPSG:4326");
    assert_eq!(raster["units"], "m");
    assert_eq!(
        raster["bounds"],
        json!([11.984375, -0.015625, 12.015625, 0.015625])
    );

    cli.failure(&latest, "new output path")?;
    assert_eq!(cli.raster("new.json")?, raster);
    cli.failure(&import, "main is at")?;
    fs::write(cli.0.join("broken.tif"), b"invalid TIFF")?;
    cli.failure(
        &["import", "repo", "height", "broken.tif", "--expect", after],
        "cannot import",
    )?;
    cli.failure(
        &["inspect", "repo", "--snapshot", "bad"],
        "invalid snapshot ID",
    )?;
    assert_eq!(cli.success(&["inspect", "repo"])?["snapshot"], after);
    Ok(())
}

#[test]
fn integer_layers_keep_class_codes_and_reject_the_reserved_one() -> Result<()> {
    use tiff::encoder::colortype::Gray8;

    let cli = Scratch::new()?;
    // The type is checked before the repository is opened.
    let unknown = [
        "create-layer",
        "repo",
        "cover",
        "1km",
        "1",
        "--type",
        "int32",
    ];
    cli.failure(&unknown, "float32, uint8, int16 or uint16")?;
    cli.success(&["init", "repo"])?;
    cli.failure(&unknown[..6], "grid62 create-layer")?;
    for ty in ["float32", "int16", "uint16", "uint8"] {
        cli.success(&["create-layer", "repo", ty, "1km", "1", "--type", ty])?;
    }
    let created = cli.success(&["inspect", "repo"])?;
    let layers = created["layers"].as_object().unwrap();
    assert_eq!(layers.len(), 4);
    for (ty, layer) in layers {
        assert_eq!(layer["variables"][0]["data_type"], *ty);
    }

    // Zero is a class. Only the declared no-data code is a gap.
    let raster = |name: &str, nodata: &str| -> Result<()> {
        let cells = [11, 0, 254, 255];
        let file = geotiff::typed_fixture::<Gray8>(4326, 1, geotiff::STEP, 0., cells, nodata)?;
        Ok(fs::write(cli.0.join(name), file.into_inner())?)
    };
    raster("cover.tif", "255")?;
    raster("full.tif", "-9999")?;
    let before = created["snapshot"].as_str().unwrap();
    let import = ["import", "repo", "uint8", "cover.tif", "--expect", before];
    let imported = cli.success(&import)?;
    let after = imported["snapshot"].as_str().unwrap();
    assert_ne!(after, before);
    let [w, s, e, n] = ["11.984375", "-0.015625", "12.015625", "0.015625"];
    cli.success(&[
        "export",
        "repo",
        "uint8",
        w,
        s,
        e,
        n,
        "2",
        "2",
        "cover.json",
    ])?;
    let exported = cli.raster("cover.json")?;
    assert_eq!(exported["values"], json!([11.0, 0.0, 254.0, null]));

    let full = ["import", "repo", "uint8", "full.tif", "--expect", after];
    let message = "\"full.tif\" (255 is outside the valid whole numbers for UInt8)";
    cli.failure(&full, message)?;
    cli.failure(&[&full[..], &["--stream", "8"]].concat(), message)?;
    assert_eq!(cli.success(&["inspect", "repo"])?["snapshot"], after);
    Ok(())
}

#[test]
fn overviews_follow_an_import_only_after_a_refresh() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let created = cli.success(&["create-layer", "repo", "height", "100m", "m"])?;
    let import = |values: [f32; 4], id: &str| -> Result<Value> {
        let file = geotiff::fixture(4326, 1, geotiff::STEP, 0., values)?;
        fs::write(cli.0.join("dem.tif"), file.into_inner())?;
        cli.success(&["import", "repo", "height", "dem.tif", "--expect", id])
    };
    // One pixel per quadrant, so any mean or mode keeps its value. A GeoTIFF of
    // the same cells must say the same about them.
    let export = |output: &str, options: &[&str]| -> Result<Value> {
        let bounds = ["11.984375", "-0.015625", "12.015625", "0.015625"];
        let save = |output: &str| {
            let mut args = vec!["export", "repo", "height"];
            args.extend(bounds);
            args.extend(["2", "2", output]);
            args.extend(options);
            cli.success(&args)
        };
        let tiff = output.replace(".json", ".tif");
        let found = [save(output)?, save(&tiff)?, cli.description(&tiff)?];
        let raster = cli.raster(output)?;
        for name in ["snapshot", "overview", "diagnostics"] {
            for fields in &found {
                assert_eq!(fields.get(name), raster.get(name));
            }
        }
        Ok(raster)
    };
    // The only entry of an overview that is not fresh.
    let finding = |raster: &Value| -> Value {
        let entries = raster["diagnostics"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        let message = entries[0]["message"].as_str().unwrap();
        assert!(message.contains("without --level") && message.contains("grid62 overviews"));
        json!([entries[0]["code"], entries[0]["facts"]])
    };
    let old = json!([12.5, -8.0, 37.0, null]);
    let new = json!([1.0, 2.0, 37.0, 4.0]);
    let survey = import(
        [12.5, -8., 37., -9999.],
        created["snapshot"].as_str().unwrap(),
    )?;
    let survey = survey["snapshot"].as_str().unwrap();
    cli.failure(
        &[
            "export", "repo", "height", "0", "0", "1", "1", "2", "2", "x.json", "--level", "1km",
        ],
        "run grid62 overviews",
    )?;
    assert!(!cli.0.join("x.json").exists());

    let mean = ["overviews", "repo", "height", "mean"];
    let built = cli.success(&mean)?;
    let first = built["snapshot"].as_str().unwrap();
    assert_ne!(first, survey);
    assert_eq!(
        built,
        json!({
            "snapshot": first, "source": survey, "layer": "height",
            "reduction": "mean", "levels": ["500m", "1km"]
        })
    );
    // An edit of another layer leaves the overviews current.
    let other = cli.success(&["create-layer", "repo", "depth", "1km", "m"])?;
    let unchanged = cli.success(&mean)?;
    assert_eq!(unchanged["snapshot"], other["snapshot"]);
    assert_eq!(unchanged["source"], survey);
    assert_eq!(
        cli.success(&["inspect", "repo"])?["snapshot"],
        other["snapshot"]
    );

    let coarse = export("coarse.json", &["--level", "1km"])?;
    assert_eq!(coarse["values"], old);
    assert_eq!(
        coarse["overview"],
        json!({"level": "1km", "source": survey, "reduction": "mean", "status": "fresh"})
    );
    assert_eq!(coarse["diagnostics"], json!([]));
    let native = export("native.json", &["--level", "100m"])?;
    assert_eq!(native["values"], old);
    assert!(native.get("overview").is_none() && native.get("diagnostics").is_none());

    // The overview shows the first survey until the refresh, and says so.
    let repeat = import([1., 2., -9999., 4.], other["snapshot"].as_str().unwrap())?;
    assert_eq!(export("latest.json", &[])?["values"], new);
    let stale = export("stale.json", &["--level", "500m"])?;
    assert_eq!(stale["values"], old);
    assert_eq!(stale["overview"]["source"], survey);
    assert_eq!(stale["overview"]["status"], "stale");
    let facts = json!({"level": "500m", "source": survey, "snapshot": repeat["snapshot"]});
    assert_eq!(finding(&stale), json!(["overview.stale", facts]));
    let first_build = export("first.json", &["--snapshot", first, "--level", "500m"])?;
    assert_eq!(first_build["overview"]["status"], "fresh");
    assert_eq!(
        cli.success(&["inspect", "repo"])?["snapshot"],
        repeat["snapshot"]
    );
    let refreshed = cli.success(&mean)?;
    assert_eq!(refreshed["source"], repeat["snapshot"]);
    let fresh = export("fresh.json", &["--level", "500m"])?;
    assert_eq!(fresh["values"], new);
    assert_eq!(fresh["overview"]["source"], repeat["snapshot"]);
    assert_eq!(fresh["overview"]["status"], "fresh");
    let pinned = ["--snapshot", first, "--level", "500m"];
    assert_eq!(export("pinned.json", &pinned)?["values"], old);

    // A forced rebuild or another method always writes every level again.
    let rebuilt = cli.success(&["overviews", "repo", "height", "mean", "--rebuild"])?;
    assert_eq!(rebuilt["source"], refreshed["snapshot"]);
    let mode = cli.success(&["overviews", "repo", "height", "mode"])?;
    assert_eq!(mode["source"], rebuilt["snapshot"]);
    let classes = export(
        "mode.json",
        &[
            "--level",
            "500m",
            "--snapshot",
            mode["snapshot"].as_str().unwrap(),
        ],
    )?;
    assert_eq!(classes["values"], new);
    assert_eq!(classes["overview"]["reduction"], "mode");
    assert_eq!(classes["overview"]["status"], "fresh");

    for (args, message) in [
        (
            ["overviews", "repo", "height", "median"],
            "use mean or mode",
        ),
        (["overviews", "repo", "width", "mean"], "no layer \"width\""),
        (
            ["overviews", "repo", "depth", "mean"],
            "1km is the coarsest level",
        ),
    ] {
        cli.failure(&args, message)?;
    }
    cli.failure(
        &["overviews", "repo", "height", "mean", "--force"],
        "[--rebuild]",
    )?;
    assert_eq!(
        cli.success(&["inspect", "repo"])?["snapshot"],
        mode["snapshot"]
    );

    // Without the history, nothing vouches for the same cells.
    expire(&cli.0.join("repo"))?;
    let unknown = export("unknown.json", &["--level", "500m"])?;
    assert_eq!(unknown["values"], new);
    assert_eq!(unknown["overview"]["status"], "unknown");
    let facts =
        json!({"level": "500m", "source": rebuilt["snapshot"], "snapshot": mode["snapshot"]});
    assert_eq!(finding(&unknown), json!(["overview.unknown", facts]));
    Ok(())
}

// Remove everything before the newest snapshot from the history.
#[tokio::main(flavor = "current_thread")]
async fn expire(repo: &Path) -> Result<()> {
    let storage = icechunk::new_local_filesystem_storage(repo).await?;
    let repo = icechunk::Repository::open(storage).execute().await?;
    let newest = repo.lookup_branch("main").await?;
    let config = repo.config();
    icechunk::ops::expiration::expire(
        repo.asset_manager().clone(),
        repo.lookup_snapshot(&newest).await?.flushed_at,
        ExpiredRefAction::Ignore,
        ExpiredRefAction::Ignore,
        config.repo_update_retries(),
        config.num_updates_per_repo_info_file(),
    )
    .await?;
    Ok(())
}

// A survey across 12°E with one gap, exported at 4 columns by 2 rows.
fn export_survey(cli: &Scratch, outputs: &[&str]) -> Result<()> {
    cli.success(&["init", "repo"])?;
    let created = cli.success(&["create-layer", "repo", "height", "500m", "m²"])?;
    let id = created["snapshot"].as_str().unwrap();
    let file = geotiff::fixture(4326, 1, geotiff::STEP, 0., [12.1, -8.3, 0., -9999.])?;
    fs::write(cli.0.join("dem.tif"), file.into_inner())?;
    cli.success(&["import", "repo", "height", "dem.tif", "--expect", id])?;
    cli.success(&["overviews", "repo", "height", "mean"])?;
    for output in outputs {
        let bounds = ["11.984375", "-0.015625", "12.015625", "0.015625"];
        let mut args = vec!["export", "repo", "height"];
        args.extend(bounds);
        args.extend(["2", "4", output]);
        cli.success(&args)?;
    }
    Ok(())
}

#[test]
fn geotiff_exports_match_json_on_the_same_grid() -> Result<()> {
    use tiff::decoder::DecodingResult;

    let cli = Scratch::new()?;
    export_survey(&cli, &["view.json", "view.tif", "view.TIFF"])?;
    let expected = cli.raster("view.json")?;
    let file = fs::read(cli.0.join("view.tif"))?;
    assert_eq!(fs::read(cli.0.join("view.TIFF"))?, file);
    let raster = GeoTiff::read(std::io::Cursor::new(&file))?;
    assert_eq!(json!(raster.bounds()), expected["bounds"]);
    let info = raster.info();
    assert_eq!(
        (info.epsg, info.registration, info.shape),
        (4326, 1, [2, 4])
    );
    let [dx, dy] = [1. / 128., 1. / 64.];
    assert_eq!(info.transform, [dx, 0., 11.984375, 0., -dy, 0.015625]);
    assert!(info.nodata.unwrap().is_nan());
    let mut gaps = 0;
    for (i, value) in expected["values"].as_array().unwrap().iter().enumerate() {
        let (row, col) = ((i / 4) as f64 + 0.5, (i % 4) as f64 + 0.5);
        let sample = raster.sample(11.984375 + col * dx, 0.015625 - row * dy);
        assert_eq!(sample, value.as_f64().map(|v| v as f32));
        gaps += usize::from(sample.is_none());
    }
    assert_eq!(gaps, 2);
    let snapshot = &expected["snapshot"];
    let mut description = json!({"snapshot": snapshot, "layer": "height", "units": "m²"});
    assert_eq!(cli.description("view.tif")?, description);

    // A larger file has several strips. The survey ends inside the second one.
    for output in ["large.json", "large.tif"] {
        cli.success(&[
            "export", "repo", "height", "11.98", "-0.018", "12.02", "0.016", "300", "1000", output,
        ])?;
    }
    let mut large = Decoder::new(fs::File::open(cli.0.join("large.tif"))?)?;
    assert_eq!(large.strip_count()?, 2);
    let DecodingResult::F32(pixels) = large.read_image()? else {
        panic!()
    };
    let large = cli.raster("large.json")?;
    let values = large["values"].as_array().unwrap();
    assert_eq!(pixels.len(), values.len());
    for (i, (pixel, value)) in pixels.iter().zip(values).enumerate() {
        let pixel = (!pixel.is_nan()).then_some(*pixel);
        assert_eq!(pixel, value.as_f64().map(|v| v as f32), "cell {i}");
    }

    // Each side of the date line has its own file. Rounding puts the last
    // column of the western one just past 180°.
    let export = |west: &'static str, east: &'static str, output: &'static str| {
        [
            "export", "repo", "height", west, "-1", east, "1", "2", "7", output, "--level", "1km",
        ]
    };
    for (west, east) in [
        ("179.9", "-179.9"),
        ("179.9", "180.1"),
        ("-180.1", "-179.9"),
    ] {
        cli.failure(&export(west, east, "seam.tif"), "each side to its own file")?;
        assert!(!cli.0.join("seam.tif").exists());
    }
    cli.success(&export("179.9", "-179.9", "seam.json"))?;
    let west = cli.success(&export("179.9", "180", "west.tif"))?;
    cli.success(&export("-180", "-179.9", "east.tif"))?;
    let bounds = |name: &str| -> Result<_> {
        Ok(GeoTiff::read(fs::File::open(cli.0.join(name))?)?.bounds())
    };
    assert_eq!(bounds("west.tif")?, [179.9, -1., 180., 1.]);
    assert_eq!(bounds("east.tif")?, [-180., -1., -179.9, 1.]);
    for name in ["overview", "diagnostics"] {
        description[name] = west[name].clone();
    }
    assert_eq!(description["overview"]["level"], "1km");
    assert_eq!(description["overview"]["status"], "fresh");
    assert_eq!(cli.description("west.tif")?, description);
    Ok(())
}

// A limit on the size of files makes a write fail, as a full disk does, or ends the
// program inside it, as Ctrl-C can.
#[cfg(unix)]
#[test]
fn an_unfinished_file_never_has_the_requested_name() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let cli = Scratch::new()?;
    export_survey(&cli, &[])?;
    let export = |output| {
        vec![
            "export", "repo", "height", "11.98", "-0.018", "12.02", "0.016", "99", "99", output,
        ]
    };
    let bundle = vec!["demo-bundle", "view.zip"];
    for args in [export("view.json"), export("view.tif"), bundle] {
        let name = args[args.len() - 1];
        let file = cli.0.join(name);
        let run = |setup: &str| -> Result<Output> {
            Ok(Command::new("sh")
                .current_dir(&cli.0)
                .args(["-c", &format!("{setup}; exec \"$0\" \"$@\"")])
                .arg(env!("CARGO_BIN_EXE_grid62"))
                .args(&args)
                .output()?)
        };
        let count = || -> Result<usize> { Ok(fs::read_dir(&cli.0)?.count()) };

        let before = count()?;
        let failed = run("trap '' XFSZ; ulimit -f 8")?;
        assert!(!failed.status.success());
        assert!(!file.exists(), "a part of {name} is left");
        assert_eq!(count()?, before);
        let message = String::from_utf8(failed.stderr)?;
        assert!(message.contains(name), "{message}");

        assert!(!run("ulimit -f 8")?.status.success());
        assert!(!file.exists(), "a part of {name} is left");

        // Now the same command works. The umask still decides who can read the file.
        assert!(run("umask 027")?.status.success());
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o640);
        let bytes = fs::read(&file)?;
        cli.failure(&args, "choose a new")?;
        assert!(fs::read(&file)? == bytes);
    }
    Ok(())
}

#[test]
#[ignore = "needs gdalinfo and gdal_translate"]
fn gdal_reads_the_same_grid_values_and_gaps() -> Result<()> {
    let cli = Scratch::new()?;
    export_survey(&cli, &["view.json", "view.tif"])?;
    let gdal = |tool: &str, args: &[&str]| -> Result<String> {
        let output = Command::new(tool).current_dir(&cli.0).args(args).output()?;
        assert!(output.status.success(), "{tool} failed with {output:?}");
        Ok(String::from_utf8(output.stdout)?)
    };
    let info: Value = serde_json::from_str(&gdal("gdalinfo", &["-json", "view.tif"])?)?;
    let [dx, dy] = [1. / 128., 1. / 64.];
    assert_eq!(info["size"], json!([4, 2]));
    let transform = json!([11.984375, dx, 0.0, 0.015625, 0.0, -dy]);
    assert_eq!(info["geoTransform"], transform);
    assert_eq!(info["metadata"][""]["AREA_OR_POINT"], "Area");
    assert_eq!(info["bands"][0]["type"], "Float32");
    assert_eq!(info["bands"][0]["noDataValue"], "NaN");
    let wkt = info["coordinateSystem"]["wkt"].as_str().unwrap();
    assert!(wkt.trim_end().ends_with("ID[\"EPSG\",4326]]"), "{wkt}");

    let expected = cli.raster("view.json")?;
    let expected = expected["values"].as_array().unwrap();
    let cells = gdal(
        "gdal_translate",
        &["-q", "-of", "XYZ", "view.tif", "/vsistdout/"],
    )?;
    assert_eq!(cells.lines().count(), expected.len());
    for (i, (line, value)) in cells.lines().zip(expected).enumerate() {
        let cell: Vec<f64> = line
            .split(' ')
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()?;
        let (row, col) = ((i / 4) as f64 + 0.5, (i % 4) as f64 + 0.5);
        assert!((cell[0] - (11.984375 + col * dx)).abs() < 1e-12, "{line}");
        assert!((cell[1] - (0.015625 - row * dy)).abs() < 1e-12, "{line}");
        let sample = (!cell[2].is_nan()).then_some(cell[2] as f32);
        assert_eq!(sample, value.as_f64().map(|v| v as f32));
    }
    Ok(())
}

#[cfg(not(feature = "s3"))]
#[test]
fn builds_without_s3_name_the_missing_feature() -> Result<()> {
    let cli = Scratch::new()?;
    for args in [
        ["init", "s3://bucket/site"],
        ["inspect", "s3://bucket/site"],
    ] {
        cli.failure(&args, "--features s3")?;
    }
    assert_eq!(fs::read_dir(&cli.0)?.count(), 0);
    Ok(())
}

#[cfg(feature = "s3")]
#[test]
fn a_missing_s3_region_is_named() -> Result<()> {
    let cli = Scratch::new()?;
    // Without a region the request fails before it reaches the network. Keep
    // the settings of whoever runs this test out of it.
    let output = Command::new(env!("CARGO_BIN_EXE_grid62"))
        .env_clear()
        .env("HOME", &cli.0)
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .args(["inspect", "s3://bucket/site"])
        .output()?;
    assert!(!output.status.success());
    let message = String::from_utf8(output.stderr)?;
    assert!(message.contains("A region must be set"), "{message}");
    assert!(!message.contains("context:"), "{message}");
    Ok(())
}

// Runs against the disposable server from cloud/README.md.
#[cfg(feature = "s3")]
#[test]
#[ignore = "needs a local S3 server"]
fn s3_and_local_repositories_give_the_same_results() -> Result<()> {
    let endpoint = env::var("GRID62_ENDPOINT")?;
    assert!(endpoint.starts_with("http://127.0.0.1:"), "{endpoint}");
    let cli = Scratch::new()?;
    let bucket = env::var("GRID62_BUCKET")?;
    let prefix = cli.0.file_name().unwrap().to_str().unwrap();
    let remote = format!("s3://{bucket}/{prefix}");
    for (name, values) in [
        ("a.tif", [12.5, -8., 37., -9999.]),
        ("b.tif", [13.5, -8., 35., 4.]),
    ] {
        let file = geotiff::fixture(4326, 1, geotiff::STEP, 0., values)?;
        fs::write(cli.0.join(name), file.into_inner())?;
    }
    let request =
        json!({"epsg":32632, "west":832000, "north":2000, "cell_size_m":1000, "rows":2, "cols":4});
    fs::write(cli.0.join("site.json"), request.to_string())?;

    let survey = |repo: &str, out: &str, taken: &str| -> Result<[Value; 4]> {
        cli.success(&["init", repo])?;
        cli.failure(&["init", repo], taken)?;
        let created = cli.success(&["create-layer", repo, "height", "500m", "m"])?;
        let import = |file: &str, parent: &Value, options: &[&str]| -> Result<Value> {
            let mut args = vec!["import", repo, "height", file, "--expect"];
            args.push(parent.as_str().unwrap());
            args.extend(options);
            Ok(cli.success(&args)?["snapshot"].clone())
        };
        let a = import("a.tif", &created["snapshot"], &[])?;
        let b = import("b.tif", &a, &["--stream", "8", "--no-data", "clear"])?;
        let [first, second] = [&a, &b].map(|id| id.as_str().unwrap());
        assert_eq!(
            cli.success(&["overviews", repo, "height", "mean"])?["source"],
            b
        );

        fs::create_dir(cli.0.join(out))?;
        let path = |name: &str| format!("{out}/{name}");
        let export = |name: &str, options: &[&str]| -> Result<Value> {
            let file = path(name);
            let mut args = vec!["export", repo, "height"];
            args.extend(["11.984375", "-0.015625", "12.015625", "0.015625", "2", "2"]);
            args.push(&file);
            args.extend(options);
            cli.success(&args)?;
            Ok(cli.raster(&file)?["values"].clone())
        };
        let before = export("before.json", &["--snapshot", first])?;
        let coarse = export("coarse.json", &["--level", "1km"])?;
        let report = path("report");
        cli.success(&[
            "compare",
            repo,
            "height",
            first,
            second,
            "site.json",
            &report,
        ])?;
        let volume = cli.raster(&path("report/volume.json"))?["raw"].clone();
        let manifest = json!({
            "layer": "height", "vertical_reference": "synthetic", "snapshots": [
                {"published": "2024-01-01", "event": "survey", "snapshot": a},
                {"published": "2024-02-01", "event": "survey", "snapshot": b}
            ]
        });
        fs::write(cli.0.join(path("manifest.json")), manifest.to_string())?;
        let [manifest, history] = ["manifest.json", "history"].map(path);
        cli.success(&[
            "history",
            "read",
            repo,
            &manifest,
            "11.99",
            "0.01",
            "2024-01-01",
            "2024-02-01",
            &history,
        ])?;
        let samples = cli.raster(&path("history/history.json"))?["samples"].clone();
        let heights = samples
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["height_m"].clone());
        Ok([before, coarse, volume, heights.collect()])
    };
    let local = survey("repo", "local", "new directory")?;
    assert_eq!(local[0], json!([12.5, -8.0, 37.0, null]));
    assert_eq!(local[1], json!([13.5, -8.0, 35.0, 4.0]));
    assert_eq!(local[3], json!([12.5, 13.5]));
    assert_eq!(survey(&remote, "remote", "clean prefixes")?, local);

    let missing = format!("{remote}/missing");
    cli.failure(&["inspect", &missing], "cannot open Icechunk repository")?;
    // A key in the address is refused without repeating it.
    let output = cli.run(&["inspect", "s3://key:secret@bucket/site"])?;
    assert!(!output.status.success());
    assert!(!String::from_utf8(output.stderr)?.contains("secret"));
    Ok(())
}

#[test]
fn compare_partial_surveys_and_repeat_after_a_correction() -> Result<()> {
    use tiff::decoder::{Decoder, DecodingResult};

    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let created = cli.success(&["create-layer", "repo", "height", "1km", "m"])?;
    let empty = created["snapshot"].as_str().unwrap();

    // The second flight shifts south by half a source pixel. Both span 12°E.
    let step = geotiff::STEP;
    for (file, lat, data) in [
        ("a.tif", step, [0., -1., -9999., 4.]),
        ("b.tif", step / 2., [0., 2., 3., -9999.]),
    ] {
        let bytes = geotiff::fixture(4326, 1, step, lat, data)?;
        fs::write(cli.0.join(file), bytes.into_inner())?;
    }
    let import = |file: &str, id: &str, policy: &str| {
        cli.success(&[
            "import",
            "repo",
            "height",
            file,
            "--expect",
            id,
            "--stream",
            "8",
            "--no-data",
            policy,
        ])
    };
    cli.failure(
        &[
            "import", "repo", "height", "a.tif", "--expect", empty, "--stream", "7",
        ],
        "cache budget",
    )?;
    let a = import("a.tif", empty, "preserve")?;
    let before = a["snapshot"].as_str().unwrap();
    let patch = cli.success(&[
        "import", "repo", "height", "b.tif", "--expect", before, "--stream", "8",
    ])?;
    let preserved = patch["snapshot"].as_str().unwrap();
    let b = import("b.tif", preserved, "clear")?;
    let after = b["snapshot"].as_str().unwrap();
    assert_ne!(preserved, after);

    let request = json!({
        "epsg":32632, "west":832000, "north":4000, "cell_size_m":1000, "rows":4, "cols":4,
        "before_date":"2024-01-01", "after_date":"2024-02-01",
        "threshold":{"metres":2.0, "source":"tie test"},
        "sensitivity":[{"metres":0.2, "source":"low"}, {"metres":3.0, "source":"high"}]
    });
    fs::write(cli.0.join("site.json"), request.to_string())?;
    let compare = |a: &str, b: &str, dir: &str| {
        cli.success(&["compare", "repo", "height", a, b, "site.json", dir])
    };
    cli.failure(
        &[
            "compare",
            "repo",
            "height",
            empty,
            after,
            "site.json",
            "out",
        ],
        "no shared measurements",
    )?;
    compare(before, preserved, "patch")?;
    assert_eq!(cli.raster("patch/volume.json")?["raw"]["lost_area_m2"], 0.);
    compare(before, after, "out")?;
    let report = cli.raster("out/volume.json")?;
    let manifest = cli.raster("out/manifest.json")?;
    assert!(manifest.get("qgis").is_none());
    assert!(!cli.0.join("out/Grid62.qgs").exists());
    assert_eq!(manifest["before"], before);
    assert_eq!(manifest["after"], after);
    assert_eq!(manifest["request"]["before_date"], "2024-01-01");
    assert!(manifest["warning"].as_str().unwrap().contains("Unknown"));
    assert_eq!(report["comparison"], manifest);
    let raw = &report["raw"];
    assert_eq!(raw["measured_area_m2"], 6_000_000.);
    assert_eq!(raw["excluded_area_m2"], 10_000_000.);
    assert_eq!(raw["fill_m3"], 6_000_000.);
    assert_eq!(raw["cut_m3"], 4_000_000.);
    assert_eq!(report["selected"]["net_m3"], 6_000_000.);
    assert_eq!(report["sensitivity"][0]["net_m3"], raw["net_m3"]);
    assert_eq!(report["sensitivity"][1]["changed_area_m2"], 0.);
    let regions = cli.raster("out/regions.geojson")?;
    assert_eq!(regions["features"].as_array().unwrap().len(), 2);
    assert_eq!(regions["regions"][0]["area_m2"], 2_000_000.);
    assert_eq!(regions["comparison"], manifest);
    let decode = |name: &str| -> Result<_> {
        Ok(Decoder::new(fs::File::open(cli.0.join(name))?)?.read_image()?)
    };
    let DecodingResult::U8(coverage) = decode("out/coverage.tif")? else {
        panic!()
    };
    assert_eq!(coverage, [3, 3, 3, 3, 0, 0, 0, 0, 1, 1, 0, 0, 1, 1, 2, 2]);
    let DecodingResult::F32(dz) = decode("out/change.tif")? else {
        panic!()
    };
    assert_eq!(dz[4], 0.);
    assert_eq!(dz[10], -2.);
    assert!(dz[14].is_nan());

    // West of the seam all shared heights agree. The southern strip
    // contains new and lost coverage only. Both also belong to the full site.
    let sites = br#"{"type":"FeatureCollection","features":[
      {"type":"Feature","id":"both zones","properties":null,"geometry":{"type":"Polygon",
       "coordinates":[[[11.97,0],[12.03,0],[12.03,0.04],[11.97,0.04],[11.97,0]]]}},
      {"type":"Feature","id":"west","properties":null,"geometry":{"type":"Polygon",
       "coordinates":[[[11.97,0],[12,0],[12,0.04],[11.97,0.04],[11.97,0]]]}},
      {"type":"Feature","id":7,"properties":null,"geometry":{"type":"Polygon",
       "coordinates":[[[11.97,0],[12.03,0],[12.03,0.009],[11.97,0.009],[11.97,0]]]}}
    ]}"#;
    fs::write(cli.0.join("work.geojson"), sites)?;
    let site_run = |input: &str, output: &str| {
        cli.success(&[
            "compare",
            "repo",
            "height",
            before,
            after,
            "site.json",
            output,
            "--sites",
            input,
        ])
    };
    site_run("work.geojson", "areas")?;
    assert_eq!(fs::read(cli.0.join("areas/sites.geojson"))?, sites);
    let by_site = cli.raster("areas/sites.json")?;
    assert_eq!(by_site["comparison"], cli.raster("areas/manifest.json")?);
    let rows = &by_site["sites"];
    assert_eq!(rows[0]["volumes"]["net_m3"], report["selected"]["net_m3"]);
    assert_eq!(rows[0]["inside_cells"], 16);
    assert_eq!(rows[1]["id"], "west");
    assert_eq!(rows[1]["inside_cells"], 8);
    assert_eq!(rows[1]["measured_area_m2"], 2_000_000.);
    assert_eq!(rows[1]["volumes"]["net_m3"], 0.);
    assert_eq!(rows[2]["id"], 7);
    assert_eq!(rows[2]["status"], "no_shared_coverage");
    assert_eq!(rows[2]["new_area_m2"], 2_000_000.);
    assert_eq!(rows[2]["lost_area_m2"], 2_000_000.);
    assert_eq!(rows[2]["volumes"], Value::Null);

    // Restrict the second observation to the west of the seam. The two
    // shared zeros are real, while four stored changes to the east drop out.
    fs::write(cli.0.join("west.geojson"),
        br#"{"type":"Polygon","coordinates":[[[11.97,0],[12,0],[12,0.04],[11.97,0.04],[11.97,0]]]}"#)?;
    let masked = cli.success(&[
        "compare",
        "repo",
        "height",
        before,
        after,
        "site.json",
        "west",
        "--sites",
        "work.geojson",
        "--qgis",
        "--after-footprint",
        "west.geojson",
    ])?;
    assert_eq!(masked["status"], "measured");
    assert_eq!(masked["net_m3"], 0.);
    assert_eq!(masked["measured_area_m2"], 2_000_000.);
    let obs = &masked["observations"];
    assert_eq!(obs["before"]["stored_missing_cells"], 8);
    assert_eq!(obs["before"]["excluded_stored_cells"], 0);
    assert_eq!(obs["after"]["stored_missing_cells"], 6);
    assert_eq!(obs["after"]["excluded_stored_cells"], 4);
    assert_eq!(obs["after"]["observed_cells"], 6);
    assert_eq!(
        diagnostic_codes(&masked),
        [
            "vertical_reference.unknown",
            "alignment.unverified",
            "coverage.retained",
            "sampling.resampled"
        ]
    );
    assert_eq!(
        masked["diagnostics"][2]["facts"],
        json!({"survey": "after", "cells": 4, "area_m2": 4_000_000.})
    );
    // The grid uses the native cells of zone 32, but half of it is in zone 33.
    let facts = &masked["diagnostics"][3]["facts"];
    assert_eq!(facts["cells"], 8);
    assert_eq!(facts["area_m2"], 8_000_000.);
    let masked_sites = cli.raster("west/sites.json")?;
    let west = cli.raster("west/manifest.json")?;
    assert_eq!(masked_sites["comparison"], west);
    assert_eq!(west["qgis"]["change_scale_m"], json!([-1., 1.]));
    assert_eq!(west["qgis"]["inspection_layer"], false);
    let xml = fs::read_to_string(cli.0.join("west/Grid62.qgs"))?;
    assert!(!xml.contains("inspection_regions"));
    assert!(xml.contains("EPSG:32632"));
    assert_eq!(masked_sites["comparison"]["observations"], *obs);
    assert_eq!(masked_sites["sites"][0]["inside_cells"], 16);
    assert_eq!(masked_sites["sites"][0]["measured_area_m2"], 2_000_000.);
    assert_eq!(masked_sites["sites"][0]["volumes"]["net_m3"], 0.);
    let filtered = cli.raster("west/volume.json")?;
    assert_eq!(filtered["raw"]["net_m3"], 0.);
    assert_eq!(filtered["sensitivity"][0]["net_m3"], 0.);
    assert_eq!(cli.raster("west/regions.geojson")?["features"], json!([]));
    let DecodingResult::F32(dz) = decode("west/change.tif")? else {
        panic!()
    };
    assert_eq!(&dz[4..6], &[0., 0.]);
    assert!(dz[6..].iter().all(|d| d.is_nan()));

    compare(after, before, "reverse")?;
    let reversed = cli.raster("reverse/volume.json")?;
    assert_eq!(reversed["raw"]["net_m3"], -2_000_000.);
    assert_eq!(reversed["raw"]["lost_area_m2"], raw["new_area_m2"]);
    let corrected = import("a.tif", after, "clear")?;
    assert_ne!(corrected["snapshot"], after);
    cli.failure(
        &[
            "compare",
            "repo",
            "height",
            before,
            after,
            "site.json",
            "out",
        ],
        "new output directory",
    )?;
    site_run("areas/sites.geojson", "replayed")?;
    assert_eq!(by_site, cli.raster("replayed/sites.json")?);
    // Existing users may still extract and pretty-print the manifest request.
    fs::write(
        cli.0.join("site.json"),
        serde_json::to_vec_pretty(&manifest["request"])?,
    )?;
    compare(before, after, "repeat")?;
    cli.check_replay("out", "repeat")
}

// The codes in a summary or manifest, in their order.
fn diagnostic_codes(report: &Value) -> Vec<&str> {
    let entries = report["diagnostics"].as_array().unwrap();
    entries
        .iter()
        .map(|entry| entry["code"].as_str().unwrap())
        .collect()
}

// Two rows of 10 m PixelIsArea cells at (500000, 100) in EPSG:32632.
fn flat_survey(cli: &Scratch, name: &str, cols: usize, height: f32) -> Result<()> {
    survey_at(cli, name, &vec![height; 2 * cols], 32632, [500000., 100.])
}

fn survey_at(
    cli: &Scratch,
    name: &str,
    heights: &[f32],
    epsg: u16,
    [west, north]: [f64; 2],
) -> Result<()> {
    use tiff::{
        encoder::{TiffEncoder, colortype::Gray32Float},
        tags::Tag,
    };
    let mut encoder = TiffEncoder::new(fs::File::create(cli.0.join(name))?)?;
    let mut image = encoder.new_image::<Gray32Float>(heights.len() as u32 / 2, 2)?;
    let keys = [
        1_u16, 1, 0, 4, 1024, 0, 1, 1, 1025, 0, 1, 1, 3072, 0, 1, epsg, 3076, 0, 1, 9001,
    ];
    let tags = image.encoder();
    tags.write_tag(Tag::GeoKeyDirectoryTag, &keys[..])?;
    tags.write_tag(Tag::ModelPixelScaleTag, &[10_f64, 10., 0.][..])?;
    tags.write_tag(Tag::ModelTiepointTag, &[0_f64, 0., 0., west, north, 0.][..])?;
    image.write_data(heights)?;
    Ok(())
}

#[test]
fn southern_date_line_footprint_and_site_share_the_same_centres() -> Result<()> {
    use tiff::decoder::{Decoder, DecodingResult};

    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let layer = cli.success(&["create-layer", "repo", "height", "10m", "m"])?;
    let import = |height, previous: &Value| -> Result<Value> {
        let corner = [833_960., 9_999_910.];
        survey_at(&cli, "flight.tif", &[height; 8], 32760, corner)?;
        cli.success(&[
            "import",
            "repo",
            "height",
            "flight.tif",
            "--expect",
            previous["snapshot"].as_str().unwrap(),
        ])
    };
    let before = import(0., &layer)?;
    let after = import(1., &before)?;
    let grid = json!({"epsg":32760, "west":833960, "north":9999910,
        "cell_size_m":10, "rows":2, "cols":4});
    fs::write(cli.0.join("grid.json"), grid.to_string())?;

    // Only the middle two centres in the first row lie inside. One falls
    // in zone 60 and one in zone 1, 95 m south of the equator.
    fs::write(
        cli.0.join("strip.geojson"),
        br#"{"type":"FeatureCollection","features":[{"type":"Feature","id":"strip","properties":null,
        "geometry":{"type":"Polygon","coordinates":[[
        [179.99992,-0.0009],[-179.99992,-0.0009],[-179.99992,-0.0008],
        [179.99992,-0.0008],[179.99992,-0.0009]]]}}]}"#,
    )?;
    let compare = |input: &str, footprint: &str, sites: &str, output: &str| {
        cli.success(&[
            "compare",
            "repo",
            "height",
            before["snapshot"].as_str().unwrap(),
            after["snapshot"].as_str().unwrap(),
            input,
            output,
            "--after-footprint",
            footprint,
            "--sites",
            sites,
        ])
    };
    let report = compare("grid.json", "strip.geojson", "strip.geojson", "out")?;
    assert_eq!(report["measured_area_m2"], 200.);
    assert_eq!(report["net_m3"], 200.);
    let sites = cli.raster("out/sites.json")?;
    assert_eq!(sites["sites"][0]["inside_cells"], 2);
    assert_eq!(sites["sites"][0]["volumes"]["net_m3"], report["net_m3"]);
    let mut decoder = Decoder::new(fs::File::open(cli.0.join("out/coverage.tif"))?)?;
    let DecodingResult::U8(codes) = decoder.read_image()? else {
        panic!()
    };
    assert_eq!(codes, [2, 0, 0, 2, 2, 2, 2, 2]);
    let regions = cli.raster("out/regions.geojson")?;
    assert_eq!(regions["regions"][0]["area_m2"], 200.);
    // The western cell straddles 180°. Its two polygons count only once.
    let features = regions["features"].as_array().unwrap();
    assert_eq!(features.len(), 2);
    assert_eq!(features[0]["id"], 1);
    let polygons = features[0]["geometry"]["coordinates"].as_array().unwrap();
    assert_eq!(polygons.len(), 2);
    assert_eq!(features[1]["id"], 2);
    compare(
        "out/request.json",
        "out/after-footprint.geojson",
        "out/sites.geojson",
        "replay",
    )?;
    cli.check_replay("out", "replay")
}

#[test]
fn replay_comparisons_at_the_request_byte_limit() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let layer = cli.success(&["create-layer", "repo", "height", "10m", "m"])?;
    let import = |height, previous: &Value| -> Result<Value> {
        flat_survey(&cli, "survey.tif", 1, height)?;
        cli.success(&[
            "import",
            "repo",
            "height",
            "survey.tif",
            "--expect",
            previous["snapshot"].as_str().unwrap(),
        ])
    };
    let first = import(10., &layer)?;
    let second = import(11., &first)?;
    let before = first["snapshot"].as_str().unwrap();
    let after = second["snapshot"].as_str().unwrap();

    // Omit optional fields so adding defaults expands even compact JSON.
    let mut grid = json!({
        "epsg":32632, "west":500000, "north":100, "cell_size_m":10,
        "rows":2, "cols":1, "alignment":"réseau"
    });
    let base_bytes = grid.to_string().len();
    for len in [65_535, 65_536, 65_537] {
        grid["alignment"] = json!(format!("réseau{}", "x".repeat(len - base_bytes)));
        let input = grid.to_string();
        assert_eq!(input.len(), len);
        fs::write(cli.0.join("grid.json"), &input)?;
        let dir = format!("report-{len}");
        let args = [
            "compare",
            "repo",
            "height",
            before,
            after,
            "grid.json",
            &dir,
            "--qgis",
        ];
        if len > 65_536 {
            cli.failure(&args, "64 KiB")?;
            assert!(!cli.0.join(&dir).exists());
            continue;
        }
        let summary = cli.success(&args)?;
        assert_eq!(summary["net_m3"], 200.);
        let manifest = cli.raster(&format!("{dir}/manifest.json"))?;
        assert_eq!(manifest["request"]["threshold"]["metres"], 0.);
        assert!(manifest["request"].to_string().len() > 65_536);
        let saved = format!("{dir}/request.json");
        assert_eq!(fs::read(cli.0.join(&saved))?, input.as_bytes());
        let replay = format!("replay-{len}");
        let repeated = cli.success(&[
            "compare", "repo", "height", before, after, &saved, &replay, "--qgis",
        ])?;
        assert_eq!(repeated["net_m3"], summary["net_m3"]);
        cli.check_replay(&dir, &replay)?;
    }
    Ok(())
}

#[test]
fn compare_observations_when_a_smaller_flight_retains_old_heights() -> Result<()> {
    use tiff::decoder::{Decoder, DecodingResult};
    let cli = Scratch::new()?;
    flat_survey(&cli, "first.tif", 4, 10.)?;
    flat_survey(&cli, "smaller.tif", 2, 11.)?;
    cli.success(&["init", "repo"])?;
    let layer = cli.success(&["create-layer", "repo", "height", "10m", "m"])?;
    let import = |file: &str, id: &str| {
        cli.success(&[
            "import",
            "repo",
            "height",
            file,
            "--expect",
            id,
            "--stream",
            "8192",
            "--no-data",
            "clear",
        ])
    };
    let first = import("first.tif", layer["snapshot"].as_str().unwrap())?;
    let before = first["snapshot"].as_str().unwrap();
    let smaller = import("smaller.tif", before)?;
    let after = smaller["snapshot"].as_str().unwrap();
    let grid = json!({"epsg":32632, "west":500000, "north":100, "cell_size_m":10, "rows":2, "cols":4,
        "sensitivity":[{"metres":1.0, "source":"tie"}]});
    fs::write(cli.0.join("grid.json"), grid.to_string())?;
    let west = br#"{"type":"Polygon","coordinates":[[
        [8.9999,0],[9.00018,0],[9.00018,0.001],[8.9999,0.001],[8.9999,0]]]}"#;
    fs::write(cli.0.join("west.geojson"), west)?;
    let compare = |dir: &str, options: &[&str]| {
        let mut args = vec!["compare", "repo", "height", before, after, "grid.json", dir];
        args.extend_from_slice(options);
        cli.success(&args)
    };
    let stored = compare("stored", &[])?;
    assert!(stored.get("observations").is_none());
    // Equal heights in the east alone do not show that the flight missed it.
    let unstated = ["vertical_reference.unknown", "alignment.unverified"];
    assert_eq!(diagnostic_codes(&stored), unstated);
    assert_eq!(stored["measured_area_m2"], 800.);
    assert_eq!(stored["net_m3"], 400.);
    let observed = compare("paired", &["--after-footprint", "west.geojson"])?;
    assert_eq!(observed["net_m3"], stored["net_m3"]);
    assert_eq!(observed["measured_area_m2"], 400.);
    assert_eq!(observed["excluded_area_m2"], 400.);
    assert_eq!(diagnostic_codes(&observed)[2..], ["coverage.retained"]);
    assert_eq!(
        observed["diagnostics"][2]["facts"],
        json!({"survey": "after", "cells": 4, "area_m2": 400.})
    );
    let manifest = cli.raster("paired/manifest.json")?;
    assert_eq!(manifest["observations"], observed["observations"]);
    let obs = &manifest["observations"];
    assert_eq!(obs["before"]["footprint"], Value::Null);
    assert_eq!(obs["after"]["footprint"], "after-footprint.geojson");
    assert_eq!(obs["after"]["stored_missing_area_m2"], 0.);
    assert_eq!(obs["after"]["excluded_stored_area_m2"], 400.);
    assert_eq!(
        fs::read(cli.0.join("paired/after-footprint.geojson"))?,
        west
    );
    let report = cli.raster("paired/volume.json")?;
    assert_eq!(report["raw"]["lost_area_m2"], 400.);
    assert_eq!(report["sensitivity"][0]["measured_area_m2"], 400.);
    assert_eq!(report["sensitivity"][0]["net_m3"], 0.);
    let mut decoder = Decoder::new(fs::File::open(cli.0.join("paired/coverage.tif"))?)?;
    let DecodingResult::U8(codes) = decoder.read_image()? else {
        panic!()
    };
    assert_eq!(codes, [0, 0, 2, 2, 0, 0, 2, 2]);

    cli.success(&[
        "compare",
        "repo",
        "height",
        after,
        before,
        "grid.json",
        "reverse",
        "--before-footprint",
        "west.geojson",
    ])?;
    let reverse = cli.raster("reverse/volume.json")?;
    assert_eq!(reverse["raw"]["measured_area_m2"], 400.);
    assert_eq!(reverse["raw"]["new_area_m2"], 400.);
    assert_eq!(reverse["raw"]["net_m3"], -400.);

    // A hole removes the second column from the second flight only.
    fs::write(
        cli.0.join("hole.geojson"),
        br#"{"type":"Feature","properties":null,
        "geometry":{"type":"Polygon","coordinates":[
        [[8.999,0],[9.001,0],[9.001,0.002],[8.999,0.002],[8.999,0]],
        [[9.00009,0.0006],[9.00018,0.0006],[9.00018,0.0009],[9.00009,0.0009],[9.00009,0.0006]]]}}"#,
    )?;
    let hole = compare(
        "hole",
        &[
            "--before-footprint",
            "west.geojson",
            "--after-footprint",
            "hole.geojson",
        ],
    )?;
    assert_eq!(diagnostic_codes(&hole)[2..], ["coverage.retained"; 2]);
    for (i, facts) in [
        (2, json!({"survey": "before", "cells": 4, "area_m2": 400.})),
        (3, json!({"survey": "after", "cells": 2, "area_m2": 200.})),
    ] {
        assert_eq!(hole["diagnostics"][i]["facts"], facts);
    }
    let hole = cli.raster("hole/volume.json")?;
    assert_eq!(hole["raw"]["net_m3"], 200.);
    assert_eq!(hole["selected"]["measured_area_m2"], 200.);
    assert_eq!(hole["selected"]["new_area_m2"], 400.);
    assert_eq!(hole["selected"]["lost_area_m2"], 200.);
    assert_eq!(
        cli.raster("hole/regions.geojson")?["regions"][0]["area_m2"],
        200.
    );

    // A footprint around all stored heights excludes none.
    fs::write(
        cli.0.join("all.geojson"),
        br#"{"type":"Polygon","coordinates":[[[8.999,0],[9.001,0],[9.001,0.002],[8.999,0.002],[8.999,0]]]}"#,
    )?;
    let all = compare("all", &["--after-footprint", "all.geojson"])?;
    assert_eq!(diagnostic_codes(&all), unstated);

    // Overlapping features describe one observation even without feature IDs.
    let east = json!({"type":"Feature","geometry":{"type":"MultiPolygon","coordinates":[[[
        [9.00018,0],[9.001,0],[9.001,0.001],[9.00018,0.001],[9.00018,0]]]]}});
    fs::write(
        cli.0.join("east.geojson"),
        json!({"type":"FeatureCollection","features":[east,east]}).to_string(),
    )?;
    let mut site = east;
    site["id"] = json!("east");
    fs::write(
        cli.0.join("fixed.geojson"),
        json!({"type":"FeatureCollection", "features":[site]}).to_string(),
    )?;
    let gaps = compare(
        "gaps",
        &[
            "--qgis",
            "--after-footprint",
            "east.geojson",
            "--sites",
            "fixed.geojson",
            "--before-footprint",
            "west.geojson",
        ],
    )?;
    assert_eq!(gaps["status"], "no_shared_coverage");
    assert_eq!(gaps["net_m3"], Value::Null);
    assert_eq!(gaps["measured_area_m2"], 0.);
    assert_eq!(gaps["observations"]["after"]["observed_cells"], 4);
    let gaps = cli.raster("gaps/volume.json")?;
    for row in [&gaps["raw"], &gaps["selected"], &gaps["sensitivity"][0]] {
        assert_eq!(row["status"], "no_shared_coverage");
        assert_eq!(row["lost_area_m2"], 400.);
        assert_eq!(row["new_area_m2"], 400.);
        for field in ["changed_area_m2", "fill_m3", "cut_m3", "net_m3"] {
            assert_eq!(row.get(field), Some(&Value::Null));
        }
    }
    assert_eq!(cli.raster("gaps/regions.geojson")?["regions"], json!([]));
    let xml = fs::read_to_string(cli.0.join("gaps/Grid62.qgs"))?;
    assert!(!xml.contains("regions.geojson"));
    assert!(xml.contains("./coverage.tif"));
    assert_eq!(
        gaps["comparison"]["qgis"]["change_scale_m"],
        json!([-1., 1.])
    );
    let site = &cli.raster("gaps/sites.json")?["sites"][0];
    assert_eq!(site["status"], "no_shared_coverage");
    assert_eq!(site["new_area_m2"], 400.);
    assert_eq!(site["volumes"], Value::Null);

    assert_eq!(cli.success(&["inspect", "repo"])?["snapshot"], after);
    assert_ne!(import("first.tif", after)?["snapshot"], after);
    let replay = cli.success(&[
        "compare",
        "repo",
        "height",
        before,
        after,
        "paired/request.json",
        "replay",
        "--after-footprint",
        "paired/after-footprint.geojson",
    ])?;
    assert_eq!(replay["diagnostics"], observed["diagnostics"]);
    cli.check_replay("paired", "replay")
}

// The command reads 255 rows of this grid at a time. The surveys lie on the last of
// them and on the row after it, which joins two arms and has one opposite change.
#[test]
fn a_large_report_joins_regions_and_repeats_after_an_edit() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let layer = cli.success(&["create-layer", "repo", "height", "10m", "m"])?;
    let import = |heights: [[f32; 5]; 2], previous: &Value| -> Result<Value> {
        let corner = [500_000., 100.];
        survey_at(&cli, "survey.tif", heights.as_flattened(), 32632, corner)?;
        cli.success(&[
            "import",
            "repo",
            "height",
            "survey.tif",
            "--expect",
            previous["snapshot"].as_str().unwrap(),
        ])
    };
    let before = import([[10.; 5]; 2], &layer)?;
    let after = import(
        [[11., 10., 11., 10., 11.], [11., 11., 11., 10., 9.]],
        &before,
    )?;
    let [a, b] = [&before, &after].map(|save| save["snapshot"].as_str().unwrap());
    let grid = json!({
        "epsg":32632, "west":500000, "north":2640, "cell_size_m":10, "rows":257, "cols":257
    });
    fs::write(cli.0.join("grid.json"), grid.to_string())?;
    let report = cli.success(&["compare", "repo", "height", a, b, "grid.json", "report"])?;
    assert_eq!(report["net_m3"], 500.);
    let volume = cli.raster("report/volume.json")?;
    assert_eq!(volume["raw"]["total_area_m2"], 6_604_900.);
    let regions = cli.raster("report/regions.geojson")?;
    let regions = regions["regions"].as_array().unwrap().iter();
    let regions: Vec<_> = regions.map(|r| json!([r["id"], r["cells"]])).collect();
    let expected = json!([
        ["gain-r254-c0", 5],
        ["gain-r254-c4", 1],
        ["loss-r255-c4", 1]
    ]);
    assert_eq!(json!(regions), expected);

    import([[20.; 5]; 2], &after)?;
    let saved = "report/request.json";
    cli.success(&["compare", "repo", "height", a, b, saved, "replay"])?;
    cli.check_replay("report", "replay")
}

// A limit on the size of files ends the program inside the largest one, without
// any chance to clean up. Ctrl-C does the same.
#[cfg(unix)]
#[test]
fn a_report_stopped_while_writing_has_no_manifest() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let layer = cli.success(&["create-layer", "repo", "height", "10m", "m"])?;
    let import = |height, previous: &Value| -> Result<Value> {
        flat_survey(&cli, "survey.tif", 40, height)?;
        cli.success(&[
            "import",
            "repo",
            "height",
            "survey.tif",
            "--expect",
            previous["snapshot"].as_str().unwrap(),
        ])
    };
    let before = import(10., &layer)?;
    let after = import(11., &before)?;
    let [before, after] = [&before, &after].map(|save| save["snapshot"].as_str().unwrap());
    let grid = json!({
        "epsg":32632, "west":500000, "north":100, "cell_size_m":10, "rows":2, "cols":40
    });
    fs::write(cli.0.join("grid.json"), grid.to_string())?;
    let args = |output| {
        [
            "compare",
            "repo",
            "height",
            before,
            after,
            "grid.json",
            output,
        ]
    };
    let stopped = Command::new("sh")
        .current_dir(&cli.0)
        .args(["-c", "ulimit -f 8; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_grid62"))
        .args(args("stopped"))
        .output()?;
    assert!(!stopped.status.success());
    assert!(stopped.stdout.is_empty());
    let left = |name: &str| cli.0.join("stopped").join(name).exists();
    assert!(left("change.tif") && left("regions.geojson"));
    assert!(!left("volume.json") && !left("manifest.json"));

    // The same snapshots need a new directory and then give the whole report.
    cli.failure(&args("stopped"), "new output directory")?;
    cli.success(&args("retry"))?;
    cli.success(&args("again"))?;
    cli.check_replay("retry", "again")
}

#[test]
fn diagnostics_name_missing_statements_and_resampled_cells() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let layer = cli.success(&["create-layer", "repo", "height", "10m", "m"])?;
    let import = |height, previous: &Value| -> Result<Value> {
        flat_survey(&cli, "survey.tif", 4, height)?;
        cli.success(&[
            "import",
            "repo",
            "height",
            "survey.tif",
            "--expect",
            previous["snapshot"].as_str().unwrap(),
        ])
    };
    let before = import(10., &layer)?;
    let after = import(11., &before)?;
    // Returns the manifest once the other two places hold the same entries.
    let compare = |dir: &str, request: &Value| -> Result<Value> {
        fs::write(cli.0.join("grid.json"), request.to_string())?;
        let output = cli.run(&[
            "compare",
            "repo",
            "height",
            before["snapshot"].as_str().unwrap(),
            after["snapshot"].as_str().unwrap(),
            "grid.json",
            dir,
        ])?;
        assert!(output.status.success());
        let manifest = cli.raster(&format!("{dir}/manifest.json"))?;
        let summary: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(summary["diagnostics"], manifest["diagnostics"]);
        let volume = cli.raster(&format!("{dir}/volume.json"))?;
        assert_eq!(volume["comparison"], manifest);
        let warning = manifest["warning"].as_str().unwrap();
        assert_eq!(String::from_utf8(output.stderr)?, format!("{warning}\n"));
        Ok(manifest)
    };

    // A grid on the native cells and both statements leave nothing to list.
    let request = json!({
        "epsg":32632, "west":500000, "north":100, "cell_size_m":10, "rows":2, "cols":4,
        "vertical_reference":"EGM2008", "alignment":"fitted to the access road"
    });
    let supplied = compare("supplied", &request)?;
    assert_eq!(supplied["diagnostics"], json!([]));
    assert_eq!(
        supplied["warning"],
        "Vertical reference and alignment supplied by caller. Grid62 has not verified either."
    );
    let [vertical, alignment] = ["vertical_reference.unknown", "alignment.unverified"];
    for (dir, missing, expected) in [
        ("vertical", vec!["vertical_reference"], vec![vertical]),
        ("alignment", vec!["alignment"], vec![alignment]),
        (
            "neither",
            vec!["alignment", "vertical_reference"],
            vec![vertical, alignment],
        ),
    ] {
        let mut request = request.clone();
        for field in missing {
            request.as_object_mut().unwrap().remove(field);
        }
        let manifest = compare(dir, &request)?;
        assert_eq!(diagnostic_codes(&manifest), expected);
        assert_eq!(
            manifest["warning"],
            "Unknown vertical reference or alignment. Verify both before interpreting surface differences."
        );
    }

    // Another resolution or a shifted grid resamples all eight cells.
    for (field, value, area) in [("cell_size_m", 5, 200.), ("west", 500_002, 800.)] {
        let mut request = request.clone();
        request[field] = json!(value);
        let manifest = compare(field, &request)?;
        assert_eq!(diagnostic_codes(&manifest), ["sampling.resampled"]);
        assert_eq!(
            manifest["diagnostics"][0]["facts"],
            json!({
                "cells": 8, "area_m2": area, "native": "10m",
                "grid": manifest["grid"], "sampling": manifest["sampling"]
            })
        );
    }
    Ok(())
}

#[test]
fn portable_qgis_project_on_a_southern_grid() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let layer = cli.success(&["create-layer", "repo", "height", "1km", "m"])?;
    let import = |file: &str, previous: &Value, values| -> Result<Value> {
        let bytes = geotiff::fixture(4326, 1, geotiff::STEP, 0., values)?;
        fs::write(cli.0.join(file), bytes.into_inner())?;
        cli.success(&[
            "import",
            "repo",
            "height",
            file,
            "--expect",
            previous["snapshot"].as_str().unwrap(),
        ])
    };
    let a = import("a.tif", &layer, [10.; 4])?;
    let b = import("b.tif", &a, [17., 23., 9.875, 10.0625])?;
    // The requested row is south of the equator and straddles 12°E.
    let mut request = json!({
        "epsg":32732, "west":833000, "north":10000000, "cell_size_m":1000, "rows":1, "cols":2,
        "threshold":{"metres":0.0625, "source":"<private> & \"quoted\""}
    });
    let compare = |dir: &str, request: &Value| -> Result<Value> {
        fs::write(cli.0.join("request.json"), request.to_string())?;
        cli.success(&[
            "compare",
            "repo",
            "height",
            a["snapshot"].as_str().unwrap(),
            b["snapshot"].as_str().unwrap(),
            "request.json",
            dir,
            "--qgis",
        ])
    };
    compare("report", &request)?;
    fs::rename(cli.0.join("report"), cli.0.join("moved report"))?;
    let moved = cli.0.join("moved report");
    let xml = fs::read_to_string(moved.join("Grid62.qgs"))?;
    let manifest = cli.raster("moved report/manifest.json")?;
    assert_eq!(manifest["qgis"]["change_scale_m"], json!([-0.125, 0.125]));
    assert_eq!(manifest["qgis"]["inspection_layer"], true);
    assert_eq!(manifest["qgis"]["project"], "Grid62.qgs");
    assert_eq!(
        cli.raster("moved report/regions.geojson")?["comparison"],
        manifest
    );
    assert_eq!(
        cli.raster("moved report/volume.json")?["comparison"],
        manifest
    );
    for name in ["Grid62.qgs", "change.qml", "coverage.qml"] {
        assert!(manifest["files"].as_array().unwrap().contains(&json!(name)));
    }
    assert!(xml.contains("<authid>EPSG:32732</authid>"));
    assert!(!xml.contains("32632"));
    assert!(xml.contains(
        "<xmin>833000</xmin><ymin>9999000</ymin><xmax>835000</xmax><ymax>10000000</ymax>"
    ));
    assert!(xml.contains("|Δ| &gt; 0.0625 m"));
    assert!(!xml.contains("private"));
    assert!(xml.contains("colorRampType=\"INTERPOLATED\""));
    assert!(xml.contains("minimumValue=\"-0.125\" maximumValue=\"0.125\""));
    for name in ["change.tif", "coverage.tif", "regions.geojson"] {
        assert!(xml.contains(&format!("<datasource>./{name}</datasource>")));
        assert!(moved.join(name).is_file());
    }
    for name in ["change.qml", "coverage.qml"] {
        let style = fs::read_to_string(moved.join(name))?;
        let pipe = &style[style.find("<pipe>").unwrap()..style.find("</pipe>").unwrap() + 7];
        assert!(xml.contains(pipe));
    }

    // The threshold excludes ties from the overlay only. Keep the raw
    // differences on the same colour scale and omit the empty vector layer.
    request["threshold"]["metres"] = json!(0.125);
    compare("ties", &request)?;
    let ties = fs::read_to_string(cli.0.join("ties/Grid62.qgs"))?;
    assert!(!ties.contains("inspection_regions"));
    assert!(!ties.contains("regions.geojson"));
    for name in ["change.tif", "coverage.tif", "change.qml"] {
        assert_eq!(
            fs::read(cli.0.join("ties").join(name))?,
            fs::read(moved.join(name))?
        );
    }
    Ok(())
}

#[test]
fn refuse_invalid_grids_thresholds_and_units_before_creating_files() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["init", "repo"])?;
    let created = cli.success(&["create-layer", "repo", "height", "1km", "ft"])?;
    let id = created["snapshot"].as_str().unwrap();
    let args = ["compare", "repo", "height", id, id, "config.json", "report"];
    let base =
        json!({"epsg":32732, "west":500000, "north":9900000, "cell_size_m":10, "rows":1, "cols":1});
    for (field, value, error) in [
        ("rows", json!(262_145), "262144"),
        ("rows", json!(262_144), "units m"),
        ("epsg", json!(25832), "WGS 84 UTM"),
        ("cell_size_m", json!(0), "positive cell size"),
        (
            "threshold",
            json!({"metres":-1,"source":"bad"}),
            "non-negative",
        ),
        ("sensitivity", json!([{"metres":1,"source":""}]), "source"),
        ("epsg", json!(32732), "units m"),
    ] {
        let mut request = base.clone();
        request[field] = value;
        fs::write(cli.0.join("config.json"), request.to_string())?;
        cli.failure(&args, error)?;
        assert!(!cli.0.join("report").exists());
    }
    fs::write(
        cli.0.join("empty.geojson"),
        br#"{"type":"FeatureCollection","features":[]}"#,
    )?;
    fs::write(
        cli.0.join("mask.geojson"),
        br#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}"#,
    )?;
    for (options, error) in [
        (vec!["--qgis", "--qgis"], "duplicate option --qgis"),
        (vec!["--sites", "--qgis"], "expected a GeoJSON path"),
        (
            vec!["--after-footprint", "empty.geojson"],
            "nonempty GeoJSON",
        ),
        (
            vec![
                "--before-footprint",
                "mask.geojson",
                "--before-footprint",
                "mask.geojson",
            ],
            "duplicate option",
        ),
        (vec!["--after-footprint"], "grid62 compare"),
    ] {
        let mut command = args.to_vec();
        command.extend(options);
        cli.failure(&command, error)?;
        assert!(!cli.0.join("report").exists());
    }
    Ok(())
}

#[test]
fn errors_name_the_file_or_the_argument() -> Result<()> {
    let cli = Scratch::new()?;
    cli.success(&["history", "demo", "site"])?;
    let mut manifest = cli.raster("site/manifest.json")?;
    let id = manifest["snapshots"][7]["snapshot"].take();
    let id = id.as_str().unwrap();
    manifest["snapshots"][7]["snapshot"] = json!("latest");
    fs::write(cli.0.join("latest.json"), manifest.to_string())?;
    fs::write(cli.0.join("broken.json"), "{")?;
    fs::write(cli.0.join("empty.tif"), "")?;
    let grid = json!({
        "epsg":32632, "west":500000, "north":60, "cell_size_m":10, "rows":1, "cols":1
    });
    fs::write(cli.0.join("grid.json"), grid.to_string())?;

    let repo = "site/icechunk";
    let compare = |request, output| vec!["compare", repo, "height", id, id, request, output];
    let history = |file, lon, lat| {
        let day = "2024-05-20";
        vec!["history", "read", repo, file, lon, lat, day, day, "out"]
    };
    let import = |bytes| {
        let start = ["import", repo, "height", "empty.tif", "--expect", id];
        [&start[..], &["--stream", bytes]].concat()
    };
    for (args, error) in [
        (compare("no.json", "out"), "request \"no.json\" (No such"),
        (compare("broken.json", "out"), "\"broken.json\" (EOF while"),
        (compare("grid.json", "site"), "\"site\" exists"),
        (compare("grid.json", "no/out"), "create \"no/out\" (No such"),
        (
            history("no.json", "9", "0"),
            "manifest \"no.json\" (No such",
        ),
        (history("broken.json", "9", "0"), "at line 1 column 1"),
        (history("latest.json", "9", "0"), "snapshot ID \"latest\""),
        (history("latest.json", "9,1", "0"), "invalid LON \"9,1\""),
        (history("latest.json", "9", "0,1"), "invalid LAT \"0,1\""),
        (import("8MB"), "invalid BYTES \"8MB\""),
        (import("8"), "cannot import \"empty.tif\""),
    ] {
        cli.failure(&args, error)?;
        assert!(!cli.0.join("out").exists());
    }
    let valid = ["9", "0", "9.1", "0.1", "5", "5"];
    for (i, name) in ["WEST", "SOUTH", "EAST", "NORTH", "ROWS", "COLS"]
        .into_iter()
        .enumerate()
    {
        let mut numbers = valid;
        numbers[i] = "5,5";
        let args = [&["export", repo, "height"], &numbers[..], &["x.tif"]].concat();
        cli.failure(&args, &format!("invalid {name} \"5,5\""))?;
    }
    Ok(())
}

#[test]
fn desktop_demo_is_self_contained_and_recomputable() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Read};
    use tiff::decoder::{Decoder, DecodingResult};
    use zip::ZipArchive;

    let cli = Scratch::new()?;
    // Adjacent files must never be included in the synthetic demo.
    fs::write(cli.0.join("unrelated.txt"), "private")?;
    let args = ["demo-bundle", "review.zip"];
    let run = cli.success(&args)?;
    cli.failure(&args, "new ZIP path")?;
    let bytes = fs::read(cli.0.join("review.zip"))?;
    assert_eq!(run["sha256"], format!("{:x}", Sha256::digest(&bytes)));
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut read = |name: &str| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        archive
            .by_name(&format!("Grid62/{name}"))?
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let sums = String::from_utf8(read("SHA256SUMS")?)?;
    let mut expected = String::new();
    for name in [
        "Grid62.qgs",
        "README.txt",
        "change.qml",
        "change.svg",
        "change.tif",
        "coverage.qml",
        "coverage.tif",
        "grid.json",
        "manifest.json",
        "regions.geojson",
        "volume.json",
    ] {
        let data = read(name)?;
        expected.push_str(&format!("{:x}  {name}\n", Sha256::digest(&data)));
        assert!(
            !data
                .windows(cli.0.as_os_str().len())
                .any(|s| s == cli.0.as_os_str().as_encoded_bytes())
        );
    }
    assert_eq!(sums, expected);
    let project = String::from_utf8(read("Grid62.qgs")?)?;
    for name in ["change.tif", "coverage.tif", "regions.geojson"] {
        assert!(project.contains(&format!("<datasource>./{name}</datasource>")));
    }
    assert_eq!(project.matches("<pipe>").count(), 2);
    assert!(project.contains("<ProjectionsEnabled type=\"int\">1</ProjectionsEnabled>"));
    let manifest: Value = serde_json::from_slice(&read("manifest.json")?)?;
    let volumes: Value = serde_json::from_slice(&read("volume.json")?)?;
    let regions: Value = serde_json::from_slice(&read("regions.geojson")?)?;
    assert_eq!(manifest["before"], run["before"]);
    assert_eq!(manifest["after"], run["after"]);
    assert_eq!(volumes["comparison"], manifest);
    assert_eq!(regions["comparison"], manifest);

    let DecodingResult::F32(dz) = Decoder::new(Cursor::new(read("change.tif")?))?.read_image()?
    else {
        panic!()
    };
    let DecodingResult::U8(coverage) =
        Decoder::new(Cursor::new(read("coverage.tif")?))?.read_image()?
    else {
        panic!()
    };
    assert_eq!(archive.len(), 12);
    assert_eq!(dz.len(), 640);
    assert_eq!(coverage.len(), 640);
    let mut counts = [0; 4];
    let (mut raw, mut selected, mut changed, mut zero) = (0., 0., 0, 0);
    for (z, flag) in dz.into_iter().zip(coverage) {
        counts[flag as usize] += 1;
        assert_eq!(z.is_nan(), flag != 0);
        if flag == 0 {
            raw += z * 100.;
            if z == 0. {
                zero += 1;
            }
            if z.abs() > 0.5 {
                selected += z * 100.;
                changed += 1;
            }
        }
    }
    assert_eq!(counts, [591, 21, 15, 13]);
    assert_eq!(zero, 435);
    assert_eq!((raw, selected, changed), (5000., 4600., 104));
    assert_eq!(volumes["raw"]["net_m3"], raw);
    assert_eq!(volumes["selected"]["net_m3"], selected);
    assert_eq!(regions["features"].as_array().unwrap().len(), changed);
    Ok(())
}
