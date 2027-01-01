//! Copy only the rows intersecting each chunk. Both buffers run north to south.

use std::{
    collections::{BTreeMap, HashMap, VecDeque, hash_map::Entry},
    mem,
    ops::{Deref, Range},
};

use futures_util::{StreamExt, stream};
use icechunk::{
    Store,
    format::{ByteRange, ChunkIndices, Path, manifest::ChunkPayload},
    session::SessionError,
    store::{KeyNotFoundError, StoreErrorKind},
};
use tokio::task::{spawn_blocking, yield_now};

use crate::{
    DataType, Error, Patch, Reduction, Result, Window, Zone,
    index::{Coordinates, node_path},
    metadata::{self, ArrayPath},
    task::{Task, cancelled, run},
};

pub(crate) const SIDE: usize = Window::CHUNK_SIDE;
const CELLS: usize = SIDE * SIDE;
// Requests waiting on storage for one read or edit. Each holds compressed bytes only.
const IN_FLIGHT: usize = 16;
// Changed chunks that one edit compresses and uploads at the same time.
const SAVES: usize = 8;

struct Chunk {
    array: ArrayPath,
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
            array: array.clone(),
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

    // Copy the cells of a window that lie in this chunk.
    fn copy(&self, raw: &[u8], w: Window, output: &mut [f32]) {
        for (cells, bytes) in self.rows(w) {
            for (value, data) in output[cells]
                .iter_mut()
                .zip(raw[bytes].chunks_exact(self.cell_bytes))
            {
                *value = self.array.data_type.decode(data);
            }
        }
    }

