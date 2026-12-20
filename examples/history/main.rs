//! Trace one point through published Grid62 snapshots. See README.md for the manifest.

mod reader;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let (output, _) = reader::run(&args).await?;
    println!("Wrote history.json and history.svg in {}", output.display());
    Ok(())
}
