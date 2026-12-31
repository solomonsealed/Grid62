//! Incremental overviews must match a full rebuild and preserve earlier snapshots.

use std::{
    collections::BTreeSet,
    num::{NonZeroU16, NonZeroUsize},
    sync::Arc,
};

use grid62::{
    DataType, Error,
    Level::{Km1, M100, M500},
    OverviewStatus::{self, Fresh, Stale, Unknown},
    Reduction::{Mean, Mode},
    Window, World, Zone,
};
use icechunk::{
    Repository, Store,
    format::{ChunkIndices, Path, format_constants::SpecVersionBin},
    new_in_memory_storage,
    ops::{
        expiration::{ExpiredRefAction::Ignore, expire},
        gc::{GCConfig, garbage_collect},
    },
    repository::VersionInfo::SnapshotId,
    store::StoreResult,
};
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> Result<World> {
    world_in(SpecVersionBin::V2).await
}

async fn world_in(format: SpecVersionBin) -> Result<World> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(storage).spec_version(format).execute();
    Ok(World::create(repo.await?).await?)
}

// The check answers for the given snapshot and never saves anything.
async fn status(world: &World, id: &grid62::SnapshotId, layer: &str) -> Result<OverviewStatus> {
    let newest = world.latest().await?;
    let status = world.at(id).await?.overview_status(layer).await?;
    assert_eq!(world.latest().await?, newest);
    Ok(status)
}

// Save a change with Icechunk alone, as another program would.
async fn edit(
    world: &World,
    change: impl AsyncFnOnce(&Store) -> StoreResult<()>,
) -> Result<grid62::SnapshotId> {
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    change(&store).await?;
    let session = store.session();
    let mut session = session.write().await;
    Ok(session.commit("Another program").execute().await?)
}

fn record(source: impl std::fmt::Display, reduction: &str) -> String {
    format!(
        r#"{{"zarr_format":3,"node_type":"group","attributes":{{"grid62:overview":{{"source":"{source}","reduction":"{reduction}"}}}}}}"#
    )
}

#[tokio::test]
async fn refresh_preserves_siblings_at_each_level_and_matches_rebuild() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", M100, "m").await?;
    let zone = Zone::new(10)?;
    // Fill half of four kilometres in the last row. The last three share
    // a 500 m chunk and all four share a 1 km chunk.
    let block = |col| Window::new(zone, M100, 183_990, col, 5, 10);
    for (col, height) in [(4990, 10.), (5000, 20.), (6000, 30.), (7000, 40.)] {
        world.write("height", block(col)?, &[height; 50]).await?;
    }
    let first = world.refresh_overviews("height", Mean).await?;
    assert_eq!(world.refresh_overviews("height", Mean).await?, first);

    // Two edits in different child chunks must be combined in their parent.
    world.write("height", block(6000)?, &[31.; 50]).await?;
    let edited = world.write("height", block(5000)?, &[42.; 50]).await?;
    let refreshed = world.refresh_overviews("height", Mean).await?;
    let diff = world
        .repository()
        .diff(&SnapshotId(edited.clone()), &SnapshotId(refreshed.clone()))
        .await?;
    // The first 500 m chunk must survive without being rewritten.
    assert_eq!(diff.updated_chunks.len(), 2);
    for (path, indices) in [
        ("/10/height/500m/height", vec![36, 1]),
        ("/10/height/1km/height", vec![18, 0]),
    ] {
        assert_eq!(
            diff.updated_chunks[&Path::try_from(path)?],
            BTreeSet::from([ChunkIndices(indices)])
        );
    }

    let coarse = Window::new(zone, Km1, 18_399, 499, 1, 202)?;
    let middle = Window::new(zone, M500, 36_798, 998, 1, 404)?;
    let rebuilt = world.rebuild_overviews("height", Mean).await?;
    // A forced rebuild stores every occupied chunk, even with equal values.
    let diff = world
        .repository()
        .diff(&SnapshotId(refreshed.clone()), &SnapshotId(rebuilt.clone()))
        .await?;
    assert_eq!(diff.updated_chunks.len(), 2);
    assert_eq!(
        diff.updated_chunks[&Path::try_from("/10/height/500m/height")?],
        BTreeSet::from([ChunkIndices(vec![36, 0]), ChunkIndices(vec![36, 1])])
    );
    for window in [middle, coarse] {
        let actual = world.read_overview_at(&refreshed, "height", window).await?;
        let expected = world.read_overview_at(&rebuilt, "height", window).await?;
        assert_eq!(actual.source, edited);
        assert_eq!(actual.values.len(), expected.values.len());
        for (a, b) in actual.values.iter().zip(expected.values) {
            assert!(*a == b || (a.is_nan() && b.is_nan()));
        }
    }
    let current = world.read_overview_at(&refreshed, "height", coarse).await?;
    assert_eq!(current.values[..2], [10., 42.]);
    assert_eq!(current.values[101], 31.);
    assert_eq!(current.values[201], 40.);
    assert!(current.values[2..101].iter().all(|v| v.is_nan()));
    let old = world.read_overview_at(&first, "height", coarse).await?;
    assert_eq!(old.values[1], 20.);
    // Later edits and builds do not change what is known about the first one.
    for (id, expected) in [(first, Fresh), (edited, Stale), (refreshed, Fresh)] {
        assert_eq!(status(&world, &id, "height").await?, expected);
    }
    Ok(())
}

