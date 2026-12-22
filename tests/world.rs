//! Exercise the public window API against actual Icechunk snapshots.

use grid62::{DataType, Error, Level, Patch, SnapshotId, Window, World, Zone};
use icechunk::{
    Repository, Storage, Store, format::ByteRange, new_in_memory_storage, repository::VersionInfo,
    store::StoreErrorKind,
};
use std::sync::Arc;
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn new_world() -> Result<(World, Arc<dyn Storage + Send + Sync>)> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(None, storage.clone(), Default::default(), None, true).await?;
    Ok((World::create(repo).await?, storage))
}

async fn writer(world: &World) -> Result<Store> {
    let session = world.repository().writable_session("main").await?;
    Ok(Store::from_session(Arc::new(RwLock::new(session))).await)
}

async fn reader(world: &World, id: &SnapshotId) -> Result<Store> {
    let session = world
        .repository()
        .readonly_session(&VersionInfo::SnapshotId(id.clone()))
        .await?;
    Ok(Store::from_session(Arc::new(RwLock::new(session))).await)
}

#[tokio::test]
async fn caller_publishes_two_layers_and_a_record_in_one_snapshot() -> Result<()> {
    let (world, _) = new_world().await?;
    world.create_layer("height", Level::M1, "m").await?;
    world
        .create_layer_with_type("cover", Level::M1, "1", DataType::UInt8)
        .await?;
    let window = Window::new(Zone::new(10)?, Level::M1, 0, 0, 1, 1)?;
    let mut edits = [
        Patch {
            layer: "height",
            window,
            values: &[10.],
        },
        Patch {
            layer: "cover",
            window,
            values: &[1.],
        },
    ];
    let before = world.update(&edits).await?;
    let store = writer(&world).await?;
    edits[0].values = &[12.5];
    edits[1].values = &[2.];
    World::stage(&store, &edits).await?;
    let record = r#"{"zarr_format":3,"node_type":"group","attributes":{"flight":7}}"#;
    store.set("survey/zarr.json", record.into()).await?;

    assert_eq!(World::read_in(&store, "height", window).await?, [12.5]);
    assert_eq!(World::read_in(&store, "cover", window).await?, [2.]);
    assert_eq!(world.latest().await?, before);
    assert_eq!(world.read("height", window).await?, [10.]);
    assert_eq!(world.read("cover", window).await?, [1.]);
    assert!(
        !reader(&world, &before)
            .await?
            .exists("survey/zarr.json")
            .await?
    );

    let after = store
        .session()
        .write()
        .await
        .commit("Flight 7")
        .execute()
        .await?;
    assert_eq!(world.latest().await?, after);
    assert_eq!(
        world.repository().lookup_snapshot(&after).await?.parent_id,
        Some(before.clone())
    );
    let published = reader(&world, &after).await?;
    assert_eq!(World::read_in(&published, "height", window).await?, [12.5]);
    assert_eq!(World::read_in(&published, "cover", window).await?, [2.]);
    let bytes = published.get("survey/zarr.json", &ByteRange::ALL).await?;
    let survey: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(survey["attributes"]["flight"], 7);
    assert_eq!(world.read_at(&before, "height", window).await?, [10.]);
    assert_eq!(world.read_at(&before, "cover", window).await?, [1.]);
    assert!(
        !reader(&world, &before)
            .await?
            .exists("survey/zarr.json")
            .await?
    );
    assert!(matches!(World::stage(&published, &edits).await,
        Err(Error::Store(e)) if matches!(e.kind, StoreErrorKind::ReadOnly)));
    Ok(())
}

#[tokio::test]
async fn caller_can_abort_or_discard_after_a_later_invalid_patch() -> Result<()> {
    let (world, _) = new_world().await?;
    let before = world
        .create_layer_with_type("cover", Level::M1, "1", DataType::UInt8)
        .await?;
    let window = Window::new(Zone::new(10)?, Level::M1, 0, 0, 1, 1)?;
    let edit = Patch {
        layer: "cover",
        window,
        values: &[2.],
    };
    let store = writer(&world).await?;
    World::stage(&store, &[edit]).await?;
    assert_eq!(World::read_in(&store, "cover", window).await?, [2.]);
    drop(store);
    assert_eq!(world.latest().await?, before);
    assert!(world.read("cover", window).await?[0].is_nan());

    let store = writer(&world).await?;
    let invalid = Patch {
        values: &[255.],
        ..edit
    };
    assert!(matches!(
        World::stage(&store, &[edit, invalid]).await,
        Err(Error::InvalidValue {
            data_type: DataType::UInt8,
            ..
        })
    ));
    assert_eq!(World::read_in(&store, "cover", window).await?, [2.]);
    store.session().write().await.discard_changes()?;
    assert!(World::read_in(&store, "cover", window).await?[0].is_nan());
    assert_eq!(world.latest().await?, before);
    assert!(world.read("cover", window).await?[0].is_nan());
    Ok(())
}

