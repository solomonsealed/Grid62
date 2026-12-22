//! Split windows along storage chunks and list the chunks a snapshot holds.

use std::sync::Arc;

use futures_util::TryStreamExt;
use grid62::{ChunkPart, Error, GridError, Level, Reduction, Window, World, Zone};
use icechunk::{
    Repository, RepositoryConfig, Store, format::ByteRange, new_in_memory_storage,
    repository::VersionInfo,
};
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn new_world() -> Result<World> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer("height", Level::M1, "m").await?;
    Ok(world)
}

// One cell somewhere inside the chunk at `[row, column]`.
fn cell(zone: Zone, [row, col]: [usize; 2]) -> Result<Window> {
    let side = Window::CHUNK_SIDE;
    let (row, col) = (row * side + 7, col * side + 7);
    Ok(Window::new(zone, Level::M1, row, col, 1, 1)?)
}

fn whole(zone: Zone, level: Level) -> Result<Window> {
    let [rows, cols] = zone.shape(level);
    Ok(Window::new(zone, level, 0, 0, rows, cols)?)
}

#[test]
fn a_two_by_two_window_takes_one_cell_from_each_of_four_chunks() -> Result<()> {
    let window = Window::new(Zone::new(10)?, Level::M1, 999, 999, 2, 2)?;
    let part = |chunk, rows, cols, offset| ChunkPart {
        chunk,
        rows,
        cols,
        offset,
    };
    assert_eq!(
        window.chunks().collect::<Vec<_>>(),
        [
            part([0, 0], 999..1000, 999..1000, [0, 0]),
            part([0, 1], 999..1000, 0..1, [0, 1]),
            part([1, 0], 0..1, 999..1000, [1, 0]),
            part([1, 1], 0..1, 0..1, [1, 1]),
        ]
    );
    Ok(())
}

#[test]
fn a_window_ending_on_a_boundary_does_not_visit_the_next_chunk() -> Result<()> {
    let chunks = |row, col, rows, cols| -> Result<Vec<_>> {
        let window = Window::new(Zone::new(10)?, Level::M1, row, col, rows, cols)?;
        Ok(window.chunks().map(|part| part.chunk).collect())
    };
    assert_eq!(chunks(998, 0, 2, 1)?, [[0, 0]]);
    assert_eq!(chunks(0, 998, 1, 2)?, [[0, 0]]);
    assert_eq!(chunks(0, 0, 1000, 1000)?, [[0, 0]]);
    assert_eq!(chunks(1000, 1000, 1, 1)?, [[1, 1]]);
    assert_eq!(chunks(998, 998, 3, 2)?, [[0, 0], [1, 0]]);
    assert_eq!(chunks(998, 998, 2, 3)?, [[0, 0], [0, 1]]);
    Ok(())
}

#[test]
fn parts_cover_every_cell_once_in_strips_caps_and_at_array_edges() -> Result<()> {
    let strip = Zone::new(10)?;
    let cap = Zone::new(61)?;
    let pole = Window::around([-180., 89.99, 180., 90.])?;
    assert_eq!(pole.zone(), cap);
    for (window, count) in [
        (Window::new(strip, Level::M1, 1_234, 2_990, 777, 2_021)?, 8),
        // The last chunk row of a 1 km strip holds 400 of its 1,000 rows.
        (Window::new(strip, Level::Km1, 17_990, 3, 410, 797)?, 2),
        (
            Window::new(cap, Level::M25, 158_999, 159_500, 1_001, 500)?,
            2,
        ),
        // The pole sits on a chunk corner, about 1.1 km from each edge.
        (pole, 16),
    ] {
        let mut visits = vec![0_u8; window.rows() * window.cols()];
        let mut previous = None;
        for part in window.chunks() {
            assert!(previous < Some(part.chunk), "row-major order");
            previous = Some(part.chunk);
            let [top, left] = part.offset;
            assert_eq!(
                [window.row() + top, window.col() + left],
                [
                    part.chunk[0] * Window::CHUNK_SIDE + part.rows.start,
                    part.chunk[1] * Window::CHUNK_SIDE + part.cols.start,
                ]
            );
            assert!(part.rows.end <= Window::CHUNK_SIDE && part.cols.end <= Window::CHUNK_SIDE);
            for row in 0..part.rows.len() {
                for col in 0..part.cols.len() {
                    visits[(top + row) * window.cols() + left + col] += 1;
                }
            }
        }
        assert!(visits.iter().all(|&n| n == 1), "{window:?}");
        assert_eq!(window.chunks().count(), count, "{window:?}");
    }
    Ok(())
}

