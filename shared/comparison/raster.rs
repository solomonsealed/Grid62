//! Write projected, north-up PixelIsArea GeoTIFFs. Coverage retains the
//! distinction between three kinds of absent observations in the change band.

use std::io::{Seek, Write};

use tiff::{
    encoder::{
        TiffEncoder,
        colortype::{Gray8, Gray32Float},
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
    let [rows, cols] = comparison.grid.shape().map(|n| n as u32);
    let [dx, _, west, _, dy, north] = comparison.grid.transform();
    let keys = [
        1_u16,
        1,
        0,
        4,
        1024,
        0,
        1,
        1, // projected model
        1025,
        0,
        1,
        1, // PixelIsArea
        3072,
        0,
        1,
        comparison.grid.epsg() as u16,
        3076,
        0,
        1,
        9001, // horizontal metres
    ];
    let scale = [dx, -dy, 0.];
    let tie = [0., 0., 0., west, north, 0.];
    let mut heights = TiffEncoder::new(heights)?;
    let mut mask = TiffEncoder::new(mask)?;
    let mut change = heights.new_image::<Gray32Float>(cols, rows)?;
    let mut coverage = mask.new_image::<Gray8>(cols, rows)?;
    for tags in [change.encoder(), coverage.encoder()] {
        tags.write_tag(Tag::GeoKeyDirectoryTag, &keys[..])?;
        tags.write_tag(Tag::ModelPixelScaleTag, &scale[..])?;
        tags.write_tag(Tag::ModelTiepointTag, &tie[..])?;
    }
    change.encoder().write_tag(Tag::GdalNodata, "nan")?;
    change.encoder().write_tag(
        Tag::ImageDescription,
        "Elevation change in metres, after minus before",
    )?;
    coverage.encoder().write_tag(
        Tag::ImageDescription,
        "0 measured, 1 new, 2 lost, 3 missing in both",
    )?;
    let dz: Vec<_> = comparison
        .cells
        .iter()
        .map(|&cell| match cell {
            Cell::Measured(value) => value as f32,
            _ => f32::NAN,
        })
        .collect();
    if dz.iter().any(|v| v.is_infinite()) {
        return Err("elevation difference exceeds float32 GeoTIFF range".into());
    }
    let flags: Vec<_> = comparison.cells.iter().copied().map(code).collect();
    change.write_data(&dz)?;
    coverage.write_data(&flags)?;
    Ok(())
}
