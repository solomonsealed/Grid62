//! WGS 84 site and observation masks. Inputs must be simple polygons with valid holes.
//! Check coordinates and ring structure here, leaving topology repair to GIS tools.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;

use crate::Result;

type Point = [f64; 2];
type Ring = Vec<Point>;
type Polygon = Vec<Ring>;

pub(super) struct Site {
    pub(super) id: Value,
    parts: Vec<Polygon>,
}

impl Site {
    pub(super) fn vertices(&self) -> usize {
        self.parts.iter().flatten().map(Vec::len).sum()
    }

    pub(super) fn contains(&self, lon: f64, lat: f64) -> bool {
        // A shared edge belongs to both sites, but a centre in more than
        // one part of the same feature still contributes only once.
        self.parts.iter().any(|part| {
            covers(&part[0], lon, lat) && !part[1..].iter().any(|hole| covers(hole, lon, lat))
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Sites,
    Footprint,
}

pub(super) fn parse(bytes: &[u8], kind: Kind) -> Result<Vec<Site>> {
    let input: Value = serde_json::from_slice(bytes)?;
    let features = match input["type"].as_str() {
        Some("FeatureCollection") => nonempty(&input["features"])?,
        Some("Feature") if kind == Kind::Footprint => std::slice::from_ref(&input),
        Some("Polygon" | "MultiPolygon") if kind == Kind::Footprint => {
            return Ok(vec![Site {
                id: Value::Null,
                parts: parts(&input)?,
            }]);
        }
        _ if kind == Kind::Sites => return Err("expected a GeoJSON FeatureCollection".into()),
        _ => {
            return Err(
                "expected a GeoJSON Polygon, MultiPolygon, Feature or FeatureCollection".into(),
            );
        }
    };
    if input.get("crs").is_some() {
        return Err(CRS_ERROR.into());
    }
    let mut ids = BTreeSet::new();
    let mut sites = Vec::new();
    for feature in features {
        if feature.get("crs").is_some() {
            return Err(CRS_ERROR.into());
        }
        if feature["type"] != "Feature" {
            return Err("expected a GeoJSON Feature".into());
        }
        let id = &feature["id"];
        if kind == Kind::Sites {
            if !(id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| !s.trim().is_empty())) {
                return Err("each GeoJSON Feature needs a nonempty string or integer id".into());
            }
            if !ids.insert(id.to_string()) {
                return Err(format!("duplicate site id {id}").into());
            }
        }
        sites.push(Site {
            id: id.clone(),
            parts: parts(&feature["geometry"])?,
        });
    }
    Ok(sites)
}

const CRS_ERROR: &str = "supply WGS 84 longitude and latitude without a legacy crs member";

fn parts(shape: &Value) -> Result<Vec<Polygon>> {
    if shape.get("crs").is_some() {
        return Err(CRS_ERROR.into());
    }
    let coords = &shape["coordinates"];
    match shape["type"].as_str() {
        Some("Polygon") => Ok(vec![polygon(coords)?]),
        Some("MultiPolygon") => nonempty(coords)?.iter().map(polygon).collect(),
        _ => Err("expected a Polygon or MultiPolygon".into()),
    }
}

fn nonempty(value: &Value) -> Result<&[Value]> {
    match value.as_array() {
        Some(values) if !values.is_empty() => Ok(values),
        _ => Err("expected a nonempty GeoJSON array of features or coordinates".into()),
    }
}

fn polygon(value: &Value) -> Result<Polygon> {
    nonempty(value)?.iter().map(ring).collect()
}

// Put the vertices and each tested centre on the same turn as the first
// vertex. A site from 179° to -179° spans two degrees, even with a hole
// whose first vertex lies on the other side of the date line.
fn unwrap_lon(lon: f64, anchor: f64) -> f64 {
    lon + 360. * ((anchor - lon) / 360.).round()
}

fn ring(value: &Value) -> Result<Ring> {
    let mut points =
        Ring::deserialize(value).map_err(|_| "expected an array of [longitude, latitude] pairs")?;
    if points.len() < 4 || points.first() != points.last() {
        return Err("each ring must be closed and include at least four positions".into());
    }
    let [x0, y0] = points[0];
    let (mut west, mut east) = (x0, x0);
    for [lon, lat] in &mut points {
        if !(-180.0..=180.).contains(lon) || !(-90.0..=90.).contains(lat) {
            return Err("invalid WGS 84 longitude or latitude".into());
        }
        *lon = unwrap_lon(*lon, x0);
        west = west.min(*lon);
        east = east.max(*lon);
    }
    if east - west >= 180. {
        return Err("site rings must span less than 180 degrees of longitude".into());
    }
    // Translate to the first vertex so small surveys far from (0, 0)
    // retain precision. Accept either winding order.
    let twice_area: f64 = points
        .windows(2)
        .map(|edge| {
            let [[x, y], [u, v]] = [edge[0], edge[1]];
            (x - x0) * (v - y0) - (u - x0) * (y - y0)
        })
        .sum();
    if twice_area == 0. {
        return Err("site ring has zero area".into());
    }
    Ok(points)
}

// Treat points within 1e-10 degrees of a segment as on its boundary.
// This absorbs numerical noise from the inverse UTM transform.
fn covers(ring: &[Point], lon: f64, lat: f64) -> bool {
    const EPS: f64 = 1e-10;
    let x = unwrap_lon(lon, ring[0][0]);
    let mut inside = false;
    for edge in ring.windows(2) {
        let [[a, b], [c, d]] = [edge[0], edge[1]];
        if lat < b.min(d) - EPS || lat > b.max(d) + EPS {
            continue;
        }
        let (dx, dy) = (c - a, d - b);
        let len2 = dx * dx + dy * dy;
        if len2 == 0. {
            continue;
        }
        let (px, py) = (x - a, lat - b);
        let t = ((px * dx + py * dy) / len2).clamp(0., 1.);
        if (px - t * dx).powi(2) + (py - t * dy).powi(2) <= EPS * EPS {
            return true;
        }
        // Use a half-open latitude interval to count vertex crossings once.
        if (b > lat) != (d > lat) && px < py * dx / dy {
            inside = !inside;
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feature(id: Value, kind: &str, coords: Value) -> Value {
        json!({
            "type":"Feature", "id": id, "properties": null,
            "geometry": {"type":kind, "coordinates":coords}
        })
    }

    fn collection(features: Value) -> Result<Vec<Site>> {
        parse(
            &serde_json::to_vec(&json!({"type":"FeatureCollection", "features":features}))?,
            Kind::Sites,
        )
    }

    #[test]
    fn include_exterior_ties_and_exclude_hole_ties() -> Result<()> {
        let site = feature(
            json!("pit"),
            "Polygon",
            json!([
                [[11, 0], [13, 0], [13, 2], [11, 2], [11, 0]],
                [[12, 0.5], [12.5, 1], [12, 1.5], [11.5, 1], [12, 0.5]]
            ]),
        );
        let sites = collection(json!([site]))?;
        let pit = &sites[0];
        assert_eq!(pit.id, "pit");
        assert_eq!(pit.vertices(), 10);
        assert!(pit.contains(11., 0.));
        assert!(pit.contains(12., 2.));
        assert!(pit.contains(11.25, 1.));
        assert!(!pit.contains(12., 1.));
        assert!(!pit.contains(11.75, 0.75));
        assert!(!pit.contains(11.5, 1.));
        assert!(!pit.contains(11. - 1e-8, 1.));
        Ok(())
    }

    #[test]
    fn disjoint_parts_and_hole_across_the_date_line() -> Result<()> {
        let area = feature(
            json!(42),
            "MultiPolygon",
            json!([
                [
                    [[179, -1], [-179, -1], [-179, 1], [179, 1], [179, -1]],
                    [
                        [-179.5, 0],
                        [179.5, 0],
                        [179.5, 0.5],
                        [-179.5, 0.5],
                        [-179.5, 0]
                    ]
                ],
                [[[11, 0], [13, 0], [12, 2], [11, 0]]]
            ]),
        );
        let sites = collection(json!([area]))?;
        let site = &sites[0];
        assert_eq!(site.id, 42);
        for x in [-180., -179.9, 179.9, 180.] {
            assert!(site.contains(x, -0.5));
            assert!(!site.contains(x, 0.25));
        }
        assert!(!site.contains(0., -0.5));
        assert!(site.contains(12., 0.5));
        Ok(())
    }

    #[test]
    fn reject_ambiguous_ids_and_malformed_geometry() {
        let good = feature(
            json!("pit"),
            "Polygon",
            json!([[[0, 0], [1, 0], [0, 1], [0, 0]]]),
        );
        assert!(collection(json!([good, good])).is_err());
        for bad_id in [json!(null), json!(" "), json!(1.5)] {
            let mut bad = good.clone();
            bad["id"] = bad_id;
            assert!(collection(json!([bad])).is_err());
        }
        let mut projected = good.clone();
        projected["geometry"]["crs"] = json!({"name":"EPSG:3857"});
        assert!(collection(json!([projected])).is_err());
        for coords in [
            json!([]),
            json!([[]]),
            json!([[[0, 0], [1, 0], [0, 1], [1, 1]]]),
            json!([[[0, 0], [1, 1], [2, 2], [0, 0]]]),
            json!([[[0, 0], [180, 0], [0, 1], [0, 0]]]),
            json!([[[0, 0], [1, 0], [0, 91], [0, 0]]]),
            json!([[[0, 0], [1, 0, 1], [0, 1], [0, 0]]]),
        ] {
            let bad = feature(json!(0), "Polygon", coords);
            assert!(collection(json!([bad])).is_err());
        }
    }
}