    // Report whether any stored value changed.
    fn replace(&self, raw: &mut Option<Vec<u8>>, w: Window, values: &[f32]) -> bool {
        let data_type = self.array.data_type;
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
        chunk.copy(&chunk.decode(&bytes)?, w, &mut result);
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

/// Windows of whole chunks, grouped by the chunk of the next level that they belong to.
pub(crate) type Groups = BTreeMap<(usize, usize), Vec<Window>>;

// The chunks to load for each output chunk: itself, if its cells are kept, and then its
// inputs. The last input is marked. This is a function because the compiler cannot prove
// that callers may spawn a future with these closures in it.
fn inputs(
    [fine, coarse]: [&ArrayPath; 2],
    groups: Groups,
    keep: bool,
) -> impl Iterator<Item = (Chunk, Option<(Window, bool)>)> {
    groups.into_iter().flat_map(move |((r, c), windows)| {
        let output = keep.then(|| (Chunk::new(coarse, r, c), None));
        let last = windows.len() - 1;
        let inputs = windows.into_iter().enumerate().map(move |(i, w)| {
            let chunk = Chunk::new(fine, w.row() / SIDE, w.col() / SIDE);
            (chunk, Some((w, i == last)))
        });
        output.into_iter().chain(inputs)
    })
}

/// Reduce whole chunks to those of the next level. Returns the output chunks that the level
/// after it needs: those with a value and, if `keep` is set, those that have lost their
/// last one.
///
/// With `keep`, a stored output chunk keeps its cells outside of these inputs. Otherwise
/// it is not even read, so a rebuild cannot depend on what an earlier one left behind.
/// Every occupied chunk is saved, even with its existing values.
pub(crate) async fn reduce(
    store: &Store,
    levels: [&ArrayPath; 2],
    groups: Groups,
    reduction: Reduction,
    keep: bool,
) -> Result<Coordinates> {
    let mut next = Coordinates::new();
    let mut output = None;
    edit(store, inputs(levels, groups, keep), |chunk, input, raw| {
        let Some((w, last)) = input else {
            output = raw;
            return Ok(None);
        };
        let mut values = vec![f32::NAN; w.rows() * w.cols()];
        if let Some(raw) = raw {
            chunk.copy(&raw, w, &mut values);
        }
        // Both factors divide SIDE, so each input owns a disjoint rectangle of the output.
        let (part, block) = w.overview(&values, reduction)?;
        let (r, c) = (part.row() / SIDE, part.col() / SIDE);
        let chunk = Chunk::new(levels[1], r, c);
        chunk.replace(&mut output, part, &block);
        if !last {
            return Ok(None);
        }
        if keep || output.is_some() {
            next.insert((r, c));
        }
        Ok(output.take().map(|raw| (chunk, raw)))
    })
    .await?;
    Ok(next)
}

// Patches of different chunks do not affect each other. So load and save each chunk
// once, with all of its patches in their order. Skip chunks in which no patch changes
// a value.
pub(crate) async fn write_patches(store: &Store, patches: &[Patch<'_>]) -> Result<()> {
    let mut steps: Vec<(Chunk, Vec<usize>)> = Vec::new();
    let checked = async {
        let mut arrays = HashMap::new();
        let mut places = HashMap::new();
        for (n, patch) in patches.iter().enumerate() {
            let w = patch.window;
            let id = (patch.layer, w.zone(), w.level());
            if let Entry::Vacant(entry) = arrays.entry(id) {
                entry.insert(metadata::array_path(store, patch.layer, w).await?);
            }
            // The whole patch must be valid before the first of its chunks can be staged.
            let array: &ArrayPath = &arrays[&id];
            validate(array.data_type, w, patch.values)?;
            for part in w.chunks() {
                let [r, c] = part.chunk;
                let step = *places.entry((id, r, c)).or_insert_with(|| {
                    steps.push((Chunk::new(array, r, c), Vec::new()));
                    steps.len() - 1
                });
                steps[step].1.push(n);
            }
        }
        Ok(())
    };
    let checked = checked.await;
    // A caller-owned session must retain all earlier valid edits even when a
    // later patch fails.
    let staged = edit(store, steps, |chunk, numbers, mut raw| {
        let mut changed = false;
        for n in numbers {
            changed |= chunk.replace(&mut raw, patches[n].window, patches[n].values);
        }
        Ok(raw.filter(|_| changed).map(|raw| (chunk, raw)))
    });
    staged.await.and(checked)
}

/// The cells of a window that lie in one chunk.
pub(crate) struct Tile<'a> {
    chunk: &'a Chunk,
    pub window: Window,
    raw: Option<Vec<u8>>,
    changed: bool,
}

impl Tile<'_> {
    /// Sample in row-major order directly into native bytes. A missing chunk needs
    /// no allocation until the first non-fill sample.
    pub fn fill(&mut self, mut source: impl FnMut(usize) -> Result<Option<f32>>) -> Result<()> {
        let data_type = self.chunk.array.data_type;
        let width = self.chunk.cell_bytes;
        for (cells, bytes) in self.chunk.rows(self.window) {
            for (i, offset) in cells.zip(bytes.step_by(width)) {
                let Some(value) = source(i)? else { continue };
                if self.raw.is_none() && value.is_nan() {
                    continue;
                }
                let buffer = self.raw.get_or_insert_with(|| empty_chunk(data_type));
                let data = &mut buffer[offset..offset + width];
                if !data_type.differs(value, data) {
                    continue;
                }
                data_type.validate(&[value])?;
                data_type.encode(value, data);
                self.changed = true;
            }
        }
        Ok(())
    }
}

/// Call `sample` for each tile of a window, one after the other.
pub(crate) async fn sample(
    store: &Store,
    array: &ArrayPath,
    w: Window,
    mut sample: impl FnMut(&mut Tile<'_>) -> Result<()>,
) -> Result<()> {
    let steps = chunks(array, w).map(|chunk| (chunk, ()));
    edit(store, steps, |chunk, (), raw| {
        let mut tile = Tile {
            chunk: &chunk,
            window: w.within([chunk.row / SIDE, chunk.col / SIDE]),
            raw,
            changed: false,
        };
        sample(&mut tile)?;
        let raw = tile.raw.filter(|_| tile.changed);
        Ok(raw.map(|raw| (chunk, raw)))
    })
    .await
}

// Take one chunk after the other, while the next ones are on their way from storage and
// changed ones on their way to it.
//
// The callback owns the loaded buffer. It returns a chunk to save, or None. That can be
// another chunk than the loaded one, but no later step may load it. The first chunk with a
// problem decides the error, and the session gets those in front of it, as if nothing
// overlapped.
async fn edit<T>(
    store: &Store,
    steps: impl IntoIterator<Item = (Chunk, T)>,
    mut apply: impl FnMut(Chunk, T, Option<Vec<u8>>) -> Result<Option<(Chunk, Vec<u8>)>>,
) -> Result<()> {
    let mut requests = stream::iter(steps)
        .map(|(chunk, step)| async move {
            let encoded = chunk.fetch(store).await;
            (chunk, step, encoded)
        })
        .buffered(IN_FLIGHT);
    let mut saves = Saves::new(store);
    let mut result = Ok(());
    while let Some((chunk, step, encoded)) = requests.next().await {
        let edited = encoded.and_then(|encoded| {
            let raw = encoded.map(|bytes| chunk.decode(&bytes)).transpose()?;
            apply(chunk, step, raw)
        });
        match edited {
            Ok(Some((chunk, raw))) => saves.add(&chunk, raw).await?,
            Ok(None) => {}
            Err(e) => {
                result = Err(e);
                break;
            }
        }
        // Requests and uploads get no other chance to go on if the runtime has one
        // thread and the callback is slow.
        yield_now().await;
    }
    drop(requests);
    saves.finish().await.and(result)
}

/// Changed chunks on their way to storage.
///
/// Tasks compress and upload them while the caller prepares the next ones. They end if
/// this is dropped, like the requests of a read. The session gets the chunks from the
/// caller itself, because a task could still change it after the caller has given up and
/// discarded all changes.
struct Saves<'a> {
    store: &'a Store,
    // In the order of the calls. A chunk to delete has nothing to upload.
    uploads: VecDeque<(Path, ChunkIndices, Option<Task<ChunkPayload>>)>,
    ended: Vec<(Path, ChunkIndices, Option<ChunkPayload>)>,
}

impl<'a> Saves<'a> {
    fn new(store: &'a Store) -> Self {
        Self {
            store,
            uploads: VecDeque::new(),
            ended: Vec::new(),
        }
    }

