//! Drive the installed-style binary against a fresh local Icechunk repository.

#[path = "../../tests/support/geotiff.rs"]
mod geotiff;

use std::{
    env, fs,
    path::PathBuf,
    process::{self, Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = env::temp_dir().join(format!("grid62-cli-{}-{stamp}", process::id()));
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
    compare(before, after, "repeat")?;
    for name in [
        "change.tif",
        "coverage.tif",
        "manifest.json",
        "volume.json",
        "regions.geojson",
    ] {
        assert_eq!(
            fs::read(cli.0.join("out").join(name))?,
            fs::read(cli.0.join("repeat").join(name))?,
            "{name}"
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
        ("rows", json!(65537), "65536"),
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
