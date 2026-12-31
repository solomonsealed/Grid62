//! Read the first image's georeferencing and sample metadata before any
//! pixel I/O. Keep inspection separate from supported import formats.

use std::io::{Read, Seek};

use tiff::{
    decoder::{Decoder, DecodingSampleType},
    tags::{CompressionMethod, Tag},
};

use super::{GeoTiffError, Unsupported};

/// gdalwarp options that convert samples without inventing any. Cells outside
/// the source would otherwise become zeros, and a no-data value that Float32
/// cannot represent could differ between the tag and the pixels.
pub(super) const TO_FLOAT32: &str = "-r near -ot Float32 -dstnodata nan";

const TILED: &str = "-co TILED=YES -co COMPRESS=DEFLATE";
const ROUNDING: &str = "Float32 keeps about seven digits. ";
const UNHIDE: &str = "To write no-data in place of hidden pixels, run gdalwarp";

/// Report a file that GDAL can convert. The advice ends with a command and
/// its specific options.
pub(super) fn convert(found: &str, advice: &str) -> GeoTiffError {
    GeoTiffError::NeedsConversion(format!(
        "found {found}. {advice} {TILED} input.tif output.tif"
    ))
}

/// The same where one command cannot do it: gdal_translate goes on with its
/// specific options from the output of the first.
fn convert_twice(found: &str, advice: &str, options: &str) -> GeoTiffError {
    GeoTiffError::NeedsConversion(format!(
        "found {found}. {advice} input.tif masked.tif && \
         gdal_translate {options} {TILED} masked.tif output.tif"
    ))
}

/// Header of a single-band, north-up GeoTIFF with a scale and tiepoint.
///
/// Use [`Self::read`] to examine the declared codes even for a foreign CRS,
/// PixelIsPoint registration, or a sample type or compression that Grid62
/// cannot import. A readable header alone does not guarantee an import.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct GeoTiffInfo {
    /// Geographic or projected CRS code from the GeoKey directory.
    pub epsg: u16,
    /// Raster registration code (1 for PixelIsArea, 2 for PixelIsPoint).
    pub registration: u16,
    /// Affine coefficients `[dx, 0, west, 0, -dy, north]` in source CRS units.
    /// The origin refers to the first pixel centre for PixelIsPoint headers.
    pub transform: [f64; 6],
    /// Image dimensions in `[rows, columns]` order.
    pub shape: [u32; 2],
    /// Native sample type reported by the TIFF decoder.
    pub sample_type: Option<DecodingSampleType>,
    /// TIFF compression code (1 for uncompressed).
    pub compression: u16,
    /// Declared GDAL no-data value rounded to Float32, which may itself be NaN
    /// or, past the end of that range, infinite.
    pub nodata: Option<f32>,
    // The decoder reports the next larger type for depths such as 12 bits.
    bits: u16,
    // Reconstructing the tiepoint from the rounded origin can move an edge.
    pub(super) tiepoint: [f64; 4],
}

impl GeoTiffInfo {
    /// Inspect a header without reading pixels or opening a write session.
    /// Invalid or ambiguous georeferencing is an error. For integer rasters
    /// this also rejects fractional no-data tags that round to a sample code.
    pub fn read(reader: impl Read + Seek) -> Result<Self, GeoTiffError> {
        Self::from_decoder(&mut Decoder::new(reader)?)
    }

