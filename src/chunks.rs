//! Copy only the rows intersecting each chunk. Both buffers run north to south.

use std::ops::Range;

use icechunk::{
    Store,
    format::ByteRange,
    store::{KeyNotFoundError, StoreErrorKind},
};

use crate::{Error, Result, Window, metadata::ArrayPath};

pub(crate) const SIDE: usize = 1000;
const CELLS: usize = SIDE * SIDE;

struct Chunk {
    key: String,
    row: usize,
    col: usize,
    cell_bytes: usize,
}

fn chunks(array: &ArrayPath, w: Window) -> impl Iterator<Item = Chunk> {
    let rows = w.row() / SIDE..(w.row() + w.rows()).div_ceil(SIDE);
    let cols = w.col() / SIDE..(w.col() + w.cols()).div_ceil(SIDE);
    rows.flat_map(move |r| cols.clone().map(move |c| Chunk::new(array, r, c)))
}

impl Chunk {
    fn new(array: &ArrayPath, r: usize, c: usize) -> Self {
        Self {
            key: format!("{}/c/{r}/{c}", array.key),
            row: r * SIDE,
            col: c * SIDE,
            cell_bytes: array.data_type.width(),
        }
    }

    // Pair each row's range in window cells with its range in chunk bytes.
    fn rows(&self, w: Window) -> impl Iterator<Item = (Range<usize>, Range<usize>)> {
        let start = self.col.max(w.col());
        let width = (self.col + SIDE).min(w.col() + w.cols()) - start;
        let rows = self.row.max(w.row())..(self.row + SIDE).min(w.row() + w.rows());
        rows.map(move |row| {
            let i = (row - w.row()) * w.cols() + (start - w.col());
            let j = (row - self.row) * SIDE + (start - self.col);
            (
                i..i + width,
                j * self.cell_bytes..(j + width) * self.cell_bytes,
            )
        })
    }

    async fn load(&self, store: &Store) -> Result<Option<Vec<u8>>> {
        let encoded = match store.get(&self.key, &ByteRange::ALL).await {
            Ok(bytes) => bytes,
            Err(e)
                if matches!(
                    e.kind,
                    StoreErrorKind::NotFound(KeyNotFoundError::ChunkNotFound { .. })
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let bytes = CELLS * self.cell_bytes;
        let raw = zstd::bulk::decompress(&encoded, bytes)?;
        if raw.len() != bytes {
            return Err(Error::Incompatible(self.key.clone()));
        }
        Ok(Some(raw))
    }
}

// A mosaic visits sparse sets of cells. Keep one checked chunk in its native
// representation for the next tile, including a missing chunk (no bytes).
pub(crate) struct PointReader<'a> {
    store: &'a Store,
    key: String,
    raw: Option<Vec<u8>>,
}

impl<'a> PointReader<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self {
            store,
            key: String::new(),
            raw: None,
        }
    }

    // The output starts as NaN, and each index belongs to exactly one group.
    pub async fn gather(
        &mut self,
        array: &ArrayPath,
        row: usize,
        col: usize,
        points: &[(usize, usize, usize)],
        output: &mut [f32],
    ) -> Result<()> {
        let chunk = Chunk::new(array, row, col);
        if self.key != chunk.key {
            // Release the previous buffer before decoding its replacement.
            self.key.clear();
            self.raw = None;
            self.raw = chunk.load(self.store).await?;
            self.key = chunk.key;
        }
        if let Some(raw) = &self.raw {
            for &(r, c, index) in points {
                let cell = (r - chunk.row) * SIDE + (c - chunk.col);
                let start = cell * chunk.cell_bytes;
                output[index] = array
                    .data_type
                    .decode(&raw[start..start + chunk.cell_bytes]);
            }
        }
        Ok(())
    }
}

pub(crate) async fn read(store: &Store, array: &ArrayPath, w: Window) -> Result<Vec<f32>> {
    let count = w.rows() * w.cols();
    if count > 1 << 28 {
        return Err(Error::TooLarge);
    }
    let mut result = vec![f32::NAN; count];
    for chunk in chunks(array, w) {
        if let Some(raw) = chunk.load(store).await? {
            for (cells, bytes) in chunk.rows(w) {
                for (value, data) in result[cells]
                    .iter_mut()
                    .zip(raw[bytes].chunks_exact(chunk.cell_bytes))
                {
                    *value = array.data_type.decode(data);
                }
            }
        }
    }
    Ok(result)
}

pub(crate) async fn write(
    store: &Store,
    array: &ArrayPath,
    w: Window,
    values: &[f32],
) -> Result<()> {
    let expected = w.rows() * w.cols();
    if values.len() != expected {
        return Err(Error::Shape {
            expected,
            actual: values.len(),
        });
    }
    let data_type = array.data_type;
    data_type.validate(values)?;
    for chunk in chunks(array, w) {
        let existing = chunk.load(store).await?;
        let missing = existing.is_none();
        let mut raw = existing.unwrap_or_else(|| {
            let mut fill = vec![0; chunk.cell_bytes];
            data_type.encode(f32::NAN, &mut fill);
            fill.repeat(CELLS)
        });
        for (cells, bytes) in chunk.rows(w) {
            for (value, data) in values[cells]
                .iter()
                .zip(raw[bytes].chunks_exact_mut(chunk.cell_bytes))
            {
                data_type.encode(*value, data);
            }
        }
        if raw
            .chunks_exact(chunk.cell_bytes)
            .all(|data| data_type.decode(data).is_nan())
        {
            if !missing {
                store.delete(&chunk.key).await?;
            }
        } else {
            let mut codec = zstd::bulk::Compressor::new(5)?;
            codec.include_checksum(true)?;
            store.set(&chunk.key, codec.compress(&raw)?.into()).await?;
        }
    }
    Ok(())
}