#[tokio::test]
async fn caller_store_checks_the_session_root_and_native_window() -> Result<()> {
    let (world, _) = new_world().await?;
    let before = world.create_layer("height", Level::M1, "m").await?;
    let store = writer(&world).await?;
    let window = Window::new(Zone::new(10)?, Level::M1, 0, 0, 1, 1)?;
    let edit = Patch {
        layer: "height",
        window,
        values: &[1.],
    };
    let coarse = Window::new(window.zone(), Level::M25, 0, 0, 1, 1)?;
    assert!(matches!(
        World::read_in(&store, "height", coarse).await,
        Err(Error::NoLevel(..))
    ));
    assert!(matches!(
        World::stage(
            &store,
            &[Patch {
                window: coarse,
                ..edit
            }]
        )
        .await,
        Err(Error::NoLevel(..))
    ));
    assert!(matches!(
        World::stage(
            &store,
            &[Patch {
                values: &[],
                ..edit
            }]
        )
        .await,
        Err(Error::Shape { .. })
    ));

    let foreign = r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#;
    store.set("zarr.json", foreign.into()).await?;
    assert!(matches!(World::read_in(&store, "height", window).await,
        Err(Error::Incompatible(key)) if key == "zarr.json"));
    assert!(matches!(World::stage(&store, &[edit]).await,
        Err(Error::Incompatible(key)) if key == "zarr.json"));
    assert_eq!(world.latest().await?, before);
    Ok(())
}

#[tokio::test]
async fn partial_writes_preserve_neighbors_and_old_snapshots() -> Result<()> {
    let (world, storage) = new_world().await?;
    world.create_layer("ground", Level::M1, "m").await?;

    // The four centre cells sit in four different chunks.
    let zone = Zone::new(10)?;
    let area = Window::new(zone, Level::M1, 4_120_998, 450_998, 4, 4)?;
    let middle = Window::new(zone, Level::M1, 4_120_999, 450_999, 2, 2)?;
    let original: Vec<f32> = (0..16).map(|n| n as f32).collect();
    let before = world.write("ground", area, &original).await?;
    let after = world.write("ground", middle, &[21., 22., 23., 24.]).await?;
    drop(world);

    let repo = Repository::open(None, storage, Default::default()).await?;
    let reopened = World::open(repo).await?;
    assert_eq!(reopened.latest().await?, after);
    assert_eq!(reopened.read_at(&before, "ground", area).await?, original);
    assert_eq!(
        reopened.read("ground", area).await?,
        [
            0., 1., 2., 3., 4., 21., 22., 7., 8., 23., 24., 11., 12., 13., 14., 15.
        ]
    );
    let edge = Window::new(zone, Level::M1, area.row(), area.col() - 1, 1, 2)?;
    let values = reopened.read("ground", edge).await?;
    assert!(values[0].is_nan());
    assert_eq!(values[1], 0.);
    Ok(())
}

#[tokio::test]
async fn patches_in_two_zones_share_one_commit_or_both_fail() -> Result<()> {
    let (world, _) = new_world().await?;
    let empty = world.create_layer("ground", Level::M1, "m").await?;
    let left = Window::new(Zone::new(32)?, Level::M1, 2_744_794, 567_294, 1, 1)?;
    let right = Window::new(Zone::new(33)?, Level::M1, 2_744_794, 232_705, 1, 1)?;
    let mut patches = [
        Patch {
            layer: "ground",
            window: left,
            values: &[10.],
        },
        Patch {
            layer: "ground",
            window: right,
            values: &[11.],
        },
    ];
    let committed = world.update(&patches).await?;
    let snapshot = world.repository().lookup_snapshot(&committed).await?;
    assert_eq!(snapshot.parent_id, Some(empty));

    patches[0].values = &[99.];
    patches[1].layer = "missing";
    assert!(matches!(
        world.update(&patches).await,
        Err(Error::NoLayer(_))
    ));
    assert_eq!(world.latest().await?, committed);
    assert_eq!(world.read("ground", left).await?, [10.]);
    assert_eq!(world.read("ground", right).await?, [11.]);
    Ok(())
}

