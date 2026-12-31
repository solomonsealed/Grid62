//! Copy only the rows intersecting each chunk. Both buffers run north to south.

use std::{
    collections::HashMap,
    mem,
    ops::{Deref, Range},
};

use futures_util::{StreamExt, stream};
use icechunk::{
    Store,
    format::ByteRange,
    store::{KeyNotFoundError, StoreErrorKind},
};

use crate::{DataType, Error, Patch, Result, Window, Zone, metadata::ArrayPath, task::run};

pub(crate) const SIDE: usize = Window::CHUNK_SIDE;
const CELLS: usize = SIDE * SIDE;
// Requests waiting on storage for one read. Each holds compressed bytes only.
const IN_FLIGHT: usize = 16;

struct Chunk {
    key: String,
    row: usize,
    col: usize,
    cell_bytes: usize,
}

fn chunks(array: &ArrayPath, w: Window) -> impl Iterator<Item = Chunk> {
    w.chunks().map(|part| {
        let [r, c] = part.chunk;
        Chunk::new(array, r, c)
    })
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
        let part = w.part([self.row / SIDE, self.col / SIDE]);
        let [top, left] = part.offset;
        let width = part.cols.len();
        part.rows.enumerate().map(move |(n, row)| {
            let i = (top + n) * w.cols() + left;
            let j = row * SIDE + part.cols.start;
            (
                i..i + width,
                j * self.cell_bytes..(j + width) * self.cell_bytes,
            )
        })
    }

    // Report whether any stored value changed.
    fn replace(
        &self,
        raw: &mut Option<Vec<u8>>,
        data_type: DataType,
        w: Window,
        values: &[f32],
    ) -> bool {
        let mut changed = false;
        let mut line = Vec::new();
        for (cells, bytes) in self.rows(w) {
            let row = &values[cells];
            if raw.is_none() && row.iter().all(|v| v.is_nan()) {
                continue;
            }
            let stored = &mut raw.get_or_insert_with(|| empty_chunk(data_type))[bytes];
            line.resize(stored.len(), 0);
            for (value, data) in row.iter().zip(line.chunks_exact_mut(self.cell_bytes)) {
                data_type.encode(*value, data);
            }
            // Different bytes hold different values, except that float32 has
            // many NaNs. Integers use one fill code.
            let equal = *stored == *line
                || data_type == DataType::Float32
                    && row
                        .iter()
                        .zip(stored.as_chunks::<4>().0)
                        .all(|(value, old)| !data_type.differs(*value, old));
            if !equal {
                stored.copy_from_slice(&line);
                changed = true;
            }
        }
        changed
    }

    // Compressed bytes, or None for a chunk that is absent from the snapshot.
    async fn fetch(&self, store: &Store) -> Result<Option<impl Deref<Target = [u8]> + use<>>> {
        count!(loads);
        let (store, key) = (store.clone(), self.key.clone());
        run(async move {
            match store.get(&key, &ByteRange::ALL).await {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e)
                    if matches!(
                        e.kind,
                        StoreErrorKind::NotFound(KeyNotFoundError::ChunkNotFound { .. })
                    ) =>
                {
                    Ok(None)
                }
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    fn decode(&self, encoded: &[u8]) -> Result<Vec<u8>> {
        let bytes = CELLS * self.cell_bytes;
        count!(decodes);
        let raw = zstd::bulk::decompress(encoded, bytes)?;
        if raw.len() != bytes {
            return Err(Error::Incompatible(self.key.clone()));
        }
        Ok(raw)
    }

    async fn load(&self, store: &Store) -> Result<Option<Vec<u8>>> {
        let encoded = self.fetch(store).await?;
        encoded.map(|bytes| self.decode(&bytes)).transpose()
    }
}

type ChunkKey = (Zone, usize, usize);

/// Single cells to copy from any number of chunks to an output.
#[derive(Debug)]
pub(crate) struct Points {
    // Cell of the chunk and index in the output. Both fit, because a chunk has 10⁶ cells
    // and an output at most 2²⁸.
    cells: Vec<(u32, u32)>,
    // Neighbours mostly share a chunk. Each run is a range of `cells` in the same one.
    runs: Vec<(ChunkKey, Range<usize>)>,
}

impl Points {
    pub fn with_capacity(count: usize) -> Self {
        Self {
            cells: Vec::with_capacity(count),
            runs: Vec::new(),
        }
    }

    pub fn push(&mut self, (zone, row, col): (Zone, usize, usize), index: usize) {
        let cell = row % SIDE * SIDE + col % SIDE;
        self.cells.push((cell as u32, index as u32));
        let end = self.cells.len();
        let key = (zone, row / SIDE, col / SIDE);
        match self.runs.last_mut() {
            Some((last, run)) if *last == key => run.end = end,
            _ => self.runs.push((key, end - 1..end)),
        }
    }

    /// Bring the runs into storage order, in which their chunks are requested.
    pub fn sort(&mut self) {
        self.runs
            .sort_unstable_by_key(|&((zone, row, col), _)| (zone.id(), row, col));
    }

    pub fn zones(&self) -> impl Iterator<Item = Zone> {
        self.runs.iter().map(|((zone, ..), _)| *zone)
    }

    // The runs of each chunk.
    fn chunks(&self) -> impl Iterator<Item = Range<usize>> {
        let mut end = 0;
        self.runs.chunk_by(|a, b| a.0 == b.0).map(move |runs| {
            end += runs.len();
            end - runs.len()..end
        })
    }

    /// The output index, chunk and cell of each point, in the order of the output.
    #[cfg(test)]
    pub fn list(&self) -> Vec<(u32, u8, usize, usize, u32)> {
        let mut list = Vec::new();
        for ((zone, row, col), run) in &self.runs {
            for &(cell, index) in &self.cells[run.clone()] {
                list.push((index, zone.id(), *row, *col, cell));
            }
        }
        list.sort_unstable();
        list
    }

    // A missing chunk has no bytes. The output starts as NaN.
    fn copy(
        &self,
        runs: Range<usize>,
        array: &ArrayPath,
        raw: &Option<Vec<u8>>,
        output: &mut [f32],
    ) {
        let Some(raw) = raw else { return };
        let width = array.data_type.width();
        for (_, run) in &self.runs[runs] {
            for &(cell, index) in &self.cells[run.clone()] {
                let start = cell as usize * width;
                output[index as usize] = array.data_type.decode(&raw[start..start + width]);
            }
        }
    }
}

// A mosaic visits sparse sets of cells. Keep the last checked chunks in their native
// representation for the next set, including missing ones.
pub(crate) struct PointReader<'a> {
    store: &'a Store,
    kept: Vec<(ChunkKey, Option<Vec<u8>>)>,
    /// How many decoded chunks to hold.
    pub limit: usize,
}

impl<'a> PointReader<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self {
            store,
            kept: Vec::new(),
            limit: 1,
        }
    }

    pub async fn gather(
        &mut self,
        points: &Points,
        arrays: &HashMap<Zone, ArrayPath>,
        output: &mut [f32],
    ) -> Result<()> {
        // Start with the kept chunks, and release those that these points do not need.
        let mut kept = mem::take(&mut self.kept);
        let mut missing = Vec::new();
        for runs in points.chunks() {
            let key = points.runs[runs.start].0;
            match kept.iter().position(|chunk| chunk.0 == key) {
                Some(n) => {
                    let chunk = kept.swap_remove(n);
                    points.copy(runs, &arrays[&key.0], &chunk.1, output);
                    self.kept.push(chunk);
                }
                None => missing.push(runs),
            }
        }
        drop(kept);
        let store = self.store;
        let mut requests = stream::iter(missing)
            .map(|runs| {
                let (zone, row, col) = points.runs[runs.start].0;
                let chunk = Chunk::new(&arrays[&zone], row, col);
                async move {
                    let encoded = chunk.fetch(store).await;
                    (runs, chunk, encoded)
                }
            })
            .buffered(IN_FLIGHT);
        while let Some((runs, chunk, encoded)) = requests.next().await {
            // Release the oldest chunk before decoding its replacement.
            if self.kept.len() == self.limit {
                self.kept.remove(0);
            }
            let raw = encoded?.map(|bytes| chunk.decode(&bytes)).transpose()?;
            let key = points.runs[runs.start].0;
            points.copy(runs, &arrays[&key.0], &raw, output);
            self.kept.push((key, raw));
        }
        Ok(())
    }
}

