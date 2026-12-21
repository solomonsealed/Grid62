//! Compare synthetic elevation surveys on a projected grid across 12°E.

mod common;
#[path = "../../shared/comparison/fixture.rs"]
mod fixture;
mod map;
#[path = "../../shared/comparison/raster.rs"]
mod raster;

use std::{env, fs, path::Path};

use common::{Cell, Comparison};
use grid62::{
    World,
    icechunk::{self, Repository},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn generate(dir: &Path) -> Result<Comparison> {
    fs::create_dir(dir)?;
    let storage = icechunk::new_local_filesystem_storage(&dir.join("icechunk")).await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    let (before, after) =
        fixture::surveys(&world, common::LAYER, common::LEVEL, &common::grid()?).await?;
    drop(world);

    let metadata = common::manifest(&before, &after, &common::grid()?);
    fs::write(
        dir.join("comparison.json"),
        serde_json::to_vec_pretty(&metadata)?,
    )?;

    let comparison = common::read(dir).await?;
    raster::write(dir, &comparison)?;
    fs::write(dir.join("change.svg"), map::render(&comparison))?;
    Ok(comparison)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [dir] = args.as_slice() else {
        return Err(
            "usage: cargo run --features geotiff --example terrain -- NEW_DIRECTORY".into(),
        );
    };
    let dir = Path::new(dir);
    let comparison = generate(dir).await?;
    let counts = coverage(&comparison.cells);
    println!(
        "Synthetic survey {} → {}",
        comparison.before, comparison.after
    );
    println!("Each pixel covers {} projected m²", comparison.cell_area());
    println!(
        "{} measured, {} new, {} lost, {} missing in both",
        counts[0], counts[1], counts[2], counts[3]
    );
    println!("Open {}", dir.join("change.svg").display());
    Ok(())
}

fn coverage(cells: &[Cell]) -> [usize; 4] {
    let mut counts = [0; 4];
    for cell in cells {
        counts[raster::code(*cell) as usize] += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiff::{
        decoder::{Decoder, DecodingResult},
        tags::Tag,
    };

    #[tokio::test]
    async fn compare_primary_cells_in_both_directions() -> Result<()> {
        let storage = icechunk::new_in_memory_storage().await?;
        let repo = Repository::create(None, storage, Default::default(), None, true).await?;
        let world = World::create(repo).await?;
        let (before, after) =
            fixture::surveys(&world, common::LAYER, common::LEVEL, &common::grid()?).await?;
        let touched = world
            .changed_windows(&before, &after, common::LAYER)
            .await?;
        for id in [32, 33] {
            let zone = grid62::Zone::new(id)?;
            assert!(touched.iter().any(|w| w.zone() == zone));
        }
        let forward = Comparison::between(&world, before.clone(), after.clone()).await?;
        let reverse = Comparison::between(&world, after, before).await?;
        assert_eq!(coverage(&forward.cells), [591, 21, 15, 13]);
        assert_eq!(forward.cells.len(), 640);
        // Adjacent centres at 833975 and 833985 m straddle 12°E.
        for col in [15, 16] {
            assert_eq!(forward.cells[6 * 32 + col], Cell::Measured(2.));
        }
        assert_eq!(forward.cells[14 * 32 + 8], Cell::Measured(-2.));
        assert_eq!(forward.cells[10], Cell::Measured(0.));
        for (&a, &b) in forward.cells.iter().zip(&reverse.cells) {
            assert_eq!(
                b,
                match a {
                    Cell::Measured(dz) => Cell::Measured(-dz),
                    Cell::New => Cell::Lost,
                    Cell::Lost => Cell::New,
                    Cell::Missing => Cell::Missing,
                }
            );
        }
        assert_eq!(
            map::render(&forward),
            include_str!("../../shared/comparison/change.svg")
        );
        Ok(())
    }

    #[tokio::test]
    async fn reopen_both_geotiffs_and_the_pinned_survey() -> Result<()> {
        let dir = env::temp_dir().join(format!("grid62-terrain-{}", std::process::id()));
        let original = generate(&dir).await?;
        assert!(generate(&dir).await.is_err());
        let mut change = Decoder::new(fs::File::open(dir.join("change.tif"))?)?;
        let mut mask = Decoder::new(fs::File::open(dir.join("coverage.tif"))?)?;
        for image in [&mut change, &mut mask] {
            assert_eq!(image.dimensions()?, (32, 20));
            assert_eq!(
                image.get_tag_f64_vec(Tag::ModelPixelScaleTag)?,
                [10., 10., 0.]
            );
            assert_eq!(
                image.get_tag_f64_vec(Tag::ModelTiepointTag)?,
                [0., 0., 0., 833_820., 300., 0.]
            );
            let keys = image.get_tag_u16_vec(Tag::GeoKeyDirectoryTag)?;
            assert_eq!(&keys[12..16], &[3072, 0, 1, 32632]);
        }
        let DecodingResult::F32(dz) = change.read_image()? else {
            panic!("expected float32")
        };
        let DecodingResult::U8(flags) = mask.read_image()? else {
            panic!("expected uint8")
        };
        for (i, &cell) in original.cells.iter().enumerate() {
            assert_eq!(flags[i], raster::code(cell));
            match cell {
                Cell::Measured(m) => assert_eq!(f64::from(dz[i]), m),
                _ => assert!(dz[i].is_nan()),
            }
        }
        // Even a later write inside the analysis window cannot move the saved pair.
        let storage = icechunk::new_local_filesystem_storage(&dir.join("icechunk")).await?;
        let repo = Repository::open(None, storage, Default::default()).await?;
        let world = World::open(repo).await?;
        let window =
            grid62::Window::new(grid62::Zone::new(32)?, common::LEVEL, 939_976, 73_387, 1, 1)?;
        let latest = world.write(common::LAYER, window, &[999.]).await?;
        assert_ne!(latest, original.after);
        let reopened = common::read(&dir).await?;
        assert_eq!(reopened.cells, original.cells);
        assert_eq!(reopened.after, original.after);
        // The signed UTM raster can itself be imported. Check each of its
        // 640 cells, including holes and the seam between the two zones.
        world.create_layer("change", common::LEVEL, "m").await?;
        let file = fs::File::open(dir.join("change.tif"))?;
        let mut reader = grid62::GeoTiffReader::new(file, 4096)?;
        let id = world
            .write_geotiff("change", common::LEVEL, &mut reader)
            .await?;
        let saved = world
            .mosaic_on_at(&id, "change", common::LEVEL, &original.grid)
            .await?;
        for (actual, expected) in saved.into_iter().zip(dz) {
            assert!(actual == expected || (actual.is_nan() && expected.is_nan()));
        }
        drop((world, change, mask, reader));
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
