//! A short survey history and checks that must pass in every release of Grid62.

use std::sync::Arc;

use grid62::{
    CellChange, DataType,
    Level::{Km1, M500},
    Patch, Reduction, SnapshotId, Window, World, Zone,
    icechunk::Store,
};
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// Sixteen cells around the corner that four storage chunks share. Each
// quadrant is one whole cell of the 1 km overview.
fn area() -> Result<Window> {
    Ok(Window::new(Zone::new(32)?, M500, 998, 998, 4, 4)?)
}

fn corner() -> Result<Window> {
    Ok(Window::new(Zone::new(32)?, M500, 998, 998, 1, 1)?)
}

fn heights() -> [f32; 16] {
    std::array::from_fn(|i| i as f32)
}

fn patch<'a>(layer: &'a str, window: Window, values: &'a [f32]) -> Patch<'a> {
    Patch {
        layer,
        window,
        values,
    }
}

/// Publish a survey, its overviews, and an edit that leaves them out of date.
/// Returns the snapshot IDs of the survey and the edit.
pub async fn publish(world: &World) -> Result<[String; 2]> {
    let area = area()?;
    world.create_layer("height", M500, "m").await?;
    world
        .create_layer_with_type("cover", M500, "1", DataType::UInt8)
        .await?;
    let cover = heights().map(|v| if v == 0. { f32::NAN } else { v });
    let first = world
        .update(&[
            patch("height", area, &heights()),
            patch("cover", area, &cover),
        ])
        .await?;
    world.rebuild_overviews("height", Reduction::Mean).await?;
    // Raise the northwest cell and clear the southeast quadrant, which also
    // removes its storage chunk.
    let quadrant = Window::new(area.zone(), M500, 1000, 1000, 2, 2)?;
    let edited = world
        .update(&[
            patch("height", corner()?, &[8.]),
            patch("height", quadrant, &[f32::NAN; 4]),
        ])
        .await?;
    Ok([first, edited].map(|id| id.to_string()))
}

/// Read the published snapshots, then refresh the overviews and commit an
/// edit together with an application record.
pub async fn check(world: &World, [first, edited]: &[String; 2]) -> Result<()> {
    let first = SnapshotId::try_from(first.as_str())?;
    let edited = SnapshotId::try_from(edited.as_str())?;
    let area = area()?;
    assert_eq!(world.latest().await?, edited);

    // Values, gaps and stored chunks at each snapshot.
    let cover = world.read_at(&first, "cover", area).await?;
    assert!(cover[0].is_nan());
    assert_eq!(cover[1..], heights()[1..]);
    assert_eq!(world.read_at(&first, "height", area).await?, heights());
    let current = world.read_at(&edited, "height", area).await?;
    assert_eq!(current[..10], [8., 1., 2., 3., 4., 5., 6., 7., 8., 9.]);
    assert!([10, 11, 14, 15].iter().all(|&i| current[i].is_nan()));
    assert_eq!(current[12..14], [12., 13.]);
    let chunks = world.stored_chunks_at(&edited, "height", area).await?;
    assert_eq!(chunks, [[0, 0], [0, 1], [1, 0]]);

    // The history names two of the four chunks and five cells.
    let touched = world.changed_windows(&first, &edited, "height").await?;
    let corners: Vec<_> = touched.iter().map(|w| [w.row(), w.col()]).collect();
    assert_eq!(corners, [[0, 0], [1000, 1000]]);
    let changes = world.cell_changes(&first, &edited, "height", area).await?;
    assert_eq!(changes.len(), 5);
    assert_eq!(
        changes[0],
        CellChange {
            row: 998,
            col: 998,
            before: Some(0.),
            after: Some(8.),
        }
    );
    assert!(changes[1..].iter().all(|change| change.after.is_none()));

    // The overview still describes the first survey until the refresh.
    let coarse = Window::new(area.zone(), Km1, 499, 499, 2, 2)?;
    let stale = world.read_overview_at(&edited, "height", coarse).await?;
    assert_eq!(stale.source, first);
    assert_eq!(stale.values, [2.5, 4.5, 10.5, 12.5]);
    let refreshed = world.refresh_overviews("height", Reduction::Mean).await?;
    let fresh = world.read_overview_at(&refreshed, "height", coarse).await?;
    assert_eq!(fresh.source, edited);
    assert_eq!(fresh.values[..3], [4.5, 4.5, 10.5]);
    assert!(fresh.values[3].is_nan());
    assert_eq!(
        world.refresh_overviews("height", Reduction::Mean).await?,
        refreshed
    );

    // One commit from the application's own session holds both edits.
    let session = world.repository().writable_session("main").await?;
    let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    let cell = corner()?;
    World::stage(&store, &[patch("height", cell, &[9.])]).await?;
    let record = r#"{"zarr_format":3,"node_type":"group","attributes":{"crew":7}}"#;
    store.set("survey/zarr.json", record.into()).await?;
    assert_eq!(World::read_in(&store, "height", cell).await?, [9.]);
    assert_eq!(world.read("height", cell).await?, [8.]);
    let session = store.session();
    let merged = session
        .write()
        .await
        .commit("Add a crew record")
        .execute()
        .await?;
    assert_eq!(world.latest().await?, merged);
    assert_eq!(world.read_at(&merged, "height", cell).await?, [9.]);
    assert_eq!(world.read_at(&first, "height", area).await?, heights());
    Ok(())
}

/// Edit the repository again after [`check`].
pub async fn extend(world: &World) -> Result<()> {
    let checked = world.latest().await?;
    let cell = corner()?;
    assert_eq!(world.read("height", cell).await?, [9.]);
    let edited = world.write("height", cell, &[10.]).await?;
    let refreshed = world.refresh_overviews("height", Reduction::Mean).await?;
    let coarse = Window::new(cell.zone(), Km1, 499, 499, 1, 1)?;
    let overview = world.read_overview_at(&refreshed, "height", coarse).await?;
    assert_eq!(overview.source, edited);
    assert_eq!(overview.values, [5.]);
    assert_eq!(world.read_at(&checked, "height", cell).await?, [9.]);
    Ok(())
}