#[tokio::test]
async fn unrelated_commits_are_noops_but_external_overview_edits_trigger_rebuilds() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", M500, "m").await?;
    let zone = Zone::new(10)?;
    let fine = Window::new(zone, M500, 0, 0, 2, 2)?;
    let coarse = Window::new(zone, Km1, 0, 0, 1, 1)?;
    let source = world.write("height", fine, &[4.; 4]).await?;
    assert!(matches!(
        world.at(&source).await?.overview_status("height").await,
        Err(Error::NoLevel(_, Km1))
    ));
    let built = world.rebuild_overviews("height", Mean).await?;
    assert_eq!(status(&world, &built, "height").await?, Fresh);
    // Other readers find the build by its message, as SPEC.md describes.
    let info = world.repository().lookup_snapshot(&built).await?;
    let message = format!("Rebuild height overviews from {source}");
    assert_eq!(info.message, message);
    world.create_layer("cover", M500, "1").await?;
    let other = world.write("cover", fine, &[1.; 4]).await?;
    assert_eq!(status(&world, &other, "height").await?, Fresh);
    assert_eq!(world.refresh_overviews("height", Mean).await?, other);

    // A caller-owned group can share the layer's name outside Grid62.
    let group = r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#;
    let record = edit(&world, async |store| {
        store.set("app/zarr.json", group.into()).await?;
        store.set("app/height/zarr.json", group.into()).await
    })
    .await?;
    assert_eq!(status(&world, &record, "height").await?, Fresh);
    assert_eq!(world.refresh_overviews("height", Mean).await?, record);
    assert_eq!(world.latest().await?, record);
    assert_eq!(
        world
            .read_overview_at(&record, "height", coarse)
            .await?
            .source,
        source
    );

    // A direct Icechunk edit can invalidate a derived chunk without touching
    // any native data. A native-only diff would silently keep the gap.
    let chunk = "10/height/1km/height/c/0/0";
    let deleted = edit(&world, async |store| store.delete(chunk).await).await?;
    assert_eq!(status(&world, &deleted, "height").await?, Unknown);
    let restored = world.refresh_overviews("height", Mean).await?;
    assert_eq!(status(&world, &restored, "height").await?, Fresh);
    let view = world.read_overview_at(&restored, "height", coarse).await?;
    assert_eq!(view.source, deleted);
    assert_eq!(view.values, [4.]);

    // A rebuild does not read the chunks that it replaces, so they can be damaged.
    let damaged = edit(&world, async |store| store.set(chunk, "?".into()).await).await?;
    let read = world.read_overview_at(&damaged, "height", coarse).await;
    assert!(matches!(read, Err(Error::Codec(_))));
    let repaired = world.refresh_overviews("height", Mean).await?;
    let view = world.read_overview_at(&repaired, "height", coarse).await?;
    assert_eq!(view.values, [4.]);

    // Without the overview of one zone, those of the others can still be read.
    let removed = edit(&world, async |store| {
        store.delete_dir("01/height/1km").await
    })
    .await?;
    let view = world.read_overview_at(&removed, "height", coarse).await?;
    assert_eq!(view.values, [4.]);
    assert_eq!(status(&world, &removed, "height").await?, Unknown);
    world.refresh_overviews("height", Mean).await?;

    // A move changes the paths by which a diff names the chunks.
    let mut session = world.repository().rearrange_session("main").await?;
    let [from, to] = ["/app", "/moved"].map(|path| Path::try_from(path).unwrap());
    session.move_node(from, to).await?;
    let moved = session.commit("Move a group").execute().await?;
    assert_eq!(status(&world, &moved, "height").await?, Unknown);
    Ok(())
}