    pub(super) fn from_decoder(tiff: &mut Decoder<impl Read + Seek>) -> Result<Self, GeoTiffError> {
        let (width, height) = tiff.dimensions()?;
        if width == 0 || height == 0 {
            return Err(Unsupported("expected a nonempty image"));
        }
        let bands: u16 = tiff.find_tag_unsigned(Tag::SamplesPerPixel)?.unwrap_or(1);
        if bands != 1 {
            let extra = tiff.find_tag(Tag::ExtraSamples)?;
            let extra = extra.map(|v| v.into_u16_vec()).transpose()?;
            // The two kinds of alpha band. gdal_translate would drop it, and
            // with it the knowledge of which pixels are hidden.
            if matches!(extra.as_deref(), Some([.., 1 | 2])) {
                let layout = tiff.image_chunk_buffer_layout(0).ok();
                let rounding = rounding(layout.and_then(|layout| layout.sample_type));
                return Err(convert_twice(
                    "an alpha band that can hide pixels, expected one band",
                    &format!("{rounding}{UNHIDE} {TO_FLOAT32}"),
                    "-b 1",
                ));
            }
            return Err(convert(
                &format!("{bands} bands, expected one"),
                "To extract the first, run gdal_translate -b 1",
            ));
        }
        let bits: u16 = tiff.find_tag_unsigned(Tag::BitsPerSample)?.unwrap_or(1);
        let photometric = tiff.get_tag_u32(Tag::PhotometricInterpretation)?;
        if photometric != 1 || bits < 8 {
            let found = match photometric {
                0 => "WhiteIsZero samples, expected BlackIsZero".into(),
                1 => format!("{bits}-bit samples, expected at least 8 bits"),
                3 => "a colour table, expected plain samples".into(),
                _ => return Err(Unsupported("expected a single BlackIsZero band")),
            };
            // GDAL keeps the depth of a file with fewer than eight bits.
            let widen = if bits < 8 { " -co NBITS=8" } else { "" };
            return Err(convert(
                &found,
                &format!(
                    "To keep the stored codes, run gdal_translate{widen} -co PHOTOMETRIC=MINISBLACK"
                ),
            ));
        }
        let orientation: u16 = tiff.find_tag_unsigned(Tag::Orientation)?.unwrap_or(1);
        if orientation != 1 {
            return Err(GeoTiffError::NeedsConversion(format!(
                "found TIFF orientation {orientation}, expected 1 (top left). \
                 GDAL ignores this tag, so its output can be flipped"
            )));
        }
        if let Some(matrix) = tiff.find_tag(Tag::ModelTransformationTag)? {
            return Err(reject_matrix(&matrix.into_f64_vec()?));
        }
        let (epsg, registration) = keys(&tiff.get_tag_u16_vec(Tag::GeoKeyDirectoryTag)?)?;
        let scale = tiff.get_tag_f64_vec(Tag::ModelPixelScaleTag)?;
        let tie = tiff.get_tag_f64_vec(Tag::ModelTiepointTag)?;
        let (&[dx, dy, _], &[i, j, _, x, y, _]) = (scale.as_slice(), tie.as_slice()) else {
            return Err(Unsupported("expected one pixel scale and one tiepoint"));
        };
        let west = x - i * dx;
        let north = y + j * dy;
        let east = west + f64::from(width) * dx;
        let south = north - f64::from(height) * dy;
        if !(west < east && south < north && east.is_finite() && south.is_finite()) {
            return Err(Unsupported("invalid extent or pixel scale"));
        }
        let sample_type = tiff.image_chunk_buffer_layout(0)?.sample_type;
        let nodata = nodata(tiff, sample_type)?;
        Ok(Self {
            epsg,
            registration,
            transform: [dx, 0., west, 0., -dy, north],
            shape: [height, width],
            sample_type,
            compression: tiff.find_tag_unsigned(Tag::Compression)?.unwrap_or(1),
            nodata,
            bits,
            tiepoint: [i, j, x, y],
        })
    }

    pub(super) fn check(&self) -> Result<(), GeoTiffError> {
        use CompressionMethod::{Deflate, LZW, OldDeflate, PackBits};
        use DecodingSampleType::{F32, I8, I16, I32, I64, U8, U16, U32, U64};

        if self.registration == 2 {
            return Err(convert(
                "PixelIsPoint, expected PixelIsArea",
                "If each value stands for the cell around its point, \
                 run gdal_translate -mo AREA_OR_POINT=Area",
            ));
        }
        if self.registration != 1 {
            return Err(Unsupported("expected PixelIsArea registration"));
        }
        let bits = self.bits;
        if !matches!(
            (self.sample_type, bits),
            (Some(U8), 8) | (Some(U16 | I16), 16) | (Some(F32), 32)
        ) {
            let kind = match self.sample_type {
                Some(U8 | U16 | U32 | U64) => "unsigned integer",
                Some(I8 | I16 | I32 | I64) => "signed integer",
                _ => "floating-point",
            };
            let rounding = if bits > 16 { ROUNDING } else { "" };
            return Err(convert(
                &format!("{bits}-bit {kind} samples, expected uint8, uint16, int16 or float32"),
                &format!("{rounding}To convert them, run gdalwarp {TO_FLOAT32}"),
            ));
        }
        if !matches!(
            CompressionMethod::from_u16_exhaustive(self.compression),
            CompressionMethod::None | LZW | Deflate | OldDeflate | PackBits
        ) {
            return Err(GeoTiffError::UnsupportedCompression(self.compression));
        }
        Ok(())
    }
}

// The first two rows of the matrix give x = a·col + b·row + west and
// y = d·col + e·row + north.
fn reject_matrix(matrix: &[f64]) -> GeoTiffError {
    let &[a, b, _, _, d, e, ..] = matrix else {
        return Unsupported("invalid ModelTransformationTag");
    };
    if b != 0. || d != 0. {
        convert(
            "a rotated grid, expected a north-up one",
            &format!(
                "Resampling repeats or drops some values. \
                 To turn it north-up, run gdalwarp {TO_FLOAT32}"
            ),
        )
    } else if a > 0. && e > 0. {
        convert(
            "rows from south to north, expected north to south",
            &format!("To flip them, run gdalwarp {TO_FLOAT32}"),
        )
    } else if a > 0. && e < 0. {
        convert(
            "a ModelTransformationTag, expected a pixel scale and one tiepoint",
            "To replace it, run gdal_translate",
        )
    } else if a < 0. && e != 0. {
        Unsupported("found columns from east to west, expected west to east")
    } else {
        Unsupported("invalid ModelTransformationTag")
    }
}

