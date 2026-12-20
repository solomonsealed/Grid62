//! Exercise the same on-disk history workflow as a user of the CLI binary.

use std::{
    env, fs,
    path::PathBuf,
    process::{self, Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn summary(output: Output) -> Result<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn refused(output: Output, reason: &str) {
    assert!(!output.status.success() && output.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostic.contains(reason), "{diagnostic}");
}

#[test]
fn history_as_of_a_day_and_full_replay() -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = env::temp_dir().join(format!("grid62-history-{}-{stamp}", process::id()));
    fs::create_dir(&path)?;
    let scratch = Scratch(path);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_grid62"))
            .current_dir(&scratch.0)
            .arg("history")
            .args(args)
            .output()
    };
    let read = |from: &str, to: &str, dest: &str| {
        run(&[
            "read",
            "site/icechunk",
            "site/manifest.json",
            "9.00005",
            "0.0005",
            from,
            to,
            dest,
        ])
    };

    let demo = summary(run(&["demo", "site"])?)?;
    assert_eq!(demo["sample_count"], 8);
    assert_eq!(demo["published"], "2024-12-04");
    assert_eq!(demo["height_m"], 2.25);
    let original = fs::read(scratch.0.join("site/history.json"))?;
    let history: Value = serde_json::from_slice(&original)?;
    assert_eq!(demo["snapshot"], history["samples"][7]["snapshot"]);
    assert_eq!(history["samples"][0]["height_m"], 0.);
    assert!(history["samples"][5]["height_m"].is_null());

    let day = "2024-05-20";
    let may = summary(read(day, day, "may")?)?;
    assert_eq!(
        may,
        json!({
            "output":"may", "sample_count":1, "snapshot":history["samples"][3]["snapshot"],
            "published":"2024-05-18", "height_m":3., "source_key":3
        })
    );
    let point: Value = serde_json::from_slice(&fs::read(scratch.0.join("may/history.json"))?)?;
    assert_eq!(
        point["samples"][0]["source"],
        json!({
            "survey":"C", "revision":2, "acquired":"2024-05-02"
        })
    );
    let replay = summary(read("2024-01-01", "2024-12-31", "replay")?)?;
    assert_eq!(replay["snapshot"], demo["snapshot"]);
    assert_eq!(fs::read(scratch.0.join("replay/history.json"))?, original);
    assert_eq!(
        fs::read_to_string(scratch.0.join("replay/history.svg"))?,
        include_str!("../../examples/history/history.svg")
    );

    refused(read("2024-02-30", day, "bad")?, "YYYY-MM-DD");
    refused(read(day, "2024-01-01", "bad")?, "FROM must precede");
    assert!(!scratch.0.join("bad").exists());
    refused(run(&["demo", "site"])?, "choose a new directory");
    refused(read(day, day, "site")?, "choose a new directory");
    assert_eq!(fs::read(scratch.0.join("site/history.json"))?, original);
    Ok(())
}
