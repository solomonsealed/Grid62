//! XYZ tile edges, wrapping and immutable rendering.

use grid62::{
    Error,
    Level::{Cm10, Km1, M1, M2, M5, M10, M50, M100, M200, M500},
    Reduction, Window, World, XyzTile, Zone, icechunk,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> Result<World> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    Ok(World::create(repo).await?)
}

#[test]
fn clips_at_mercator_limits_and_wraps_only_columns() -> Result<()> {
    let [west, south, east, north] = XyzTile::new(0, 0, 0)?.bounds();
    assert!((east - 20_037_508.342_789_244).abs() < 1e-8);
    assert_eq!([west, south, north], [-east, -east, east]);
    let lat = (north / 6_378_137.).sinh().atan().to_degrees();
    assert!((lat - 85.051_128_779_806_6).abs() < 1e-12);

    assert_eq!(XyzTile::new(2, -1, 0)?, XyzTile::new(2, 3, 0)?);
    assert_eq!(XyzTile::new(2, 8, 3)?, XyzTile::new(2, 0, 3)?);
    let last = (1 << 24) - 1;
    let edge = XyzTile::new(24, last, last)?;
    assert_eq!(edge.bounds()[2], east);
    assert!(edge.grid()?.transform()[0] > 0.);
    for (zoom, y) in [(0, -1), (2, 4), (25, 0), (255, 0)] {
        assert!(matches!(
            XyzTile::new(zoom, 0, y),
            Err(Error::InvalidTile { .. })
        ));
    }
    Ok(())
}

#[test]
fn adjacent_centres_are_one_pixel_apart_across_both_axes() -> Result<()> {
    let tile = XyzTile::new(10, 511, 511)?;
    let east = XyzTile::new(10, 512, 511)?;
    let south = XyzTile::new(10, 511, 512)?;
    assert_eq!(tile.bounds()[2], east.bounds()[0]);
    assert_eq!(tile.bounds()[1], south.bounds()[3]);
    let grid = tile.grid()?;
    assert_eq!(grid.shape(), [256; 2]);
    assert_eq!(grid.epsg(), 3857);
    let [dx, _, x, _, dy, y] = grid.transform();
    let [ex, _, x0, _, _, _] = east.grid()?.transform();
    let [_, _, _, _, sy, y0] = south.grid()?.transform();
    // At the intersection of the equator and prime meridian the four
    // nearest centres are ±76.437028285 m in each projected coordinate.
    let half = 76.437_028_285;
    assert!((x + 255.5 * dx + half).abs() < 1e-8);
    assert!((y + 255.5 * dy - half).abs() < 1e-8);
    assert!((x0 + 0.5 * ex - half).abs() < 1e-8);
    assert!((y0 + 0.5 * sy + half).abs() < 1e-8);
    Ok(())
}

#[test]
fn overview_levels_follow_the_zoom_and_latitude() -> Result<()> {
    // Tiles around 47.6713°N, 122.3073°W. Pixel widths are the Web Mercator
    // step times the cosine of the latitude at the middle of each tile.
    for (zoom, x, y, level) in [
        (5, 5, 11, Some(Km1)),       // 3,454 m
        (7, 20, 44, Some(M500)),     // 819 m
        (8, 41, 89, Some(M100)),     // 413 m
        (10, 164, 357, Some(M100)),  // 103 m
        (11, 328, 714, Some(M50)),   // 51 m
        (13, 1312, 2858, Some(M10)), // 12.9 m
        (14, 2625, 5717, Some(M5)),  // 6.4 m
        (15, 5251, 11435, None),     // 3.2 m
    ] {
        assert_eq!(
            XyzTile::new(zoom, x, y)?.overview_level(M1),
            level,
            "{zoom}"
        );
    }
    // At the same zoom, pixels are 153 m wide on the equator and 13 m at 85°.
    for (y, level) in [(512, M100), (0, M10), (1023, M10)] {
        assert_eq!(XyzTile::new(10, 512, y)?.overview_level(M1), Some(level));
    }
    // Only the levels that a rebuild stores for this native size qualify.
    let (world, near) = (XyzTile::new(0, 0, 0)?, XyzTile::new(14, 2625, 5717)?);
    assert_eq!(world.overview_level(M200), Some(Km1));
    assert_eq!(world.overview_level(Km1), None);
    assert_eq!(near.overview_level(M2), None);
    assert_eq!(near.overview_level(Cm10), Some(M5));
    Ok(())
}

fn palette(value: f32) -> [u8; 4] {
    assert!(!value.is_nan());
    [value as u8, 100, 200, 128]
}

#[tokio::test]
async fn date_line_keeps_snapshot_and_skips_stale_overviews() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", M500, "m").await?;
    // The last and first pixel across 180° lie at ±179.99931335°,
    // 0.00068665°N. UTM eastings are about 833902 m and 166098 m.
    let west = Window::new(Zone::new(60)?, M500, 18_798, 1466, 2, 2)?;
    let east = Window::new(Zone::new(1)?, M500, 18_799, 132, 1, 1)?;
    world.write("height", west, &[9.; 4]).await?;
    world.write("height", east, &[4.]).await?;
    let before = world.rebuild_overviews("height", Reduction::Mean).await?;
    let after = world.write("height", west, &[f32::NAN; 4]).await?;
    let left = XyzTile::new(10, -1, 511)?;
    let right = XyzTile::new(10, 1024, 511)?;
    let side = XyzTile::SIDE;
    for (tile, offset, value) in [(left, side * side - 1, 9.), (right, (side - 1) * side, 4.)] {
        let rgba = world
            .tile_rgba_at(&before, "height", M500, tile, palette)
            .await?;
        assert_eq!(rgba.len(), 256 * 256 * 4);
        assert_eq!(&rgba[0..4], &[0; 4]);
        assert_eq!(&rgba[offset * 4..offset * 4 + 4], &palette(value));
    }
    let cleared = world
        .tile_rgba_at(&after, "height", M500, left, palette)
        .await?;
    assert!(cleared.iter().all(|&byte| byte == 0));
    assert!(matches!(
        world
            .tile_rgba_at(&after, "height", Km1, left, palette)
            .await,
        Err(Error::NoLevel(_, Km1))
    ));
    Ok(())
}

#[tokio::test]
async fn first_and_last_rows_sample_inside_the_polar_caps() -> Result<()> {
    let world = world().await?;
    world.create_layer("height", Km1, "m").await?;
    // Inverse XYZ at 0.00068665°E and ±85.05106954° gives UPS easting
    // 2000006.59 m and northings 1450222.81 m (N), 2549777.19 m (S).
    for (zone, row, y, pixel_row) in [(61, 2549, 0, 0), (62, 1450, 1023, 255)] {
        let cell = Window::new(Zone::new(zone)?, Km1, row, 2000, 1, 1)?;
        let id = world.write("height", cell, &[1.]).await?;
        let tile = XyzTile::new(10, 512, y)?;
        let rgba = world
            .tile_rgba_at(&id, "height", Km1, tile, palette)
            .await?;
        let offset = pixel_row * XyzTile::SIDE * 4;
        assert_eq!(&rgba[offset..offset + 4], &palette(1.));
    }
    Ok(())
}