#[tokio::test]
async fn invalid_requests_leave_the_repository_unchanged() -> Result<()> {
    let (world, storage) = new_world().await?;
    let head = world.create_layer("ground", Level::M1, "m").await?;
    for name in ["", "..", "a/b"] {
        let result = world.create_layer(name, Level::M1, "m").await;
        assert!(matches!(result, Err(Error::InvalidName(_))));
    }
    let duplicate = world.create_layer("ground", Level::M1, "m").await;
    assert!(matches!(duplicate, Err(Error::AlreadyExists(_))));
    let area = Window::new(Zone::new(10)?, Level::M1, 4_120_999, 450_999, 1, 2)?;
    let short = world.write("ground", area, &[1.]).await;
    assert!(matches!(
        short,
        Err(Error::Shape {
            expected: 2,
            actual: 1
        })
    ));
    let coarse = Window::new(area.zone(), Level::M25, 164_839, 18_039, 1, 1)?;
    assert!(matches!(
        world.read("ground", coarse).await,
        Err(Error::NoLevel(..))
    ));
    assert!(world.read("ground", area).await?.iter().all(|v| v.is_nan()));

    let existing = Repository::open(None, storage, Default::default()).await?;
    assert!(matches!(
        World::create(existing).await,
        Err(Error::NotEmpty)
    ));
    assert_eq!(world.latest().await?, head);
    Ok(())
}

#[tokio::test]
async fn a_foreign_zarr_root_is_never_adopted_or_overwritten() -> Result<()> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(None, storage.clone(), Default::default(), None, true).await?;
    let mut session = repo.writable_session("main").await?;
    let root = r#"{"zarr_format":3,"node_type":"group","attributes":{"utm:grid":{"version":99}}}"#;
    session
        .add_group(icechunk::format::Path::root(), root.into())
        .await?;
    let original = session.commit("Foreign grid").execute().await?;
    assert!(World::open(repo).await.is_err());

    let existing = Repository::open(None, storage.clone(), Default::default()).await?;
    assert!(matches!(
        World::create(existing).await,
        Err(Error::NotEmpty)
    ));
    let check = Repository::open(None, storage, Default::default()).await?;
    assert_eq!(check.lookup_branch("main").await?, original);
    Ok(())
}

#[tokio::test]
async fn edits_to_one_chunk_apply_in_order() -> Result<()> {
    let (world, _) = new_world().await?;
    world.create_layer("snow", Level::Cm10, "m").await?;
    let area = Window::new(Zone::new(61)?, Level::Cm10, 20_000_000, 20_000_000, 1, 3)?;
    let middle = Window::new(area.zone(), area.level(), area.row(), area.col() + 1, 1, 1)?;
    let head = world
        .update(&[
            Patch {
                layer: "snow",
                window: area,
                values: &[1., 2., 3.],
            },
            Patch {
                layer: "snow",
                window: middle,
                values: &[4.],
            },
        ])
        .await?;
    assert_eq!(world.read("snow", area).await?, [1., 4., 3.]);
    assert_eq!(world.update(&[]).await?, head);
    Ok(())
}

