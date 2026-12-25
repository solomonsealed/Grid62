//! Write north-up PixelIsArea GeoTIFFs. Coverage retains the distinction
//! between three kinds of absent observations in the change band.

use std::io::{Seek, Write};

use grid62::MosaicGrid;
use tiff::{
    encoder::{
        TiffEncoder, TiffValue,
        colortype::{ColorType, Gray8, Gray32Float},
    },
    tags::Tag,
};

use crate::{
    Result,
    common::{Cell, Comparison},
};

pub fn code(cell: Cell) -> u8 {
    match cell {
        Cell::Measured(_) => 0,
        Cell::New => 1,
        Cell::Lost => 2,
        Cell::Missing => 3,
    }
}

pub fn write(dir: &std::path::Path, comparison: &Comparison) -> Result<()> {
    encode(
        comparison,
        std::fs::File::create_new(dir.join("change.tif"))?,
        std::fs::File::create_new(dir.join("coverage.tif"))?,
    )
}

pub fn encode<W: Write + Seek>(comparison: &Comparison, heights: W, mask: W) -> Result<()> {
    let cells = || comparison.cells.iter().copied();
    let dz = || {
        cells().map(|cell| match cell {
            Cell::Measured(value) => value as f32,
            _ => f32::NAN,
        })
    };
    if dz().any(f32::is_infinite) {
        return Err("elevation difference exceeds float32 GeoTIFF range".into());
    }
    let grid = &comparison.grid;
    let change = "Elevation change in metres, after minus before";
    band::<Gray32Float>(heights, grid, change, Some("nan"), dz())?;
    let coverage = "0 measured, 1 new, 2 lost, 3 missing in both";
    band::<Gray8>(mask, grid, coverage, None, cells().map(code))
}

/// Write one band on a north-up UTM or WGS 84 grid, one strip of about 1 MB at a
/// time. The description must be ASCII.
pub fn band<C: ColorType>(
    output: impl Write + Seek,
    grid: &MosaicGrid,
    description: &str,
    nodata: Option<&str>,
    mut values: impl Iterator<Item = C::Inner>,
) -> Result<()>
where
    [C::Inner]: TiffValue,
{
    let [rows, cols] = grid.shape().map(|n| n as u32);
    let [dx, _, west, _, dy, north] = grid.transform();
    let epsg = grid.epsg() as u16;
    // Model type, CRS key, unit key and unit code for degrees or metres.
    let [model, crs, unit, code] = if epsg == 4326 {
        [2, 2048, 2054, 9102]
    } else {
        [1, 3072, 3076, 9001]
    };
    let keys = [
        1_u16, 1, 0, 4, 1024, 0, 1, model, 1025, 0, 1, 1, // PixelIsArea
        crs, 0, 1, epsg, unit, 0, 1, code,
    ];
    let mut encoder = TiffEncoder::new(output)?;
    let mut image = encoder.new_image::<C>(cols, rows)?;
    let tags = image.encoder();
    tags.write_tag(Tag::GeoKeyDirectoryTag, &keys[..])?;
    tags.write_tag(Tag::ModelPixelScaleTag, &[dx, -dy, 0.][..])?;
    tags.write_tag(Tag::ModelTiepointTag, &[0., 0., 0., west, north, 0.][..])?;
    if let Some(nodata) = nodata {
        tags.write_tag(Tag::GdalNodata, nodata)?;
    }
    tags.write_tag(Tag::ImageDescription, description)?;
    loop {
        let count = image.next_strip_sample_count() as usize;
        if count == 0 {
            break;
        }
        let strip: Vec<_> = values.by_ref().take(count).collect();
        image.write_strip(&strip)?;
    }
    image.finish()?;
    Ok(())
}
