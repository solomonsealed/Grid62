//! Group a synthetic elevation comparison into areas for field inspection.

#[path = "../terrain/common.rs"]
mod common;

use std::{
    env,
    io::{self, BufWriter, Write},
    path::Path,
};

#[path = "../../cli/src/comparison/regions.rs"]
mod regions;
use regions::export;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "regions <survey-dir> [threshold-metres]
Use the directory created by the terrain example. Group changes whose magnitude
exceeds the threshold (default 0 m). Writes GeoJSON to stdout and a table to stderr.";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (dir, threshold) = match args.as_slice() {
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        [dir] => (dir, 0.),
        [dir, value] => (dir, value.to_str().ok_or(HELP)?.parse()?),
        _ => return Err(HELP.into()),
    };
    let survey = common::read(Path::new(dir)).await?;
    eprintln!("Survey {} → {}", survey.before, survey.after);
    let mut out = BufWriter::new(io::stdout().lock());
    export(
        &survey.grid,
        &survey.cells,
        survey.cell_area(),
        threshold,
        &mut io::stderr().lock(),
        &mut out,
        &survey.metadata(),
    )?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests;
