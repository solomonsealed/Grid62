//! Convert between physical f32 values and a layer's Zarr storage type.

use crate::{Error, Result};

/// Storage type for [`World::create_layer_with_type`](crate::World::create_layer_with_type).
///
/// All reads and writes use `f32` values. NaN represents an unwritten or cleared
/// cell. Integer layers reserve one code for NaN and reject values that would
/// need rounding or clipping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DataType {
    /// Single-precision floating point with a NaN fill value.
    Float32,
    /// Whole numbers from 0 to 254, with 255 reserved for fill.
    UInt8,
    /// Whole numbers from −32,767 to 32,767, with −32,768 reserved for fill.
    Int16,
    /// Whole numbers from 0 to 65,534, with 65,535 reserved for fill.
    UInt16,
}

impl DataType {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Float32 => "float32",
            Self::UInt8 => "uint8",
            Self::Int16 => "int16",
            Self::UInt16 => "uint16",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::Float32, Self::UInt8, Self::Int16, Self::UInt16]
            .into_iter()
            .find(|ty| ty.name() == name)
    }

    pub(crate) fn width(self) -> usize {
        match self {
            Self::Float32 => 4,
            Self::UInt8 => 1,
            Self::Int16 | Self::UInt16 => 2,
        }
    }

    pub(crate) fn fill(self) -> f32 {
        match self {
            Self::Float32 => f32::NAN,
            Self::UInt8 => u8::MAX.into(),
            Self::Int16 => i16::MIN.into(),
            Self::UInt16 => u16::MAX.into(),
        }
    }

    /// Check the entire patch before writing its first chunk.
    pub(crate) fn validate(self, values: &[f32]) -> Result<()> {
        let range = match self {
            Self::Float32 => return Ok(()),
            Self::UInt8 => 0.0..=f32::from(u8::MAX - 1),
            Self::Int16 => f32::from(i16::MIN + 1)..=f32::from(i16::MAX),
            Self::UInt16 => 0.0..=f32::from(u16::MAX - 1),
        };
        for &value in values {
            if !value.is_nan() && (value.fract() != 0.0 || !range.contains(&value)) {
                return Err(Error::InvalidValue {
                    data_type: self,
                    value,
                });
            }
        }
        Ok(())
    }

    /// Decode a single cell from a chunk whose length was already checked.
    pub(crate) fn decode(self, data: &[u8]) -> f32 {
        let value = match self {
            Self::Float32 => return f32::from_le_bytes([data[0], data[1], data[2], data[3]]),
            Self::UInt8 => f32::from(data[0]),
            Self::Int16 => f32::from(i16::from_le_bytes([data[0], data[1]])),
            Self::UInt16 => f32::from(u16::from_le_bytes([data[0], data[1]])),
        };
        if value == self.fill() {
            f32::NAN
        } else {
            value
        }
    }

    /// Whether storing this value would change the cell. Any two NaNs are the
    /// same missing value.
    pub(crate) fn differs(self, value: f32, data: &[u8]) -> bool {
        let old = self.decode(data);
        let same = match self {
            // Integers have no negative zero to preserve.
            Self::Float32 => value.to_bits() == old.to_bits(),
            _ => value == old,
        };
        !same && !(value.is_nan() && old.is_nan())
    }

    /// Write one validated cell. All supported integer codes are exact in f32.
    pub(crate) fn encode(self, value: f32, data: &mut [u8]) {
        let value = if self != Self::Float32 && value.is_nan() {
            self.fill()
        } else {
            value
        };
        match self {
            Self::Float32 => data.copy_from_slice(&value.to_le_bytes()),
            Self::UInt8 => data[0] = value as u8,
            Self::Int16 => data.copy_from_slice(&(value as i16).to_le_bytes()),
            Self::UInt16 => data.copy_from_slice(&(value as u16).to_le_bytes()),
        }
    }
}
