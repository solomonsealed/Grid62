use std::io::Cursor;

use tiff::{
    encoder::{TiffEncoder, colortype::Gray32Float},
    tags::Tag,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// The tiepoint at the interior corner of all four pixels is on a UTM boundary.
pub fn fixture(
    crs: u16,
    registration: u16,
    scale: f64,
    lat: f64,
    cells: [f32; 4],
) -> Result<Cursor<Vec<u8>>> {
    let mut bytes = Cursor::new(Vec::new());
    {
        let mut encoder = TiffEncoder::new(&mut bytes)?;
        let mut image = encoder.new_image::<Gray32Float>(2, 2)?;
        image.rows_per_strip(1)?;
        let keys = [
            1_u16,
            1,
            0,
            4,
            1024,
            0,
            1,
            2,
            1025,
            0,
            1,
            registration,
            2048,
            0,
            1,
            crs,
            2054,
            0,
            1,
            9102,
        ];
        let tags = image.encoder();
        tags.write_tag(Tag::GeoKeyDirectoryTag, &keys[..])?;
        tags.write_tag(Tag::ModelPixelScaleTag, &[scale, scale, 0.0][..])?;
        tags.write_tag(Tag::ModelTiepointTag, &[1_f64, 1., 0., 12., lat, 0.][..])?;
        tags.write_tag(Tag::GdalNodata, "-9999")?;
        image.write_data(&cells)?;
    }
    bytes.set_position(0);
    Ok(bytes)
}

pub const STEP: f64 = 1.0 / 64.0;
