//! Projected source addressing. The geographic envelope only selects candidate
//! cells. A pixel lookup always tests the original UTM rectangle.

use proj4rs::{Proj, adaptors::transform_xy};

use super::{GeoTiffError, Unsupported};
use crate::grid::wrap;

#[derive(Debug)]
pub(super) struct Utm {
    pub(super) zone: u8,
    // Added to Grid62's signed northings to give those in the file.
    pub(super) false_northing: f64,
    geographic: Proj,
    projected: Proj,
}

impl Utm {
    pub(super) fn new(
        epsg: u16,
        [west, south, east, north]: [f64; 4],
    ) -> Result<(Self, [f64; 4]), GeoTiffError> {
        let zone = epsg % 100;
        let southern = epsg >= 32701;
        let valid_northing = if southern {
            1_000_000.0..=10_000_000.0
        } else {
            0.0..=9_400_000.0
        };
        if west < 100_000.
            || east > 900_000.
            || !valid_northing.contains(&south)
            || !valid_northing.contains(&north)
        {
            return Err(Unsupported(
                "expected UTM eastings within 100000..900000 m and northings in the declared hemisphere",
            ));
        }

        let hemisphere = if southern { " +south" } else { "" };
        let projected =
            Proj::from_proj_string(&format!("+proj=utm +zone={zone}{hemisphere} +datum=WGS84"))?;
        let geographic = Proj::from_proj_string("+proj=longlat +datum=WGS84")?;

        // For a single hemisphere in the UTM domain, longitude extrema are
        // at the corners. The most poleward latitude can lie between them,
        // where a horizontal edge crosses the central meridian. Unwrap
        // around that meridian before taking extrema in zones 1 and 60.
        let meridian = 6. * f64::from(zone) - 183.;
        let (mut w, mut s, mut e, mut n) = (f64::INFINITY, 90_f64, f64::NEG_INFINITY, -90_f64);
        for x in [west, east, 500_000_f64.clamp(west, east)] {
            for y in [south, north] {
                let (lon, lat) = transform_xy(&projected, &geographic, x, y)?;
                let lon = meridian + wrap(lon.to_degrees() - meridian);
                let lat = lat.to_degrees();
                if !lon.is_finite() || !(-80.0..=84.0).contains(&lat) {
                    return Err(Unsupported("UTM image extends outside 80°S to 84°N"));
                }
                w = w.min(lon);
                e = e.max(lon);
                s = s.min(lat);
                n = n.max(lat);
            }
        }
        // Round the candidate envelope outward, never the actual footprint.
        const PAD: f64 = 1e-10;
        Ok((
            Self {
                zone: zone as u8,
                false_northing: if southern { 10_000_000. } else { 0. },
                geographic,
                projected,
            },
            [wrap(w - PAD), s - PAD, wrap(e + PAD), n + PAD],
        ))
    }

    pub(super) fn xy(&self, lon: f64, lat: f64) -> Result<(f64, f64), GeoTiffError> {
        count!(projections);
        Ok(transform_xy(
            &self.geographic,
            &self.projected,
            wrap(lon).to_radians(),
            lat.to_radians(),
        )?)
    }
}

// A projected point on a pixel edge may be a few nanometres to either
// side after a UTM → geographic → UTM round trip. Resolve these ties at
// the edge so that the eastern / southern pixel owns the point.
pub(super) fn index(distance: f64, step: f64) -> f64 {
    let index = distance / step;
    let nearest = index.round();
    if (index - nearest).abs() <= (1e-7 / step.abs()).min(1e-4) {
        nearest
    } else {
        index
    }
}
