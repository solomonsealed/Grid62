//! Confirm sparse change discovery and exact native cell comparisons.

use std::sync::Arc;

use grid62::{CellChange, DataType, Error, Level, Reduction, Window, World, Zone};
use icechunk::{Repository, Store, format::ByteRange, new_in_memory_storage};
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> Result<World> {
    let storage = new_in_memory_storage().await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    Ok(World::create(repo).await?)
}

#[tokio::test]
async fn exact_changes_across_chunks_include_gains_losses_and_signed_deltas() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", Level::M1, "m").await?;
    let zone = Zone::new(10)?;
    let plot = Window::new(zone, Level::M1, 1234, 998, 2, 4)?;
    let gap = f32::NAN;
    let before = world
        .write("height", plot, &[gap, 2., 3., gap, 5., 6., -0., 8.])
        .await?;
    let after = world
        .write("height", plot, &[1., gap, 3., gap, 4.5, 7., 0., 8.])
        .await?;

    // Both chunks were written. The second has no net value changes.
    let windows = world.changed_windows(&before, &after, "height").await?;
    assert_eq!(
        windows,
        [
            Window::new(zone, Level::M1, 1000, 0, 1000, 1000)?,
            Window::new(zone, Level::M1, 1000, 1000, 1000, 1000)?,
        ]
    );
    let edits = world.cell_changes(&before, &after, "height", plot).await?;
    let change = |row, col, before, after| CellChange {
        row,
        col,
        before,
        after,
    };
    assert_eq!(
        edits,
        [
            change(1234, 998, None, Some(1.)),
            change(1234, 999, Some(2.), None),
            change(1235, 998, Some(5.), Some(4.5)),
            change(1235, 999, Some(6.), Some(7.)),
        ]
    );
    assert_eq!(
        edits.iter().map(CellChange::delta).collect::<Vec<_>>(),
        [None, None, Some(-0.5), Some(1.)]
    );
    let reverse = world.cell_changes(&after, &before, "height", plot).await?;
    assert_eq!(reverse[2].delta(), Some(0.5));
    assert!(
        world
            .changed_windows(&after, &before, "height")
            .await
            .is_err()
    );
    assert!(
        world
            .changed_windows(&after, &after, "height")
            .await?
            .is_empty()
    );
    assert!(
        world
            .cell_changes(&after, &after, "height", plot)
            .await?
            .is_empty()
    );

    let large = Window::new(zone, Level::M1, 0, 0, 1001, 1000)?;
    assert!(matches!(
        world.cell_changes(&before, &after, "height", large).await,
        Err(Error::TooLarge)
    ));
    Ok(())
}

#[tokio::test]
async fn clearing_the_last_integer_cell_returns_a_clipped_edge_chunk() -> Result<()> {
    let world = world().await?;
    let empty = world
        .create_layer_with_type("cover", Level::Km1, "1", DataType::UInt8)
        .await?;
    let zone = Zone::new(1)?;
    let cell = Window::new(zone, Level::Km1, 18_399, 799, 1, 1)?;
    let before = world.write("cover", cell, &[7.]).await?;
    let after = world.write("cover", cell, &[f32::NAN]).await?;
    let edge = Window::new(zone, Level::Km1, 18_000, 0, 400, 800)?;
    assert_eq!(
        world.changed_windows(&before, &after, "cover").await?,
        [edge]
    );
    let edits = world.cell_changes(&before, &after, "cover", edge).await?;
    assert_eq!(
        edits,
        [CellChange {
            row: 18_399,
            col: 799,
            before: Some(7.),
            after: None
        }]
    );
    assert_eq!(
        world.changed_windows(&empty, &after, "cover").await?,
        [edge]
    );
    assert!(
        world
            .cell_changes(&empty, &after, "cover", edge)
            .await?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn overlaps_are_separate_and_overviews_and_other_layers_are_ignored() -> Result<()> {
    let world = world().await?;
    let before = world.create_layer("height", Level::M100, "m").await?;
    // A small patch west of 12°E also populates the neighbouring strip.
    let after = world
        .write_from(
            "height",
            [11.99, 59.995, 11.9999, 60.005],
            Level::M100,
            |_, _| Some(7.),
        )
        .await?;
    let windows = world.changed_windows(&before, &after, "height").await?;
    assert_eq!(windows.len(), 2);
    for (zone, col) in [(32, 5672), (33, 2326)] {
        let zone = Zone::new(zone)?;
        assert!(windows.iter().any(|w| w.zone() == zone));
        let cell = Window::new(zone, Level::M100, 27_447, col, 1, 1)?;
        let changes = world.cell_changes(&before, &after, "height", cell).await?;
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].after, Some(7.));
    }

    world.create_layer("cover", Level::Km1, "1").await?;
    let coarse = Window::new(Zone::new(32)?, Level::Km1, 2744, 567, 1, 1)?;
    world.write("cover", coarse, &[8.]).await?;
    let final_id = world.refresh_overviews("height", Reduction::Mean).await?;
    assert!(
        world
            .changed_windows(&after, &final_id, "height")
            .await?
            .is_empty()
    );
    assert_eq!(
        world.changed_windows(&before, &final_id, "height").await?,
        windows
    );
    assert!(matches!(
        world
            .cell_changes(&after, &final_id, "height", coarse)
            .await,
        Err(Error::NoLevel(..))
    ));
    assert!(matches!(
        world.changed_windows(&after, &final_id, "cover").await,
        Err(Error::NoLayer(_))
    ));
    Ok(())
}

#[tokio::test]
async fn external_array_schema_edit_is_rejected_even_without_chunk_writes() -> Result<()> {
    let world = world().await?;
    let before = world.create_layer("height", Level::Km1, "m").await?;
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    let key = "01/height/1km/height/zarr.json";
    let mut array: serde_json::Value =
        serde_json::from_slice(&store.get(key, &ByteRange::ALL).await?)?;
    array["attributes"]["units"] = "ft".into();
    store.set(key, array.to_string().into()).await?;
    let after = store
        .session()
        .write()
        .await
        .commit("Change units")
        .execute()
        .await?;
    let cell = Window::new(Zone::new(1)?, Level::Km1, 0, 0, 1, 1)?;
    assert!(matches!(
        world.changed_windows(&before, &after, "height").await,
        Err(Error::Incompatible(_))
    ));
    assert!(matches!(
        world.cell_changes(&before, &after, "height", cell).await,
        Err(Error::Incompatible(_))
    ));
    Ok(())
}
