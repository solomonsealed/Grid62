//! Check the small incremental writes against a fresh geographic import.

use proj4rs::{Proj, adaptors::transform_xy};

use super::*;

const SITE: Footprint = Footprint {
    row: 0,
    col: 0,
    rows: 5,
    cols: 8,
};

async fn clean_import(keys: &[u8]) -> Result<World> {
    let world = Mosaic::new().await?.world;
    let geographic = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;
    let source = Proj::from_proj_string("+proj=utm +zone=32 +datum=WGS84")?;
    // Sample each zone independently. Reproject its centres onto the source
    // grid and search all valid observations instead of overlaying patches.
    let bounds = [11.9995, 0.0003, 12.0005, 0.0011];
    for layer in [HEIGHT, WINNER] {
        world
            .write_from(layer, bounds, LEVEL, |lon, lat| {
                let (x, y) = transform_xy(&geographic, &source, lon.to_radians(), lat.to_radians())
                    .expect("fixture is near 12°E");
                let col = ((x - 833_940.) / 10.).floor() as i32;
                let row = ((100. - y) / 10.).floor() as i32;
                let (row, col) = (usize::try_from(row).ok()?, usize::try_from(col).ok()?);
                let (_, key, z) = keys
                    .iter()
                    .filter_map(|&key| {
                        let source = ARCHIVE[usize::from(key)];
                        let z = source.samples[source.area.index(row, col)?];
                        (z != 255).then_some((source.priority, key, z))
                    })
                    .max()?;
                Some(f32::from(if layer == HEIGHT { z } else { key }))
            })
            .await?;
    }
    Ok(world)
}

#[tokio::test]
async fn both_copies_match_clean_imports_even_after_withdrawal() -> Result<()> {
    let mut site = Mosaic::new().await?;
    let first = site.publish(&[0]).await?;
    let flight = site.publish(&[1, 0]).await?;
    assert_eq!(site.publish(&[0, 1]).await?, flight);
    let revised = site.publish(&[0, 2]).await?;
    let withdrawn = site.publish(&[0]).await?;

    for (keys, ids) in [
        (&[0][..], vec![&first, &withdrawn]),
        (&[0, 1], vec![&flight]),
        (&[0, 2], vec![&revised]),
    ] {
        let reference = clean_import(keys).await?;
        for window in SITE.windows()? {
            for layer in [HEIGHT, WINNER] {
                let expected = reference.read(layer, window).await?;
                for id in &ids {
                    let actual = site.world.read_at(id, layer, window).await?;
                    assert_eq!(actual.len(), 40);
                    for (i, (&a, &b)) in actual.iter().zip(&expected).enumerate() {
                        assert!(
                            a == b || (a.is_nan() && b.is_nan()),
                            "{id} {window:?} {layer} {i}"
                        );
                    }
                }
            }
        }
    }

    for (id, height, flight, revision) in [
        (&first, 33., "west", 1),
        (&flight, 55., "east", 1),
        (&revised, 51., "east", 2),
        (&withdrawn, 33., "west", 1),
    ] {
        let (z, source) = site.winner_at(id, 833_975., 75.).await?.unwrap();
        assert_eq!(
            (z, source.flight, source.revision),
            (height, flight, revision)
        );
    }
    // Same height but a new winner, then a real zero, a fallback and a gap.
    assert_eq!(
        site.winner_at(&flight, 833_975., 85.)
            .await?
            .unwrap()
            .1
            .flight,
        "east"
    );
    assert_eq!(
        site.winner_at(&revised, 833_985., 85.).await?.unwrap().0,
        0.
    );
    assert_eq!(
        site.winner_at(&revised, 833_985., 75.).await?.unwrap().0,
        34.
    );
    assert!(site.winner_at(&revised, 834_015., 85.).await?.is_none());
    Ok(())
}

#[test]
fn plan_limits_reads_and_rejects_invalid_inputs() -> Result<()> {
    for (next, reads) in [(&[0, 2][..], 2), (&[0], 1)] {
        let blocks = plan(ARCHIVE, &[0, 1], next)?;
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].area.windows()?, ARCHIVE[1].area.windows()?);
        assert_eq!(blocks[0].source_reads, reads);
    }
    let mut catalog = ARCHIVE.to_vec();
    catalog[0].priority = catalog[1].priority;
    assert!(plan(&catalog, &[], &[0, 1]).is_err());
    catalog[0].samples = &[];
    assert!(plan(&catalog, &[0, 1], &[0]).is_err());
    Ok(())
}

#[tokio::test]
async fn errors_cannot_leave_height_ahead_of_provenance() -> Result<()> {
    let mut site = Mosaic::new().await?;
    let id = site.publish(&[0]).await?;
    assert!(site.publish(&[1, 2]).await.is_err());
    assert!(site.publish(&[0, 99]).await.is_err());
    let window = ARCHIVE[0].area.windows()?[0];
    // Fail the second patch after staging valid elevation data. UInt8
    // reserves 255 for missing cells and requires NaN to clear them.
    let broken = [
        Patch {
            layer: HEIGHT,
            window,
            values: &[999.; 24],
        },
        Patch {
            layer: WINNER,
            window,
            values: &[255.; 24],
        },
    ];
    assert!(matches!(
        site.world.update(&broken).await,
        Err(grid62::Error::InvalidValue { .. })
    ));
    assert_eq!(site.world.latest().await?, id);
    assert_eq!(site.active, [0]);
    Ok(())
}