#[test]
fn chunk_footprints_stop_at_the_array_edge() -> Result<()> {
    let strip = Zone::new(1)?;
    let last = Window::at_chunk(strip, Level::Km1, [18, 0])?;
    assert_eq!(last, Window::new(strip, Level::Km1, 18_000, 0, 400, 800)?);
    assert_eq!(
        last.transform(),
        [1000., 0., 100_000., 0., -1000., -8_600_000.]
    );
    let cap = Window::at_chunk(Zone::new(62)?, Level::M25, [159, 159])?;
    assert_eq!([cap.rows(), cap.cols()], [Window::CHUNK_SIDE; 2]);
    for chunk in [[19, 0], [0, 1], [usize::MAX, 0], [0, usize::MAX]] {
        assert!(matches!(
            Window::at_chunk(strip, Level::Km1, chunk),
            Err(GridError::InvalidWindow)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn parts_place_raw_chunks_where_the_reader_does() -> Result<()> {
    let world = new_world().await?;
    // Leave the southeast chunk absent.
    let window = Window::new(Zone::new(10)?, Level::M1, 1_997, 2_998, 5, 7)?;
    let values: Vec<f32> = (0..window.rows() * window.cols())
        .map(|i| {
            let absent = i / window.cols() >= 3 && i % window.cols() >= 2;
            if absent { f32::NAN } else { i as f32 }
        })
        .collect();
    let snapshot = world.write("height", window, &values).await?;

    let version = VersionInfo::SnapshotId(snapshot.clone());
    let session = world.repository().readonly_session(&version).await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    let mut output = vec![f32::NAN; values.len()];
    let mut absent = Vec::new();
    for part in window.chunks() {
        let [r, c] = part.chunk;
        let key = format!("10/height/1m/height/c/{r}/{c}");
        if !store.exists(&key).await? {
            absent.push(part.chunk);
            continue;
        }
        let encoded = store.get(&key, &ByteRange::ALL).await?;
        let raw = zstd::bulk::decompress(&encoded, 4_000_000)?;
        let [top, left] = part.offset;
        for (i, row) in part.rows.enumerate() {
            for (j, col) in part.cols.clone().enumerate() {
                let start = (row * Window::CHUNK_SIDE + col) * 4;
                let cell = raw[start..start + 4].try_into()?;
                output[(top + i) * window.cols() + left + j] = f32::from_le_bytes(cell);
            }
        }
    }
    assert_eq!(absent, [[2, 3]]);
    let read = world.read_at(&snapshot, "height", window).await?;
    assert!(
        output
            .iter()
            .zip(&read)
            .all(|(a, b)| a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()))
    );
    Ok(())
}

#[tokio::test]
async fn stored_chunks_report_presence_at_each_snapshot() -> Result<()> {
    let world = new_world().await?;
    let zone = Zone::new(10)?;
    // A shoreline at zero height is a measurement.
    let shore = world.write("height", cell(zone, [4, 2])?, &[0.]).await?;
    let inland = world.write("height", cell(zone, [4, 3])?, &[1.5]).await?;

    // Another Zarr writer can store a chunk that holds only fill values.
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    let fill = f32::NAN.to_le_bytes().repeat(1_000_000);
    store
        .set(
            "10/height/1m/height/c/5/2",
            zstd::bulk::compress(&fill, 5)?.into(),
        )
        .await?;
    let foreign = store
        .session()
        .write()
        .await
        .commit("Store a chunk of fill values")
        .execute()
        .await?;
    let missing = world
        .read_at(&foreign, "height", cell(zone, [5, 2])?)
        .await?;
    assert!(missing[0].is_nan());

    // Grid62 deletes a chunk with its last value.
    let cleared = world
        .write("height", cell(zone, [4, 2])?, &[f32::NAN])
        .await?;

    let all = whole(zone, Level::M1)?;
    for (snapshot, expected) in [
        (&shore, vec![[4, 2]]),
        (&inland, vec![[4, 2], [4, 3]]),
        (&foreign, vec![[4, 2], [4, 3], [5, 2]]),
        (&cleared, vec![[4, 3], [5, 2]]),
    ] {
        assert_eq!(
            world.stored_chunks_at(snapshot, "height", all).await?,
            expected
        );
    }
    Ok(())
}

#[tokio::test]
async fn stored_chunks_select_one_layer_zone_level_and_window() -> Result<()> {
    let world = new_world().await?;
    world.create_layer("cover", Level::M1, "1").await?;
    let zone = Zone::new(10)?;
    let next = Zone::new(11)?;
    // Write out of order. Results must follow the grid.
    for chunk in [[5, 3], [4, 3], [5, 2], [4, 2], [9, 0]] {
        world.write("height", cell(zone, chunk)?, &[1.]).await?;
    }
    world.write("height", cell(next, [4, 2])?, &[1.]).await?;
    let native = world.write("cover", cell(zone, [6, 6])?, &[1.]).await?;

    let list = async |layer, window| world.stored_chunks_at(&native, layer, window).await;
    let window = |row, col, rows, cols| Window::new(zone, Level::M1, row, col, rows, cols);
    // Both ends fall exactly on a chunk boundary.
    assert_eq!(
        list("height", window(4000, 2000, 1000, 1000)?).await?,
        [[4, 2]]
    );
    // One more row and column reach three more chunks.
    assert_eq!(
        list("height", window(4000, 2000, 1001, 1001)?).await?,
        [[4, 2], [4, 3], [5, 2], [5, 3]]
    );
    // The chunk is present although this corner of it was never written.
    assert_eq!(list("height", window(4999, 2999, 1, 1)?).await?, [[4, 2]]);
    assert!(list("height", window(0, 0, 4000, 9000)?).await?.is_empty());
    assert_eq!(list("height", whole(next, Level::M1)?).await?, [[4, 2]]);
    assert_eq!(list("cover", whole(zone, Level::M1)?).await?, [[6, 6]]);
    assert!(matches!(
        list("slope", whole(zone, Level::M1)?).await,
        Err(Error::NoLayer(name)) if name == "slope"
    ));

    // Overviews exist only after a build and use their own chunk grid.
    let coarse = whole(zone, Level::M5)?;
    assert!(matches!(
        list("height", coarse).await,
        Err(Error::NoLevel(_, Level::M5))
    ));
    let block = Window::new(zone, Level::M1, 9_000, 0, 5, 5)?;
    world.write("height", block, &[1.; 25]).await?;
    let built = world.rebuild_overviews("height", Reduction::Mean).await?;
    // One native cell is too few for a 5 m cell. Only the full block remains.
    assert_eq!(
        world.stored_chunks_at(&built, "height", coarse).await?,
        [[1, 0]]
    );
    Ok(())
}

#[tokio::test]
async fn stored_chunks_need_no_chunk_objects() -> Result<()> {
    let storage = new_in_memory_storage().await?;
    // Payloads this small would otherwise live inside the manifest.
    let config = RepositoryConfig {
        inline_chunk_threshold_bytes: Some(0),
        ..Default::default()
    };
    let repo = Repository::create(
        Some(config),
        storage.clone(),
        Default::default(),
        None,
        true,
    )
    .await?;
    let world = World::create(repo).await?;
    world.create_layer("height", Level::M1, "m").await?;
    let window = Window::new(Zone::new(10)?, Level::M1, 999, 999, 2, 2)?;
    let id = world.write("height", window, &[1., 2., 3., 4.]).await?;

    let settings = storage.default_settings().await?;
    let objects: Vec<_> = storage
        .list_objects(&settings, "chunks/")
        .await?
        .try_collect()
        .await?;
    assert_eq!(objects.len(), 4);
    let batch = objects.into_iter().map(|o| (o.id, o.size_bytes)).collect();
    storage.delete_batch(&settings, "chunks/", batch).await?;

    // A new handle has nothing cached.
    let repo = Repository::open(None, storage, Default::default()).await?;
    let world = World::open(repo).await?;
    assert!(world.read_at(&id, "height", window).await.is_err());
    assert_eq!(
        world.stored_chunks_at(&id, "height", window).await?,
        [[0, 0], [0, 1], [1, 0], [1, 1]]
    );
    Ok(())
}
