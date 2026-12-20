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
