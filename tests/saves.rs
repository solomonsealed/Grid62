//! Several writers save to one repository at the same time.

use std::{
    collections::{BTreeSet, HashSet},
    env, fs,
    path::{Path, PathBuf},
    pin::pin,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use futures_util::{StreamExt, TryStreamExt, future::join_all, stream};
use grid62::{
    DataType, Error,
    Level::{Km1, M100, M500},
    OverviewStatus, Patch,
    Reduction::Mean,
    SnapshotId, Window, World, Zone,
};
use icechunk::{
    Repository, Storage, Store,
    format::{self, format_constants::SpecVersionBin},
    new_in_memory_storage, new_local_filesystem_storage,
    repository::VersionInfo,
    storage::latency::LatencyStorage,
};
use tokio::{runtime::Builder, sync::RwLock};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Backend = Arc<dyn Storage + Send + Sync>;

const LAYER: &str = "height";
// A session opens after two requests at this delay. Whole saves by a fast
// writer fit before the next one.
const SLOW: u64 = 1000;

async fn create(storage: Backend) -> Result<World> {
    let repo = Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer(LAYER, M100, "m").await?;
    Ok(world)
}

// Every writer has its own handle, as in separate programs. Requests take time,
// so writers that start together read the same version.
async fn open(storage: &Backend, delay: u64) -> Result<Arc<World>> {
    let slow = Arc::new(LatencyStorage::new(storage.clone(), delay, delay));
    let repo = Repository::open(slow).execute().await?;
    Ok(Arc::new(World::open(repo).await?))
}

fn cell(row: usize, col: usize) -> Window {
    Window::new(Zone::new(10).unwrap(), M100, row, col, 1, 1).unwrap()
}

async fn history(world: &World) -> Result<HashSet<SnapshotId>> {
    let main = VersionInfo::BranchTipRef("main".into());
    let history = world.repository().ancestry(&main).await?;
    Ok(history.map_ok(|s| s.id).try_collect().await?)
}

async fn session(world: &World) -> Result<Store> {
    let session = world.repository().writable_session("main").await?;
    Ok(Store::from_session(Arc::new(RwLock::new(session))).await)
}

async fn stage(store: &Store, window: Window, value: f32) -> Result<()> {
    let values = &[value];
    let patch = Patch {
        layer: LAYER,
        window,
        values,
    };
    Ok(World::stage(store, &[patch]).await?)
}

#[tokio::test(start_paused = true)]
async fn simultaneous_updates_keep_every_change() -> Result<()> {
    let storage = new_in_memory_storage().await?;
    let world = create(storage.clone()).await?;
    // Six writers share a chunk. Two more have one of their own.
    let cells: Vec<_> = (0..6)
        .map(|i| cell(0, i))
        .chain([cell(0, 1000), cell(1000, 0)])
        .collect();
    let mut runs = Vec::new();
    for &window in &cells {
        let world = open(&storage, 10).await?;
        runs.push(tokio::spawn(async move {
            let mut saved = Vec::new();
            for value in 1..=3 {
                saved.push(world.write(LAYER, window, &[value as f32]).await.unwrap());
            }
            saved
        }));
    }
    let mut saved = HashSet::new();
    for run in runs {
        saved.extend(run.await?);
    }
    assert_eq!(saved.len(), 24);
    assert!(saved.is_subset(&history(&world).await?));
    for window in cells {
        assert_eq!(world.read(LAYER, window).await?, [3.]);
    }
    Ok(())
}

#[tokio::test]
async fn a_committed_session_keeps_other_chunks_and_refuses_the_same_one() -> Result<()> {
    let world = create(new_in_memory_storage().await?).await?;
    let [apart, same] = [session(&world).await?, session(&world).await?];
    stage(&apart, cell(0, 1000), 1.).await?;
    stage(&same, cell(0, 1), 2.).await?;
    let newer = world.write(LAYER, cell(0, 0), &[42.]).await?;

    let merged = world.commit(&apart, "Another chunk").await?;
    let info = world.repository().lookup_snapshot(&merged).await?;
    assert_eq!(info.parent_id, Some(newer));
    assert_eq!(info.message, "Another chunk");

    let error = world.commit(&same, "The same chunk").await.unwrap_err();
    assert!(error.is_conflict());
    assert!(!Error::NotEmpty.is_conflict());
    assert_eq!(world.latest().await?, merged);
    let row = Window::new(Zone::new(10)?, M100, 0, 0, 1, 1001)?;
    let row = world.read(LAYER, row).await?;
    assert_eq!([row[0], row[1000]], [42., 1.]);
    assert!(row[1].is_nan());

    let idle = session(&world).await?;
    assert_eq!(world.commit(&idle, "Nothing").await?, merged);
    Ok(())
}

// An application record must never appear without its raster, or the other way
// round. Another writer saves in the middle of the commit.
#[tokio::test(start_paused = true)]
async fn a_raster_and_its_record_are_saved_together_or_not_at_all() -> Result<()> {
    let record = |n| format!(r#"{{"zarr_format":3,"node_type":"group","attributes":{{"n":{n}}}}}"#);
    let (first, survey, other) = ("first/zarr.json", "survey/zarr.json", "other/zarr.json");
    for spec in [SpecVersionBin::V1, SpecVersionBin::V2] {
        // The other writer changes other data, the same chunk or the same record.
        for (col, key, kept) in [
            (1000, other, true),
            (1, other, false),
            (1000, survey, false),
        ] {
            let storage = new_in_memory_storage().await?;
            let repo = Repository::create(storage.clone()).spec_version(spec);
            let world = World::create(repo.execute().await?).await?;
            world.create_layer(LAYER, M100, "m").await?;

            let slow = open(&storage, SLOW).await?;
            let mine = session(&slow).await?;
            stage(&mine, cell(0, 0), 1.).await?;
            mine.set(first, record(1).into()).await?;
            mine.set(survey, record(1).into()).await?;
            let theirs = session(&world).await?;
            stage(&theirs, cell(0, col), 2.).await?;
            theirs.set(key, record(2).into()).await?;
            let save = async {
                tokio::time::sleep(Duration::from_millis(SLOW / 2)).await;
                world.commit(&theirs, "Theirs").await
            };
            let (mine, theirs) = tokio::join!(slow.commit(&mine, "Mine"), save);
            let theirs = theirs?;

            let latest = session(&world).await?;
            assert_eq!(World::read_in(&latest, LAYER, cell(0, col)).await?, [2.]);
            let seen = latest.get(key, &format::ByteRange::ALL).await?;
            assert_eq!(seen, record(2));
            let value = World::read_in(&latest, LAYER, cell(0, 0)).await?[0];
            if kept {
                let mine = mine?;
                let info = world.repository().lookup_snapshot(&mine).await?;
                assert_eq!(info.parent_id, Some(theirs));
                assert_eq!(value, 1.);
                let seen = latest.get(survey, &format::ByteRange::ALL).await?;
                assert_eq!(seen, record(1));
            } else {
                assert!(mine.unwrap_err().is_conflict());
                assert_eq!(world.latest().await?, theirs);
                assert!(value.is_nan());
            }
            assert_eq!(latest.exists(first).await?, kept);
        }
    }
    Ok(())
}

// An application can prepare data on a branch of its own and tag the result.
#[tokio::test]
async fn a_branch_is_saved_and_tagged_without_moving_main() -> Result<()> {
    for spec in [SpecVersionBin::V1, SpecVersionBin::V2] {
        let storage = new_in_memory_storage().await?;
        let repo = Repository::create(storage.clone()).spec_version(spec);
        let world = World::create(repo.execute().await?).await?;
        world.create_layer(LAYER, M100, "m").await?;
        world.create_layer("snow", M100, "m").await?;
        let main = world.latest().await?;
        let repo = world.repository();
        repo.create_branch("draft", &main).await?;
        let draft = async || -> Result<Store> {
            let session = repo.writable_session("draft").await?;
            Ok(Store::from_session(Arc::new(RwLock::new(session))).await)
        };

        // Both sessions start from the same version, so the second one merges.
        let (survey, other, dropped) = (draft().await?, draft().await?, draft().await?);
        let window = cell(0, 0);
        let patches = [(LAYER, &[1.]), ("snow", &[2.])].map(|(layer, values)| Patch {
            layer,
            window,
            values,
        });
        World::stage(&survey, &patches).await?;
        let record = r#"{"zarr_format":3,"node_type":"group","attributes":{"n":1}}"#;
        survey.set("survey/zarr.json", record.into()).await?;
        stage(&other, cell(0, 1000), 3.).await?;
        World::stage(&dropped, &patches).await?;
        dropped.session().write().await.discard_changes()?;
        let empty = world.commit(&dropped, "Nothing").await?;
        assert_eq!(empty, main);
        world.commit(&other, "Other").await?;
        let saved = world.commit(&survey, "Survey").await?;
        repo.create_tag("survey-1", &saved).await?;

        // Another program finds everything under the tag and nothing on `main`.
        let reopened = open(&storage, 0).await?;
        let tag = VersionInfo::TagRef("survey-1".into());
        let session = reopened.repository().readonly_session(&tag).await?;
        assert_eq!(*session.snapshot_id(), saved);
        let store = Store::from_session(Arc::new(RwLock::new(session))).await;
        let seen = store
            .get("survey/zarr.json", &format::ByteRange::ALL)
            .await?;
        assert_eq!(seen, record);
        for (layer, window, value) in [
            (LAYER, window, 1.),
            ("snow", window, 2.),
            (LAYER, cell(0, 1000), 3.),
        ] {
            assert_eq!(World::read_in(&store, layer, window).await?, [value]);
            assert_eq!(reopened.read_at(&saved, layer, window).await?, [value]);
            assert!(reopened.read(layer, window).await?[0].is_nan());
        }
        assert_eq!(reopened.latest().await?, main);
    }
    Ok(())
}

// Icechunk alone would save both and hide one of them.
#[tokio::test]
async fn a_session_that_moved_or_replaced_a_group_is_not_merged() -> Result<()> {
    let group = |n| format!(r#"{{"zarr_format":3,"node_type":"group","attributes":{{"n":{n}}}}}"#);
    for moved in [true, false] {
        let world = create(new_in_memory_storage().await?).await?;
        let first = session(&world).await?;
        first.set("old/zarr.json", group(1).into()).await?;
        world.commit(&first, "First").await?;

        let (path, store) = if moved {
            let mut mover = world.repository().rearrange_session("main").await?;
            let [from, to] = ["/old", "/new"].map(|p| format::Path::try_from(p).unwrap());
            mover.move_node(from, to).await?;
            let store = Store::from_session(Arc::new(RwLock::new(mover))).await;
            ("new", store)
        } else {
            let store = session(&world).await?;
            store.delete_dir("old").await?;
            store.set("old/zarr.json", group(2).into()).await?;
            ("old", store)
        };
        let key = format!("{path}/zarr.json");
        let other = session(&world).await?;
        other.delete_dir(path).await?;
        other.set(&key, group(3).into()).await?;
        let newer = world.commit(&other, "Other").await?;

        let error = world.commit(&store, "Too late").await.unwrap_err();
        assert!(error.is_conflict());
        assert_eq!(world.latest().await?, newer);
        let latest = session(&world).await?;
        let seen = latest.get(&key, &format::ByteRange::ALL).await?;
        assert_eq!(seen, group(3));
    }
    Ok(())
}

#[tokio::test]
async fn a_session_cannot_bring_back_edits_removed_by_a_reset() -> Result<()> {
    for spec in [SpecVersionBin::V1, SpecVersionBin::V2] {
        let storage = new_in_memory_storage().await?;
        let repo = Repository::create(storage)
            .spec_version(spec)
            .execute()
            .await?;
        let world = World::create(repo).await?;
        world.create_layer(LAYER, M100, "m").await?;
        let before = world.latest().await?;
        let undone = world.write(LAYER, cell(0, 0), &[1.]).await?;
        let store = session(&world).await?;
        stage(&store, cell(0, 1), 2.).await?;
        world
            .repository()
            .reset_branch("main", &before, Some(&undone))
            .await?;
        // The staged chunk holds both cells, and no commit in the new history
        // touches it.
        world.write(LAYER, cell(0, 1000), &[3.]).await?;
        // The second try must not succeed either.
        for _ in 0..2 {
            let error = world.commit(&store, "Too late").await.unwrap_err();
            assert!(error.is_conflict());
            assert!(world.read(LAYER, cell(0, 0)).await?[0].is_nan());
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_import_keeps_other_chunks_and_refuses_the_same_one() -> Result<()> {
    let storage = new_in_memory_storage().await?;
    let world = create(storage.clone()).await?;
    let bounds = [-123.01, 47.6, -122.99, 47.61];
    let zone = Zone::new(10)?;
    let inside = Window::at_point(-123., 47.605, M100)?;
    let outside = Window::new(zone, M100, inside.row() + 1000, inside.col(), 1, 1)?;
    for (window, kept) in [(outside, true), (inside, false)] {
        let [importer, editor] = [open(&storage, SLOW).await?, open(&storage, 1).await?];
        let before = world.latest().await?;
        let import = importer.write_from(LAYER, bounds, M100, |_, _| Some(7.));
        // Save in the middle of the import, after it opened its session.
        let edit = async {
            tokio::time::sleep(Duration::from_millis(SLOW * 5 / 2)).await;
            editor.write(LAYER, window, &[1.]).await
        };
        let (import, edit) = tokio::join!(import, edit);
        let edit = edit?;
        let info = world.repository().lookup_snapshot(&edit).await?;
        assert_eq!(info.parent_id, Some(before));
        assert_eq!(world.read(LAYER, window).await?, [1.]);
        if kept {
            assert_eq!(world.latest().await?, import?);
            assert_eq!(world.read(LAYER, inside).await?, [7.]);
            world.write(LAYER, inside, &[0.]).await?;
        } else {
            assert!(import.unwrap_err().is_conflict());
            assert_eq!(world.latest().await?, edit);
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn only_one_of_two_writers_creates_a_layer() -> Result<()> {
    let storage = new_in_memory_storage().await?;
    let world = create(storage.clone()).await?;
    let writers = [
        open(&storage, 10).await?,
        open(&storage, 10).await?,
        open(&storage, 10).await?,
    ];
    let names = ["cover", "cover", "slope"];
    let runs = writers
        .iter()
        .zip(names)
        .map(|(world, name)| world.create_layer(name, M100, "1"));
    let results = join_all(runs).await;
    assert!(results[2].is_ok());
    assert!(results[0].is_ok() != results[1].is_ok());
    let refused = results.into_iter().find_map(|r| r.err());
    assert!(matches!(refused, Some(Error::AlreadyExists(name)) if name == "cover"));
    world.layer_info_at(&world.latest().await?, "slope").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_refresh_covers_edits_saved_during_the_previous_one() -> Result<()> {
    let storage = new_in_memory_storage().await?;
    let world = create(storage.clone()).await?;
    let block = |col| Window::new(Zone::new(10).unwrap(), M100, 0, col, 10, 10);
    world.write(LAYER, block(0)?, &[1.; 100]).await?;
    world.write(LAYER, block(5000)?, &[2.; 100]).await?;
    world.refresh_overviews(LAYER, Mean).await?;
    let source = world.write(LAYER, block(0)?, &[3.; 100]).await?;

    let [builder, editor] = [open(&storage, SLOW).await?, open(&storage, 1).await?];
    let edit = async {
        tokio::time::sleep(Duration::from_millis(SLOW * 5 / 2)).await;
        editor.write(LAYER, block(5000)?, &[4.; 100]).await
    };
    let (built, edited) = tokio::join!(builder.refresh_overviews(LAYER, Mean), edit);
    let (built, edited) = (built?, edited?);
    let info = world.repository().lookup_snapshot(&built).await?;
    assert_eq!(info.parent_id, Some(edited));

    let coarse = Window::new(Zone::new(10)?, Km1, 0, 0, 1, 501)?;
    let view = world.read_overview_at(&built, LAYER, coarse).await?;
    assert_eq!(view.source, source);
    assert_eq!([view.values[0], view.values[500]], [3., 2.]);
    let status = world.at(&built).await?.overview_status(LAYER).await?;
    assert_eq!(status, OverviewStatus::Stale);

    // The missed edit is found, and the chunk without edits is not rewritten.
    let refreshed = world.refresh_overviews(LAYER, Mean).await?;
    let view = world.read_overview_at(&refreshed, LAYER, coarse).await?;
    assert_eq!(view.source, built);
    assert_eq!([view.values[0], view.values[500]], [3., 4.]);
    let diff = world
        .repository()
        .diff(
            &VersionInfo::SnapshotId(built),
            &VersionInfo::SnapshotId(refreshed.clone()),
        )
        .await?;
    let middle = format::Path::try_from(format!("/10/{LAYER}/{M500}/{LAYER}").as_str())?;
    assert_eq!(
        diff.updated_chunks[&middle],
        BTreeSet::from([format::ChunkIndices(vec![0, 1])])
    );
    assert_eq!(world.refresh_overviews(LAYER, Mean).await?, refreshed);
    Ok(())
}

// A task that runs several saves can stop polling them while it waits for
// another one, for example in a loop over `buffer_unordered`.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_save_does_not_block_others_in_a_local_folder() -> Result<()> {
    let folder = env::temp_dir().join(format!("grid62-paused-{}", std::process::id()));
    let world = create(local(&folder).await?).await?;
    let world = &world;
    let mut saves = stream::iter(0..8)
        .map(|i| async move { world.write(LAYER, cell(i * 1000, 0), &[1.]).await })
        .buffer_unordered(4);
    let mut done = 0;
    while let Some(id) = saves.next().await {
        id?;
        done += 1;
        let record = world.write(LAYER, cell(0, 1000 + done), &[1.]);
        tokio::time::timeout(Duration::from_secs(60), record).await??;
    }
    drop(saves);
    assert_eq!(done, 8);
    fs::remove_dir_all(folder)?;
    Ok(())
}

// Chunks are saved at the same time. An error must not depend on which one is faster, and
// a caller's session must hold nothing behind the chunk that failed.
#[tokio::test]
async fn the_first_chunk_that_fails_decides_the_error_and_ends_the_edit() -> Result<()> {
    let folder = env::temp_dir().join(format!("grid62-upload-{}", std::process::id()));
    let world = create(local(&folder).await?).await?;
    world
        .create_layer_with_type("cover", M100, "1", DataType::UInt8)
        .await?;
    let before = world.latest().await?;
    // Icechunk keeps chunks of up to 512 bytes in its index. Others cannot be saved now.
    fs::write(folder.join("chunks"), "")?;

    let session = session(&world).await?;
    let noise = |i: usize| (i.wrapping_mul(2_654_435_761) >> 16 & 127) as f32;
    let rough: Vec<_> = (0..1000).map(noise).collect();
    let patch = |chunk: usize, values| Patch {
        layer: LAYER,
        window: Window::new(cell(0, 0).zone(), M100, chunk * 1000, 0, 1, 1000).unwrap(),
        values,
    };
    let flat = [1.; 1000];
    let short = Patch {
        values: &[1.],
        ..patch(4, &flat)
    };
    let edits = [
        patch(0, &flat),
        patch(1, &rough),
        patch(2, &flat),
        patch(3, &rough),
        short,
    ];
    let error = World::stage(&session, &edits).await.unwrap_err();
    assert!(matches!(error, Error::Store(_)), "{error}");
    for (chunk, kept) in [true, false, false, false].into_iter().enumerate() {
        let value = World::read_in(&session, LAYER, cell(chunk * 1000, 0)).await?[0];
        assert_eq!(value == 1., kept, "chunk {chunk}");
    }

    // The classes west of 123°W cannot be saved, those east of it are invalid.
    let import = world.write_from("cover", [-123.2, 47., -122.8, 47.2], M100, |lon, lat| {
        let place = ((lon + 200.) * 1e6) as usize ^ ((lat * 1e6) as usize) << 5;
        Some(if lon < -123. { noise(place) } else { 0.5 })
    });
    let error = import.await.unwrap_err();
    assert!(matches!(error, Error::Store(_)), "{error}");
    assert_eq!(world.latest().await?, before);
    fs::remove_dir_all(folder)?;
    Ok(())
}

#[tokio::test]
async fn a_save_dropped_while_it_waits_saves_nothing() -> Result<()> {
    let folder = env::temp_dir().join(format!("grid62-dropped-{}", std::process::id()));
    let world = create(local(&folder).await?).await?;
    // Another program saves for a while.
    let other = fs::File::open(folder.join("grid62.lock"))?;
    other.lock()?;
    let save = world.write(LAYER, cell(0, 0), &[1.]);
    let save = tokio::time::timeout(Duration::from_millis(300), save);
    assert!(save.await.is_err());
    drop(other);
    world.write(LAYER, cell(0, 1), &[2.]).await?;
    assert!(world.read(LAYER, cell(0, 0)).await?[0].is_nan());
    fs::remove_dir_all(folder)?;
    Ok(())
}

// A program without async code of its own can leave its runtime idle.
#[test]
fn a_save_goes_on_after_its_runtime_stops() -> Result<()> {
    let folder = env::temp_dir().join(format!("grid62-idle-{}", std::process::id()));
    let new = || Builder::new_current_thread().enable_all().build();
    let (idle, other) = (new()?, new()?);
    let world = other.block_on(async { create(local(&folder).await?).await })?;
    let lock = fs::File::open(folder.join("grid62.lock"))?;
    idle.block_on(async {
        let world = open(&local(&folder).await?, 50).await?;
        let mut save = pin!(world.write(LAYER, cell(0, 0), &[1.]));
        // Give the save up in the middle, while it holds the lock.
        while lock.try_lock().is_ok() {
            lock.unlock()?;
            let step = tokio::time::timeout(Duration::from_millis(5), &mut save);
            assert!(step.await.is_err());
        }
        let step = tokio::time::timeout(Duration::from_millis(100), &mut save);
        assert!(step.await.is_err());
        Ok::<_, Box<dyn std::error::Error>>(())
    })?;
    other.block_on(async {
        let save = world.write(LAYER, cell(0, 1), &[2.]);
        tokio::time::timeout(Duration::from_secs(60), save).await??;
        assert_eq!(world.read(LAYER, cell(0, 0)).await?, [1.]);
        fs::remove_dir_all(folder)?;
        Ok(())
    })
}

const FOLDER: &str = "GRID62_TEST_FOLDER";
const WRITER: &str = "GRID62_TEST_WRITER";
const SAVES: usize = 12;

async fn local(folder: &Path) -> Result<Backend> {
    Ok(new_local_filesystem_storage(folder).await?)
}

// The parent test below runs this in separate programs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a helper process of programs_take_turns_in_a_local_folder"]
async fn writer_program() -> Result<()> {
    let folder = PathBuf::from(env::var(FOLDER)?);
    let writer: usize = env::var(WRITER)?.parse()?;
    let repo = Repository::open(local(&folder).await?).execute().await?;
    let world = Arc::new(World::open(repo).await?);
    // The path of the repository is relative, but only for opening it.
    env::set_current_dir("/")?;
    // Two tasks per program. One shares a chunk with all other programs.
    let runs = [cell(0, writer), cell(0, (writer + 1) * 1000)].map(|window| {
        let world = world.clone();
        tokio::spawn(async move {
            for value in 1..=SAVES {
                let id = world.write(LAYER, window, &[value as f32]).await.unwrap();
                println!("\nsaved {id}");
            }
        })
    });
    for run in runs {
        run.await?;
    }
    Ok(())
}

#[tokio::test]
async fn programs_take_turns_in_a_local_folder() -> Result<()> {
    let name = format!("grid62-saves-{}", std::process::id());
    let folder = env::temp_dir().join(&name);
    let world = create(local(&folder).await?).await?;
    let programs = (0..4)
        .map(|writer| {
            Command::new(env::current_exe()?)
                .args(["--exact", "writer_program", "--ignored", "--nocapture"])
                .current_dir(env::temp_dir())
                .env(FOLDER, &name)
                .env(WRITER, writer.to_string())
                .stdout(Stdio::piped())
                .spawn()
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut saved = HashSet::new();
    for program in programs {
        let output = program.wait_with_output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        for id in text.lines().filter_map(|l| l.strip_prefix("saved ")) {
            saved.insert(SnapshotId::try_from(id)?);
        }
    }
    assert_eq!(saved.len(), 4 * 2 * SAVES);
    assert!(saved.is_subset(&history(&world).await?));
    for writer in 0..4 {
        for window in [cell(0, writer), cell(0, (writer + 1) * 1000)] {
            assert_eq!(world.read(LAYER, window).await?, [SAVES as f32]);
        }
    }
    fs::remove_dir_all(folder)?;
    Ok(())
}
