//! Render a synthetic island across UTM zones 10 and 11, entirely in memory.
//! Run `cargo run --example xyz > island.ppm`.

use std::io::{self, BufWriter, Write};

use grid62::{Level, World, XyzTile, icechunk};

fn island(lon: f64, lat: f64) -> Option<f32> {
    // Bend a ridge across 120°W. Leave the sea unwritten.
    let x = (lon + 119.97) / 0.08;
    let y = (lat - 39.028) / 0.062;
    let ridge = y - 0.24 * (4. * x).sin();
    let folds = 0.10 * ((9. * x + 3. * y).sin() + (13. * y + 2. * x).cos());
    let z = 0.88 - x * x - 1.6 * ridge * ridge + folds;
    (z > 0.).then_some((1000. * z) as f32)
}

fn palette(height: f32) -> [u8; 4] {
    // A fixed scale keeps the same 100 m bands on neighbouring tiles.
    let t = (height / 100.).floor().clamp(0., 10.) / 10.;
    [
        (16. + 229. * t.powi(3)) as u8,
        (45. + 188. * t) as u8,
        (72. + 97. * t) as u8,
        255,
    ]
}

// Row-major RGBA bytes from the northwest. Missing cells are transparent.
fn render(cells: &[f32], colour: impl Fn(f32) -> [u8; 4]) -> Vec<u8> {
    let pixel = |&cell: &f32| if cell.is_nan() { [0; 4] } else { colour(cell) };
    cells.iter().flat_map(pixel).collect()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer("height", Level::M50, "m").await?;
    let bounds = [-120.06, 38.955, -119.88, 39.10];
    let id = world
        .write_from("height", bounds, Level::M50, island)
        .await?;

    let tile = XyzTile::new(11, 341, 782)?;
    let cells = world.at(&id).await?.sample("height", &tile.grid()?).await?;
    let rgba = render(&cells, palette);

    // PPM stores RGB, so give transparent pixels a midnight blue background.
    let mut out = BufWriter::new(io::stdout().lock());
    writeln!(out, "P6\n256 256\n255")?;
    for pixel in rgba.as_chunks::<4>().0 {
        out.write_all(if pixel[3] == 0 {
            &[7, 12, 22]
        } else {
            &pixel[..3]
        })?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_cells_are_transparent_and_never_coloured() {
        let colour = |cell: f32| {
            assert!(!cell.is_nan());
            [cell as u8, 100, 200, 128]
        };
        let rgba = render(&[9., f32::NAN, 0.], colour);
        assert_eq!(rgba, [9, 100, 200, 128, 0, 0, 0, 0, 0, 100, 200, 128]);
    }
}
