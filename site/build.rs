//! Assemble a portable site from the repository root and a built Grid62 CLI.
use std::{env, fs, path::Path, process::Command};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().collect();
    let [_, cli, directory] = args.as_slice() else {
        return Err("usage: build-site GRID62_BINARY NEW_DIRECTORY".into());
    };
    let out = Path::new(directory);
    fs::create_dir(out)?;
    for source in [
        "site/index.html",
        "site/style.css",
        "docs/sierra.jpg",
        "docs/zones.svg",
        "cli/src/comparison/change.svg",
        "LICENSE",
        "NOTICE",
    ] {
        let name = Path::new(source).file_name().unwrap();
        fs::copy(source, out.join(name))?;
    }
    let archive = out.join("Grid62.zip");
    let status = Command::new(cli)
        .arg("demo-bundle")
        .arg(&archive)
        .status()?;
    if !status.success() || fs::metadata(&archive)?.len() == 0 {
        return Err("could not generate the QGIS archive".into());
    }
    Ok(())
}