    // Take all bytes of a chunk. All-fill buffers are removed from storage.
    async fn add(&mut self, chunk: &Chunk, raw: Vec<u8>) -> Result<()> {
        if self.uploads.len() == SAVES {
            self.next().await?;
        }
        let array = node_path(&chunk.array)?;
        let place = ChunkIndices(vec![(chunk.row / SIDE) as u32, (chunk.col / SIDE) as u32]);
        let mut cells = raw.chunks_exact(chunk.cell_bytes);
        let upload = if cells.all(|data| chunk.array.data_type.decode(data).is_nan()) {
            // A missing chunk acquires a buffer only after a non-fill write.
            // If a later patch clears it, retain the deletion in the history.
            count!(deletes);
            None
        } else {
            count!(encodes);
            let session = self.store.session();
            let upload = session.read().await.get_chunk_writer(&array, &place);
            let upload = upload.map_err(as_store)?;
            let encoded = spawn_blocking(move || encode(&raw));
            Some(Task::new(async move {
                let encoded = encoded.await.map_err(cancelled)??;
                upload(encoded.into()).await.map_err(as_store)
            }))
        };
        self.uploads.push_back((array, place, upload));
        Ok(())
    }

    // Wait for the oldest upload.
    async fn next(&mut self) -> Result<()> {
        let Some((array, place, upload)) = self.uploads.pop_front() else {
            return Ok(());
        };
        let payload = match upload {
            Some(upload) => upload.end().await.map(Some),
            None => Ok(None),
        };
        match payload {
            Ok(payload) => self.ended.push((array, place, payload)),
            Err(e) => {
                self.stage().await?;
                return Err(e);
            }
        }
        Ok(())
    }

    // A session waits until none of its chunks is being read before it takes one. So
    // hand over all of them at the end, and not each one after its upload.
    async fn stage(&mut self) -> Result<()> {
        let session = self.store.session();
        for (array, place, payload) in self.ended.drain(..) {
            let mut session = session.write().await;
            let staged = session.set_chunk_ref(array, place, payload).await;
            staged.map_err(as_store)?;
        }
        Ok(())
    }

    async fn finish(&mut self) -> Result<()> {
        while !self.uploads.is_empty() {
            self.next().await?;
        }
        self.stage().await
    }
}

fn encode(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut codec = zstd::bulk::Compressor::new(5)?;
    codec.include_checksum(true)?;
    let mut encoded = codec.compress(raw)?;
    // The codec makes room for cells that it cannot compress.
    encoded.shrink_to_fit();
    Ok(encoded)
}

// Report an error of the session like Icechunk's store, which wraps it.
fn as_store(e: SessionError) -> Error {
    Error::Store(e.inject())
}