// Requests overlap but finish in row-major order, so the first damaged chunk
// decides the error. Decoding stays sequential and holds one chunk at a time.
pub(crate) async fn read(store: &Store, array: &ArrayPath, w: Window) -> Result<Vec<f32>> {
    let count = w.rows() * w.cols();
    if count > 1 << 28 {
        return Err(Error::TooLarge);
    }
    let mut result = vec![f32::NAN; count];
    let mut requests = stream::iter(chunks(array, w))
        .map(|chunk| async move {
            let encoded = chunk.fetch(store).await;
            (chunk, encoded)
        })
        .buffered(IN_FLIGHT);
    while let Some((chunk, encoded)) = requests.next().await {
        let Some(bytes) = encoded? else { continue };
        let raw = chunk.decode(&bytes)?;
        for (cells, bytes) in chunk.rows(w) {
            for (value, data) in result[cells]
                .iter_mut()
                .zip(raw[bytes].chunks_exact(chunk.cell_bytes))
            {
                *value = array.data_type.decode(data);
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

// Store every occupied chunk, even with its existing values. A forced
// overview rebuild must not depend on what an earlier build left behind.
pub(crate) async fn write(
    store: &Store,
    array: &ArrayPath,
    w: Window,
    values: &[f32],
) -> Result<()> {
    validate(array.data_type, w, values)?;
    edit(store, array, w, |chunk, mut raw| {
        chunk.replace(&mut raw, array.data_type, w, values);
        Ok(raw)
    })
    .await
}

// Only single-chunk patches can share a run. Validate the first patch
// before touching any of its chunks, even if it spans several. Skip chunks
// in which no patch changes a value.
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
        let mut changed = chunk.replace(&mut raw, data_type, w, values);
        // A caller-owned session must retain all earlier valid edits even
        // when a later patch fails. Flush that prefix before returning.
        result = following.iter().try_for_each(|patch| {
            validate(data_type, patch.window, patch.values)?;
            changed |= chunk.replace(&mut raw, data_type, patch.window, patch.values);
            Ok(())
        });
        Ok(raw.filter(|_| changed))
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
                if !data_type.differs(value, data) {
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
