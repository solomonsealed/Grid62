//! Project WGS 84 vertices in the coordinates of one selected window.

use grid62::{GridError, Level, Projector, Window, Zone};

#[test]
fn point_windows_follow_primary_zone_boundaries() -> Result<(), GridError> {
    let level = Level::Km1;
    // Exactly 12°E belongs to zone 33, even though zone 32 covers the point.
    assert_eq!(
        Window::at_point(12., 60., level)?,
        Window::new(Zone::new(33)?, level, 2744, 232, 1, 1)?
    );
    for lon in [-180., 180., 540.] {
        assert_eq!(
            Window::at_point(lon, 0.0005, level)?,
            Window::new(Zone::new(1)?, level, 9399, 66, 1, 1)?
        );
    }
    for (lat, zone) in [(90., 61), (84., 61), (-80., 31), (-90., 62)] {
        assert_eq!(Window::at_point(0., lat, level)?.zone().id(), zone);
    }
    for (lon, lat) in [(0., 90.01), (f64::NAN, 0.), (0., f64::INFINITY)] {
        assert!(matches!(
            Window::at_point(lon, lat, level),
            Err(GridError::InvalidPoint)
        ));
    }
    Ok(())
}

#[test]
fn polyline_stays_in_the_selected_zone_across_the_overlap() -> Result<(), GridError> {
    let window = Window::around([11.98, 59.99, 12.01, 60.01])?;
    assert_eq!(window.zone().id(), 32);
    assert_eq!(Zone::at(12.01, 60.)?.id(), 33);
    let projector: Projector = window.zone().projector()?;
    // proj -f '%.6f' +proj=utm +zone=32 +datum=WGS84
    for (lon, easting, northing) in [
        (11.99, 666_737.425_446, 6_655_180.227_625),
        (12.00, 667_294.821_124, 6_655_205.483_635),
        (12.01, 667_852.214_251, 6_655_230.824_010),
    ] {
        let (x, y) = projector.project(lon, 60.)?;
        assert!((x - easting).hypot(y - northing) < 0.001);
    }
    Ok(())
}

#[test]
fn projected_metres_and_inverse_match_proj_controls() -> Result<(), GridError> {
    // proj -f '%.6f' +datum=WGS84 with +proj=utm +zone=57 (signed northing),
    // +proj=ups, and +proj=ups +south, respectively.
    for (id, lon, lat, x, y) in [
        (57, 157.25, -20.25, 317_209.827_740, -2_240_113.097_822),
        (61, 12.25, 85.05, 2_116_675.684_434, 1_462_624.379_665),
        (62, -47.5, -83.25, 1_446_862.339_260, 2_506_857.282_059),
    ] {
        let projector = Zone::new(id)?.projector()?;
        let (easting, northing) = projector.project(lon, lat)?;
        assert!((easting - x).hypot(northing - y) < 0.001);
        let (longitude, latitude) = projector.unproject(x, y)?;
        assert!((longitude - lon).abs() < 1e-8);
        assert!((latitude - lat).abs() < 1e-8);
    }
    Ok(())
}

#[test]
fn longitude_wraps_on_both_sides_of_the_date_line() -> Result<(), GridError> {
    let projector = Zone::new(1)?.projector()?;
    let point = projector.project(-180., 0.)?;
    assert_eq!(projector.project(180., 0.)?, point);
    assert_eq!(projector.project(540., 0.)?, point);
    let (x, y) = projector.project(179.99, 1.)?;
    let (lon, lat) = projector.unproject(x, y)?;
    assert!((lon - 179.99).abs() < 1e-8 && (lat - 1.).abs() < 1e-8);
    Ok(())
}

#[test]
fn invalid_coordinates_are_rejected() -> Result<(), GridError> {
    let projector = Zone::new(31)?.projector()?;
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for result in [
            projector.project(bad, 0.),
            projector.project(0., bad),
            projector.unproject(bad, 0.),
            projector.unproject(0., bad),
        ] {
            assert!(matches!(result, Err(GridError::InvalidPoint)));
        }
    }
    for lat in [-90.01, 90.01] {
        assert!(matches!(
            projector.project(0., lat),
            Err(GridError::InvalidPoint)
        ));
    }
    Ok(())
}
