//! Product definitions, native dependencies and rendering.

use std::{collections::BTreeSet, f64::consts::PI};

use grid62::{MosaicGrid, SnapshotId, Window, World, XyzTile};
use serde_json::{Value, json};

use super::{LAYER, NATIVE, Result};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Style {
    Height,
    Relief,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Product {
    z: u8,
    x: u32,
    y: u32,
    style: Style,
}

pub(super) fn manifest() -> BTreeSet<Product> {
    use Style::{Height, Relief};
    // The east tile belongs to two collections. Schedule each product once.
    [
        (1023, Height),
        (0, Height),
        (0, Relief),
        (511, Height),
        (512, Height),
        (768, Height),
        (256, Height),
        (0, Relief),
    ]
    .into_iter()
    .map(|(x, style)| Product {
        z: 10,
        x,
        y: 511,
        style,
    })
    .collect()
}

impl Product {
    fn tile(self) -> Result<XyzTile> {
        Ok(XyzTile::new(self.z, self.x.into(), self.y.into())?)
    }

    pub(super) fn id(self) -> String {
        let style = match self.style {
            Style::Height => "height",
            Style::Relief => "relief",
        };
        format!("{style}/{}/{}/{}", self.z, self.x, self.y)
    }

    fn radius(self) -> usize {
        match self.style {
            Style::Height => 0,
            Style::Relief => 1,
        }
    }

    pub(super) fn description(self) -> Result<Value> {
        Ok(json!({
            "xyz": [self.z, self.x, self.y], "epsg": 3857,
            "bounds": self.tile()?.bounds(), "radius_px": self.radius(),
        }))
    }

    // Include all input pixels, even the neighbours outside the published tile.
    fn grid(self) -> Result<MosaicGrid> {
        let mut transform = self.tile()?.grid()?.transform();
        let radius = self.radius();
        transform[2] -= radius as f64 * transform[0];
        transform[5] -= radius as f64 * transform[4];
        Ok(MosaicGrid::new(
            3857,
            transform,
            [XyzTile::SIDE + 2 * radius; 2],
        )?)
    }

    // Inverse XYZ maps edges to meridians and parallels. Split by *primary*
    // strip even when a single zone could cover the whole box via its overlap.
    fn dependencies(self) -> Result<Vec<Window>> {
        let count = f64::from(1_u32 << self.z);
        let pad = self.radius() as f64 / XyzTile::SIDE as f64;
        let lat = |y: f64| (PI * (1. - 2. * y / count)).sinh().atan().to_degrees();
        let south = lat(f64::from(self.y) + 1. + pad);
        let north = lat(f64::from(self.y) - pad);
        if south <= -80. || north >= 84. {
            return Err("outside the UTM-only dependency index".into());
        }

        // Keep longitudes continuous across ±180. Window::at_level wraps each
        // piece individually, so a halo can depend on both zones 60 and 1.
        let lon = |x: f64| 360. * x / count - 180.;
        let mut west = lon(f64::from(self.x) - pad);
        let east = lon(f64::from(self.x) + 1. + pad);
        let mut windows = Vec::new();
        while west < east {
            let edge = (6. * ((west / 6.).floor() + 1.)).min(east);
            windows.push(Window::at_level([west, south, edge, north], NATIVE)?);
            west = edge;
        }
        Ok(windows)
    }

    // None is the only reason to skip. Unavailable dependencies fail open
    // to a render, never to reusing a potentially out-of-date cached image.
    pub(super) fn candidate(self, touched: Option<&[Window]>) -> Option<String> {
        let Some(touched) = touched else {
            return Some("full refresh".into());
        };
        let Ok(inputs) = self.dependencies() else {
            return Some("unindexed footprint".into());
        };
        let hits = touched
            .iter()
            .filter(|chunk| inputs.iter().any(|w| intersects(*w, **chunk)))
            .count();
        (hits > 0).then(|| format!("sampling footprint intersects {hits} native chunk(s)"))
    }

    pub(super) async fn render(
        self,
        world: &World,
        id: &SnapshotId,
        bytes: &mut usize,
    ) -> Result<Vec<u8>> {
        let grid = self.grid()?;
        let values = world.mosaic_on_at(id, LAYER, NATIVE, &grid).await?;
        *bytes += std::mem::size_of_val(values.as_slice());

        let mut image = Vec::with_capacity(4 * XyzTile::SIDE.pow(2));
        let r = self.radius();
        let stride = grid.shape()[1];
        for row in r..stride - r {
            for col in r..stride - r {
                let centre = values[row * stride + col];
                if centre.is_nan() {
                    image.extend([0; 4]);
                    continue;
                }
                let value = match self.style {
                    Style::Height => centre,
                    Style::Relief => {
                        let mut low = centre;
                        let mut high = centre;
                        for y in row - r..=row + r {
                            for &z in &values[y * stride + col - r..=y * stride + col + r] {
                                low = low.min(z);
                                high = high.max(z);
                            }
                        }
                        high - low
                    }
                };
                let grey = value as u8;
                image.extend([grey, grey, grey, 255]);
            }
        }
        Ok(image)
    }
}

fn intersects(a: Window, b: Window) -> bool {
    a.zone() == b.zone()
        && a.level() == b.level()
        && a.row() < b.row() + b.rows()
        && b.row() < a.row() + a.rows()
        && a.col() < b.col() + b.cols()
        && b.col() < a.col() + a.cols()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radius_extends_across_the_date_line() -> Result<()> {
        let mut east = Product {
            z: 10,
            x: 0,
            y: 511,
            style: Style::Height,
        };
        let zones = |p: Product| -> Result<Vec<u8>> {
            Ok(p.dependencies()?.iter().map(|w| w.zone().id()).collect())
        };
        assert_eq!(zones(east)?, [1]);
        east.style = Style::Relief;
        assert_eq!(zones(east)?, [60, 1]);
        east.x = 1023;
        assert_eq!(zones(east)?, [60, 1]);
        Ok(())
    }

    #[test]
    fn unavailable_history_and_unindexed_grids_force_a_render() {
        let tile = Product {
            z: 10,
            x: 0,
            y: 511,
            style: Style::Height,
        };
        assert!(tile.candidate(None).is_some());
        assert!(tile.candidate(Some(&[])).is_none());
        assert!(Product { y: 0, ..tile }.candidate(Some(&[])).is_some());
    }
}