#[tokio::test]
async fn staged_runs_flush_at_boundaries_and_before_errors() -> Result<()> {
    let (world, _) = new_world().await?;
    let before = world
        .create_layer_with_type("cover", Level::M1, "1", DataType::UInt8)
        .await?;
    let zone = Zone::new(10)?;
    let area = Window::new(zone, Level::M1, 0, 998, 1, 4)?;
    let left = Patch {
        layer: "cover",
        window: Window::new(zone, Level::M1, 0, 998, 1, 2)?,
        values: &[1., 2.],
    };
    let right = Patch {
        window: Window::new(zone, Level::M1, 0, 1000, 1, 2)?,
        values: &[3., 4.],
        ..left
    };
    let crossing = Patch {
        window: Window::new(zone, Level::M1, 0, 999, 1, 2)?,
        values: &[5., 6.],
        ..left
    };
    let store = writer(&world).await?;
    World::stage(&store, &[left, right, left, crossing]).await?;
    assert_eq!(
        World::read_in(&store, "cover", area).await?,
        [1., 5., 6., 4.]
    );

    let zero = Patch {
        values: &[0., 7.],
        ..left
    };
    let short = Patch {
        values: &[9.],
        ..left
    };
    let edits = [left, zero, short, left];
    assert!(matches!(
        World::stage(&store, &edits).await,
        Err(Error::Shape { .. })
    ));
    assert_eq!(
        World::read_in(&store, "cover", area).await?,
        [0., 7., 6., 4.]
    );
    assert!(matches!(
        world.update(&edits).await,
        Err(Error::Shape { .. })
    ));
    assert_eq!(world.latest().await?, before);

    // A bad code in the second chunk cannot stage half of a crossing patch.
    let invalid = Patch {
        values: &[8., 255.],
        ..crossing
    };
    let store = writer(&world).await?;
    assert!(matches!(
        World::stage(&store, &[left, invalid]).await,
        Err(Error::InvalidValue { .. })
    ));
    let values = World::read_in(&store, "cover", area).await?;
    assert_eq!(values[..2], [1., 2.]);
    assert!(values[2..].iter().all(|v| v.is_nan()));
    Ok(())
}

#[tokio::test]
async fn setting_then_clearing_an_absent_chunk_preserves_its_history() -> Result<()> {
    let (world, _) = new_world().await?;
    let empty = world.create_layer("height", Level::M1, "m").await?;
    let zone = Zone::new(10)?;
    let set = Patch {
        layer: "height",
        window: Window::new(zone, Level::M1, 0, 0, 1, 1)?,
        values: &[0.],
    };
    let clear = Patch {
        values: &[f32::NAN],
        ..set
    };
    assert_eq!(world.update(&[clear, clear]).await?, empty);
    let after = world.update(&[set, clear]).await?;
    assert_eq!(
        world.changed_windows(&empty, &after, "height").await?,
        [Window::new(zone, Level::M1, 0, 0, 1000, 1000)?]
    );
    assert!(
        !reader(&world, &after)
            .await?
            .exists("10/height/1m/height/c/0/0")
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn equal_values_keep_the_current_snapshot() -> Result<()> {
    let (world, _) = new_world().await?;
    world.create_layer("height", Level::M1, "m").await?;
    world
        .create_layer_with_type("cover", Level::M1, "1", DataType::UInt8)
        .await?;
    let zone = Zone::new(10)?;
    // Two cells on each side of a chunk boundary.
    let window = Window::new(zone, Level::M1, 0, 998, 1, 4)?;
    let first = world
        .write("height", window, &[f32::NAN, 0., -0., 2.5])
        .await?;
    // NaNs with different bits are the same missing value.
    let nan = f32::from_bits(0x7fc0_0001);
    let same = Patch {
        layer: "height",
        window,
        values: &[nan, 0., -0., 2.5],
    };
    assert_eq!(world.update(&[same, same]).await?, first);

    // The sign of zero is a stored value. Only its chunk is written.
    let positive = Patch {
        values: &[nan, 0., 0., 2.5],
        ..same
    };
    let changed = world.update(&[same, positive]).await?;
    assert_eq!(
        world.changed_windows(&first, &changed, "height").await?,
        [Window::new(zone, Level::M1, 0, 1000, 1000, 1000)?]
    );

    // Integers store both zeros as the same code.
    let codes = world
        .write("cover", window, &[0., 1., f32::NAN, 254.])
        .await?;
    let repeat = world
        .write("cover", window, &[-0., 1., f32::NAN, 254.])
        .await?;
    assert_eq!(repeat, codes);

    // Equal values leave nothing pending in the caller's session, and an
    // invalid patch behind them still fails.
    let store = writer(&world).await?;
    World::stage(&store, &[positive]).await?;
    assert!(!store.session().read().await.has_uncommitted_changes());
    let short = Patch {
        values: &[1.],
        ..positive
    };
    assert!(matches!(
        World::stage(&store, &[positive, short]).await,
        Err(Error::Shape { .. })
    ));
    assert!(!store.session().read().await.has_uncommitted_changes());
    assert_eq!(world.latest().await?, codes);
    Ok(())
}