// SPEC.md counts everything under the groups of a layer, whoever stored it.
#[tokio::test]
async fn application_data_inside_a_layer_is_never_fresh() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", M500, "m").await?;
    let array = r#"{"zarr_format":3,"node_type":"array","shape":[1],"data_type":"uint8","fill_value":0,"chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1]}},"chunk_key_encoding":{"name":"default"},"codecs":[{"name":"bytes"}],"attributes":{}}"#;
    for group in ["layers/height", "10/height"] {
        for (key, value) in [("zarr.json", array), ("c/0", "1")] {
            let built = world.refresh_overviews("height", Mean).await?;
            assert_eq!(status(&world, &built, "height").await?, Fresh);
            let key = format!("{group}/quality/{key}");
            let id = edit(&world, async |store| store.set(&key, value.into()).await).await?;
            assert_eq!(status(&world, &id, "height").await?, Unknown, "{key}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn reduction_change_then_deletion_and_addition_across_zones() -> Result<()> {
    let world = world().await?;
    world
        .create_layer_with_type("cover", M500, "1", DataType::UInt8)
        .await?;
    let strip = Zone::new(32)?;
    let cap = Zone::new(61)?;
    let fine = Window::new(strip, M500, 36_798, 1598, 2, 2)?;
    let coarse = Window::new(strip, Km1, 18_399, 799, 1, 1)?;
    world.write("cover", fine, &[1., 2., 2., 1.]).await?;
    let mean = world.rebuild_overviews("cover", Mean).await?;
    // No native edits, but the method changed. The first class to two votes wins.
    let mode = world.refresh_overviews("cover", Mode).await?;
    let previous = world.read_overview_at(&mode, "cover", coarse).await?;
    assert_eq!(previous.reduction, Mode);
    assert_eq!(previous.source, mean);
    assert_eq!(previous.values, [2.]);

    let cleared = world.write("cover", fine, &[f32::NAN; 4]).await?;
    assert_eq!(status(&world, &cleared, "cover").await?, Stale);
    let polar = Window::new(cap, M500, 0, 0, 2, 2)?;
    let edited = world
        .write("cover", polar, &[7., f32::NAN, 7., f32::NAN])
        .await?;
    let refreshed = world.refresh_overviews("cover", Mode).await?;
    let snapshot = world.repository().lookup_snapshot(&refreshed).await?;
    assert_eq!(snapshot.parent_id.as_ref(), Some(&edited));
    let deleted = world.read_overview_at(&refreshed, "cover", coarse).await?;
    assert_eq!(deleted.source, edited);
    assert!(deleted.values[0].is_nan());
    let polar = Window::new(cap, Km1, 0, 0, 1, 1)?;
    let added = world.read_overview_at(&refreshed, "cover", polar).await?;
    assert_eq!(added.source, edited);
    assert_eq!(added.values, [7.]);

    let session = world
        .repository()
        .readonly_session(&SnapshotId(refreshed))
        .await?;
    let path = Path::try_from("/32/cover/1km/cover")?;
    assert!(
        session
            .get_chunk_ref(&path, &ChunkIndices(vec![18, 0]))
            .await?
            .is_none()
    );
    let old = world.read_overview_at(&mean, "cover", coarse).await?;
    assert_eq!(old.values, [1.5]);
    Ok(())
}

#[tokio::test]
async fn an_incomplete_history_or_an_unknown_build_is_never_fresh() -> Result<()> {
    for format in [SpecVersionBin::V1, SpecVersionBin::V2] {
        let world = world_in(format).await?;
        let source = world.create_layer("height", M500, "m").await?;
        let built = world.rebuild_overviews("height", Mean).await?;
        let view = world.at(&built).await?;
        let last = world.create_layer("cover", Km1, "1").await?;

        // Remove older snapshots from the history. Those before the source
        // are not needed, all later ones are.
        for (oldest, expected) in [(&source, Fresh), (&last, Unknown)] {
            let repo = world.repository();
            let config = repo.config();
            expire(
                repo.asset_manager().clone(),
                repo.lookup_snapshot(oldest).await?.flushed_at,
                Ignore,
                Ignore,
                config.repo_update_retries(),
                config.num_updates_per_repo_info_file(),
            )
            .await?;
            assert_eq!(status(&world, &last, "height").await?, expected);
        }
        // An open view still reads its snapshot. Only the first repository
        // format keeps the history in the snapshots themselves.
        let expected = if format == SpecVersionBin::V1 {
            Fresh
        } else {
            Unknown
        };
        assert_eq!(view.overview_status("height").await?, expected);
        let rebuilt = world.refresh_overviews("height", Mean).await?;
        assert_eq!(status(&world, &rebuilt, "height").await?, Fresh);

        // Another program can store overviews that Grid62 reads. The history
        // does not say which of its snapshots did.
        let foreign = edit(&world, async |store| {
            for id in 1..=62 {
                let key = format!("{}/height/1km/zarr.json", Zone::new(id).unwrap());
                store.set(&key, record(&rebuilt, "mean").into()).await?;
            }
            Ok(())
        })
        .await?;
        assert_eq!(status(&world, &foreign, "height").await?, Unknown);
    }
    Ok(())
}

#[tokio::test]
async fn a_gap_in_the_history_is_never_fresh() -> Result<()> {
    for format in [SpecVersionBin::V1, SpecVersionBin::V2] {
        let world = world_in(format).await?;
        world.create_layer("height", M500, "m").await?;
        let built = world.rebuild_overviews("height", Mean).await?;
        world.create_layer("removed", Km1, "1").await?;
        let kept = world.create_layer("kept", Km1, "1").await?;
        assert_eq!(status(&world, &kept, "height").await?, Fresh);

        // Neither snapshot is on a branch after the reset. The collection
        // deletes only the first one, which is old enough.
        let repo = world.repository();
        repo.reset_branch("main", &built, None).await?;
        let age = repo.lookup_snapshot(&kept).await?.flushed_at;
        let (few, bytes) = (NonZeroU16::MIN, NonZeroUsize::MAX);
        let garbage = GCConfig::clean_all(
            age, age, None, few, bytes, bytes, few, few, few, None, false,
        );
        let config = repo.config();
        garbage_collect(
            repo.asset_manager().clone(),
            &garbage,
            config.repo_update_retries(),
            config.num_updates_per_repo_info_file(),
        )
        .await?;
        assert_eq!(status(&world, &kept, "height").await?, Unknown);

        // A refresh cannot tell either and builds all levels again.
        repo.reset_branch("main", &kept, None).await?;
        let rebuilt = world.refresh_overviews("height", Mean).await?;
        assert_eq!(status(&world, &rebuilt, "height").await?, Fresh);
    }
    Ok(())
}

#[tokio::test]
async fn damaged_and_mixed_records_are_errors_at_every_level() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", M100, "m").await?;
    let source = world.create_layer("coarse", Km1, "m").await?;
    let built = world.rebuild_overviews("height", Mean).await?;
    for (level, document) in [
        (M500, record("unknown", "mean")),
        (Km1, record(&built, "mean")),
        (Km1, record(&source, "mode")),
    ] {
        let key = &format!("upss/height/{level}/zarr.json");
        let id = edit(&world, async |store| store.set(key, document.into()).await).await?;
        assert!(matches!(
            world.at(&id).await?.overview_status("height").await,
            Err(Error::Incompatible(path)) if path == *key
        ));
        // The records agree again, but Grid62 did not save all of them.
        let right = record(&source, "mean").into();
        let id = edit(&world, async |store| store.set(key, right).await).await?;
        assert_eq!(status(&world, &id, "height").await?, Unknown);
    }
    assert!(matches!(
        world.at(&built).await?.overview_status("coarse").await,
        Err(Error::NoOverview(Km1))
    ));
    Ok(())
}
