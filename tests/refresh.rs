//! Incremental overviews must match a full rebuild and preserve earlier snapshots.

use std::collections::BTreeSet;

use grid62::{
    DataType,
    Level::{Km1, M100, M500},
    Reduction::{Mean, Mode},
    Window, World, Zone,
};
use icechunk::{
    Repository,
    format::{ChunkIndices, Path},
    new_in_memory_storage,
    repository::VersionInfo::SnapshotId,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> Result<World> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    Ok(World::create(repo).await?)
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
    Ok(())
}

#[tokio::test]
async fn unrelated_commits_are_noops_but_external_overview_edits_trigger_rebuilds() -> Result<()> {
    use std::sync::Arc;
    use tokio::sync::RwLock;

    let world = world().await?;
    world.create_layer("height", M500, "m").await?;
    let zone = Zone::new(10)?;
    let fine = Window::new(zone, M500, 0, 0, 2, 2)?;
    let coarse = Window::new(zone, Km1, 0, 0, 1, 1)?;
    let source = world.write("height", fine, &[4.; 4]).await?;
    world.rebuild_overviews("height", Mean).await?;
    let other = world.create_layer("cover", M500, "1").await?;
    assert_eq!(world.refresh_overviews("height", Mean).await?, other);

    // A caller-owned group can share the layer's name outside Grid62.
    let session = world.repository().writable_session("main").await?;
    let store = icechunk::Store::from_session(Arc::new(RwLock::new(session))).await;
    let group = r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#;
    store.set("app/zarr.json", group.into()).await?;
    store.set("app/height/zarr.json", group.into()).await?;
    let record = store
        .session()
        .write()
        .await
        .commit("Add application record")
        .execute()
        .await?;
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
    let session = world.repository().writable_session("main").await?;
    let store = icechunk::Store::from_session(Arc::new(RwLock::new(session))).await;
    store.delete("10/height/1km/height/c/0/0").await?;
    let deleted = store
        .session()
        .write()
        .await
        .commit("Remove derived chunk")
        .execute()
        .await?;
    let restored = world.refresh_overviews("height", Mean).await?;
    let view = world.read_overview_at(&restored, "height", coarse).await?;
    assert_eq!(view.source, deleted);
    assert_eq!(view.values, [4.]);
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

    world.write("cover", fine, &[f32::NAN; 4]).await?;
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