/// Advise how to apply a mask inside the file. With a no-data value in the file,
/// gdalwarp ignores the mask unless it is told to ignore that value, which then
/// has to be declared again.
pub(super) fn reject_mask(
    tiff: &mut Decoder<impl Read + Seek>,
) -> Result<GeoTiffError, GeoTiffError> {
    let sample_type = tiff.image_chunk_buffer_layout(0)?.sample_type;
    let rounding = rounding(sample_type);
    let found = "a mask that can hide pixels, expected no-data values";
    Ok(match nodata(tiff, sample_type)? {
        None => convert(found, &format!("{rounding}{UNHIDE} {TO_FLOAT32}")),
        Some(nodata) => convert_twice(
            found,
            &format!("{rounding}{UNHIDE} -srcnodata none {TO_FLOAT32}"),
            &format!("-a_nodata {nodata}"),
        ),
    })
}

fn rounding(sample_type: Option<DecodingSampleType>) -> &'static str {
    use DecodingSampleType::{F32, I16, U8, U16};

    match sample_type {
        Some(U8 | U16 | I16 | F32) => "",
        _ => ROUNDING,
    }
}

fn nodata(
    tiff: &mut Decoder<impl Read + Seek>,
    sample_type: Option<DecodingSampleType>,
) -> Result<Option<f32>, GeoTiffError> {
    tiff.find_tag(Tag::GdalNodata)?
        .map(|v| parse_nodata(&v.into_string()?, sample_type))
        .transpose()
}

fn parse_nodata(text: &str, sample_type: Option<DecodingSampleType>) -> Result<f32, GeoTiffError> {
    use DecodingSampleType::{I16, U8, U16};

    let text = text.trim_end_matches('\0').trim();
    let value: f32 = text
        .parse()
        .map_err(|_| Unsupported("invalid GDAL_NODATA value"))?;
    // Every supported integer code round-trips through f32 exactly.
    let matches_code = match sample_type {
        Some(U8) => f32::from(value as u8) == value,
        Some(U16) => f32::from(value as u16) == value,
        Some(I16) => f32::from(value as i16) == value,
        _ => false,
    };
    if matches_code && !is_decimal_integer(text) {
        return Err(Unsupported(
            "fractional GDAL_NODATA rounds to an integer sample. Specify an exact no-data code",
        ));
    }
    Ok(value)
}

// Check the original decimal digits since even f64 can round a fraction
// to a whole number or underflow to zero. Trailing zeros cancel decimal places.
fn is_decimal_integer(text: &str) -> bool {
    let unsigned = text.trim_start_matches(['+', '-']);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let zeros = whole
        .bytes()
        .chain(fraction.bytes())
        .rev()
        .take_while(|&b| b == b'0')
        .count();
    zeros == whole.len() + fraction.len()
        || exponent
            .parse::<i64>()
            .is_ok_and(|e| e >= fraction.len() as i64 - zeros as i64)
}

// A key is [id, storage tag, count, value or offset]. Accept only inline
// scalar codes for the properties that identify the horizontal grid.
fn keys(directory: &[u16]) -> Result<(u16, u16), GeoTiffError> {
    let [1, 1, 0 | 1, count, entries @ ..] = directory else {
        return Err(Unsupported("invalid GeoKey directory header"));
    };
    if entries.len() != usize::from(*count) * 4 {
        return Err(Unsupported("invalid GeoKey directory size"));
    }
    let entries = entries.as_chunks::<4>().0;
    let code = |id| {
        let mut found = entries.iter().filter(|e| e[0] == id);
        match (found.next(), found.next()) {
            (None, _) => Ok(None),
            (Some([_, 0, 1, value]), None) => Ok(Some(*value)),
            _ => Err(Unsupported("duplicate or non-inline GeoKey code")),
        }
    };
    let registration = code(1025)?.ok_or(Unsupported("missing raster registration"))?;
    let geographic = code(2048)?;
    let projected = code(3072)?;
    let epsg = match (code(1024)?, geographic, projected) {
        (Some(2), Some(crs), None) if !matches!(crs, 32601..=32660 | 32701..=32760) => crs,
        (Some(1), _, Some(crs)) if crs != 4326 => crs,
        _ => {
            return Err(Unsupported(
                "missing or conflicting GeoTIFF model and CRS codes",
            ));
        }
    };
    if matches!(epsg, 4326 | 32601..=32660 | 32701..=32760)
        && (geographic.is_some_and(|id| id != 4326)
            || code(2050)?.is_some_and(|id| id != 6326)
            || code(2054)?.is_some_and(|id| id != 9102)
            || code(2056)?.is_some_and(|id| id != 7030)
            || code(3076)?.is_some_and(|id| id != 9001)
            || entries
                .iter()
                .any(|e| matches!(e[0], 2062 | 3074 | 3075 | 3077..=3095)))
    {
        return Err(Unsupported(
            "conflicting WGS 84 datum, units or projection parameters",
        ));
    }
    Ok((epsg, registration))
}
