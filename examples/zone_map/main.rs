//! Draw Grid62's primary zones over Natural Earth 1:110m land polygons.
//! To regenerate the README map from the repository root, run
//!
//! ```sh
//! curl -fsSL https://raw.githubusercontent.com/nvkelso/natural-earth-vector/v5.1.2/geojson/ne_110m_land.geojson -o /tmp/ne_110m_land.geojson
//! cargo run --locked --example zone_map < /tmp/ne_110m_land.geojson > docs/zones.svg
//! ```

use std::error::Error;
use std::fmt::Write;
use std::io;

use grid62::Zone;
use serde_json::Value;

const NORTH: f64 = 84.0;
const SOUTH: f64 = -80.0;

// Eckert III, scaled to four SVG units per degree along the equator.
// Each meridian is a half ellipse with radii 2|longitude| and 360.
fn project(lon: f64, lat: f64) -> (f64, f64) {
    let width = 1.0 + (1.0 - (lat / 90.0).powi(2)).sqrt();
    (800.0 + 2.0 * lon * width, 428.0 - 4.0 * lat)
}

fn land() -> Result<String, Box<dyn Error>> {
    let data: Value = serde_json::from_reader(io::stdin().lock())?;
    let features = data["features"]
        .as_array()
        .ok_or("expected GeoJSON features")?;
    let mut path = String::new();
    for feature in features {
        let geometry = &feature["geometry"];
        if geometry["type"] != "Polygon" {
            return Err("expected Natural Earth land polygons".into());
        }
        for ring in geometry["coordinates"]
            .as_array()
            .ok_or("missing polygon")?
        {
            let mut command = 'M';
            for point in ring.as_array().ok_or("missing ring")? {
                let lon = point[0].as_f64().ok_or("missing longitude")?;
                let lat = point[1].as_f64().ok_or("missing latitude")?;
                let (x, y) = project(lon, lat);
                write!(path, "{command}{x:.1},{y:.1}")?;
                command = ' ';
            }
            path.push_str("Z\n");
        }
    }
    Ok(path)
}

fn main() -> Result<(), Box<dyn Error>> {
    let (lon, lat) = (-122.3075, 47.657); // Centre of the Seattle example
    let example = Zone::at(lon, lat)?;
    let (x, y) = project(lon, lat);
    let north = Zone::at(0.0, NORTH)?;
    let south = Zone::at(0.0, SOUTH.next_down())?;
    let (_, top) = project(0.0, NORTH);
    let (_, bottom) = project(0.0, SOUTH);

    let mut strips = String::new();
    let mut labels = String::new();
    for west in (-180_i32..180).step_by(6) {
        let east = west + 6;
        let centre = f64::from(west + 3);
        let zone = Zone::at(centre, 0.0)?;
        // Verify the primary zone on both sides of each boundary.
        for lon in [f64::from(west), f64::from(east) - 1e-8] {
            assert_eq!(Zone::at(lon, NORTH)?, north);
            assert_eq!(Zone::at(lon, NORTH.next_down())?, zone);
            assert_eq!(Zone::at(lon, SOUTH)?, zone);
            assert_eq!(Zone::at(lon, SOUTH.next_down())?, south);
        }

        // Trace the west meridian southwards and the east one northwards.
        // SVG treats the zero-radius arc at Greenwich as a straight line.
        let start = 800 + 2 * west;
        let west_rx = 2 * west.abs();
        let east_rx = 2 * east.abs();
        let down = u8::from(west > 0);
        let up = u8::from(east < 0);
        let even = zone.id().is_multiple_of(2);
        let (shade, color) = if zone == example {
            ("url(#highlight)", "#bbff63")
        } else if even {
            ("#80fffb14", "#88e2f4")
        } else {
            ("none", "#e3faff")
        };
        writeln!(
            strips,
            r#"<path id="zone-{zone}" fill="{shade}" d="M{start} 68a{west_rx} 360 0 0 {down} 0 720h12a{east_rx} 360 0 0 {up} 0 -720Z"/>"#
        )?;
        let (cx, _) = project(centre, 0.0);
        let dy = if even { 11 } else { -11 };
        writeln!(
            labels,
            r#"<text x="{cx}" y="{dy}" fill="{color}">{zone}</text>"#
        )?;
    }

    let mut ticks = String::new();
    for lat in (-80..=80).step_by(5) {
        let (left, y) = project(-180.0, f64::from(lat));
        let (right, _) = project(180.0, f64::from(lat));
        let length = if lat % 30 == 0 {
            16
        } else if lat % 10 == 0 {
            9
        } else {
            5
        };
        write!(ticks, "M{left:.2} {y}h-{length}M{right:.2} {y}h{length}")?;
    }

    print!(
        include_str!("map.svg.in"),
        land = land()?,
        strips = strips,
        labels = labels,
        ticks = ticks,
        x = x,
        y = y,
        example = example,
        north = north.id(),
        south = south.id(),
        top = top,
        bottom = bottom,
        height = bottom - top,
        north_lat = NORTH,
        south_lat = -SOUTH,
    );
    Ok(())
}
