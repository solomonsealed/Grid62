//! Copy only the rows intersecting each chunk. Both buffers run north to south.

use std::ops::Range;

use icechunk::{
    Store,
    format::ByteRange,
    store::{KeyNotFoundError, StoreErrorKind},
};

use crate::{DataType, Error, Patch, Result, Window, metadata::ArrayPath};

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

    fn replace(&self, raw: &mut Option<Vec<u8>>, data_type: DataType, w: Window, values: &[f32]) {
        for (cells, bytes) in self.rows(w) {
            let row = &values[cells];
            if raw.is_none() && row.iter().all(|v| v.is_nan()) {
                continue;
            }
            let buffer = raw.get_or_insert_with(|| empty_chunk(data_type));
            for (value, data) in row
                .iter()
                .zip(buffer[bytes].chunks_exact_mut(self.cell_bytes))
            {
                data_type.encode(*value, data);
            }
        }
    }

    async fn load(&self, store: &Store) -> Result<Option<Vec<u8>>> {
        count!(loads);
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
        count!(decodes);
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

fn empty_chunk(data_type: DataType) -> Vec<u8> {
    let mut fill = vec![0; data_type.width()];
    data_type.encode(f32::NAN, &mut fill);
    fill.repeat(CELLS)
}

fn validate(data_type: DataType, w: Window, values: &[f32]) -> Result<()> {
    let expected = w.rows() * w.cols();
    if values.len() != expected {
        return Err(Error::Shape {
            expected,
            actual: values.len(),
        });
    }
    data_type.validate(values)
}

pub(crate) async fn write(
    store: &Store,
    array: &ArrayPath,
    w: Window,
    values: &[f32],
) -> Result<()> {
    write_run(store, array, w, values, &[]).await
}

// Only single-chunk patches can share a run. Validate the first patch
// before touching any of its chunks, even if it spans several.
pub(crate) async fn write_run(
    store: &Store,
    array: &ArrayPath,
    w: Window,
    values: &[f32],
    following: &[Patch<'_>],
) -> Result<()> {
    let data_type = array.data_type;
    validate(data_type, w, values)?;
    let mut result = Ok(());
    edit(store, array, w, |chunk, mut raw| {
        chunk.replace(&mut raw, data_type, w, values);
        // A caller-owned session must retain all earlier valid edits even
        // when a later patch fails. Flush that prefix before returning.
        result = following.iter().try_for_each(|patch| {
            validate(data_type, patch.window, patch.values)?;
            chunk.replace(&mut raw, data_type, patch.window, patch.values);
            Ok(())
        });
        Ok(raw)
    })
    .await?;
    result
}

// Sample in tile order directly into native bytes. A missing chunk needs no
// allocation until the first non-fill sample.
pub(crate) async fn sample(
    store: &Store,
    array: &ArrayPath,
    tile: Window,
    mut source: impl FnMut(usize) -> Result<Option<f32>>,
) -> Result<()> {
    let data_type = array.data_type;
    edit(store, array, tile, |chunk, mut raw| {
        let mut changed = false;
        for (cells, bytes) in chunk.rows(tile) {
            for (i, offset) in cells.zip(bytes.step_by(chunk.cell_bytes)) {
                let Some(value) = source(i)? else { continue };
                if raw.is_none() && value.is_nan() {
                    continue;
                }
                let buffer = raw.get_or_insert_with(|| empty_chunk(data_type));
                let data = &mut buffer[offset..offset + chunk.cell_bytes];
                let old = data_type.decode(data);
                if value.to_bits() == old.to_bits() || (value.is_nan() && old.is_nan()) {
                    continue;
                }
                data_type.validate(&[value])?;
                data_type.encode(value, data);
                changed = true;
            }
        }
        Ok(if changed { raw } else { None })
    })
    .await
}

// The callback owns the loaded buffer. Return it to flush, or None to skip
// the write. All-fill buffers are removed from storage.
async fn edit(
    store: &Store,
    array: &ArrayPath,
    w: Window,
    mut apply: impl FnMut(&Chunk, Option<Vec<u8>>) -> Result<Option<Vec<u8>>>,
) -> Result<()> {
    let data_type = array.data_type;
    for chunk in chunks(array, w) {
        let existing = chunk.load(store).await?;
        let Some(raw) = apply(&chunk, existing)? else {
            continue;
        };
        if raw
            .chunks_exact(chunk.cell_bytes)
            .all(|data| data_type.decode(data).is_nan())
        {
            // A missing chunk acquires a buffer only after a non-fill write.
            // If a later patch clears it, retain the deletion in the history.
            count!(deletes);
            store.delete(&chunk.key).await?;
        } else {
            let mut codec = zstd::bulk::Compressor::new(5)?;
            codec.include_checksum(true)?;
            count!(encodes);
            store.set(&chunk.key, codec.compress(&raw)?.into()).await?;
        }
    }
    Ok(())
}
