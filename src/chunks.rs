//! Copy only the rows intersecting each chunk. Both buffers run north to south.

use std::ops::Range;

use icechunk::{
    Store,
    format::ByteRange,
    store::{KeyNotFoundError, StoreErrorKind},
};

use crate::{Error, Result, Window};

pub(crate) const SIDE: usize = 1000;
const BYTES: usize = SIDE * SIDE * size_of::<f32>();

struct Chunk {
    key: String,
    row: usize,
    col: usize,
}

fn chunks(path: &str, w: Window) -> impl Iterator<Item = Chunk> {
    let rows = w.row() / SIDE..(w.row() + w.rows()).div_ceil(SIDE);
    let cols = w.col() / SIDE..(w.col() + w.cols()).div_ceil(SIDE);
    rows.flat_map(move |r| {
        cols.clone().map(move |c| Chunk {
            key: format!("{path}/c/{r}/{c}"),
            row: r * SIDE,
            col: c * SIDE,
        })
    })
}

impl Chunk {
    // Pair each row's range in window cells with its range in chunk bytes.
    fn rows(&self, w: Window) -> impl Iterator<Item = (Range<usize>, Range<usize>)> {
        let start = self.col.max(w.col());
        let width = (self.col + SIDE).min(w.col() + w.cols()) - start;
        let rows = self.row.max(w.row())..(self.row + SIDE).min(w.row() + w.rows());
        rows.map(move |row| {
            let i = (row - w.row()) * w.cols() + (start - w.col());
            let j = (row - self.row) * SIDE + (start - self.col);
            (i..i + width, j * 4..(j + width) * 4)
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
        let raw = zstd::bulk::decompress(&encoded, BYTES)?;
        if raw.len() != BYTES {
            return Err(Error::Incompatible(self.key.clone()));
        }
        Ok(Some(raw))
    }
}

pub(crate) async fn read(store: &Store, path: &str, w: Window) -> Result<Vec<f32>> {
    let count = w.rows() * w.cols();
    if count > 1 << 28 {
        return Err(Error::TooLarge);
    }
    let mut result = vec![f32::NAN; count];
    for chunk in chunks(path, w) {
        if let Some(raw) = chunk.load(store).await? {
            for (cells, bytes) in chunk.rows(w) {
                for (value, data) in result[cells].iter_mut().zip(raw[bytes].as_chunks::<4>().0) {
                    *value = f32::from_le_bytes(*data);
                }
            }
        }
    }
    Ok(result)
}

pub(crate) async fn write(store: &Store, path: &str, w: Window, values: &[f32]) -> Result<()> {
    let expected = w.rows() * w.cols();
    if values.len() != expected {
        return Err(Error::Shape {
            expected,
            actual: values.len(),
        });
    }
    for chunk in chunks(path, w) {
        let existing = chunk.load(store).await?;
        let missing = existing.is_none();
        let mut raw = existing.unwrap_or_else(|| f32::NAN.to_le_bytes().repeat(SIDE * SIDE));
        for (cells, bytes) in chunk.rows(w) {
            for (value, data) in values[cells].iter().zip(raw[bytes].as_chunks_mut::<4>().0) {
                *data = value.to_le_bytes();
            }
        }
        if raw
            .as_chunks::<4>()
            .0
            .iter()
            .all(|b| f32::from_le_bytes(*b).is_nan())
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
