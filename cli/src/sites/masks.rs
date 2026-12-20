//! A footprint restricts valid observations for one snapshot. Sites only
//! select which classified cells contribute to each work-area report.

use std::{fs::File, io::Write, path::Path};

use grid62::MosaicGrid;
use serde_json::{Value, json};

use super::{Boundaries, centres, geometry::Kind};
use crate::{Result, common::Comparison};

#[derive(Default)]
pub struct Masks {
    sites: Option<Boundaries>,
    before: Observation,
    after: Observation,
    points: Vec<(f64, f64)>,
}

impl Masks {
    pub fn read(mut options: &[&str], grid: &MosaicGrid) -> Result<Self> {
        let mut masks = Self::default();
        while let [flag, path, rest @ ..] = options {
            let (slot, kind) = match *flag {
                "--sites" => (&mut masks.sites, Kind::Sites),
                "--before-footprint" => (&mut masks.before.footprint, Kind::Footprint),
                "--after-footprint" => (&mut masks.after.footprint, Kind::Footprint),
                _ => return Err(crate::USAGE.into()),
            };
            if slot.is_some() {
                return Err(format!("duplicate option {flag}").into());
            }
            if path.starts_with("--") {
                return Err(format!("expected a GeoJSON path after {flag}").into());
            }
            *slot = Some(
                Boundaries::read(path, grid, kind)
                    .map_err(|error| format!("{flag} {path}: {error}"))?,
            );
            options = rest;
        }
        if !options.is_empty() {
            return Err(crate::USAGE.into());
        }
        if masks.sites.is_some() || masks.has_footprints() {
            masks.points = centres(grid)?;
        }
        Ok(masks)
    }

    pub fn has_footprints(&self) -> bool {
        self.before.footprint.is_some() || self.after.footprint.is_some()
    }

    pub fn filter(&mut self, index: usize, before: f32, after: f32) -> (f32, f32) {
        let point = self.points[index];
        (
            self.before.filter(before, point),
            self.after.filter(after, point),
        )
    }

    pub fn write(
        &self,
        dir: &Path,
        survey: &Comparison,
        threshold: f64,
        manifest: &mut Value,
    ) -> Result<()> {
        if self.has_footprints() {
            let files = manifest["files"]
                .as_array_mut()
                .ok_or("missing comparison file inventory")?;
            let area = survey.cell_area();
            let mut observations = Boundaries::policy();
            observations["overlap"] = json!("union all parts and features within each footprint");
            observations["valid"] = json!(
                "stored height inside the corresponding footprint, or any stored height if omitted"
            );
            observations["before"] =
                self.before
                    .save(dir, "before-footprint.geojson", files, area)?;
            observations["after"] = self
                .after
                .save(dir, "after-footprint.geojson", files, area)?;
            manifest["observations"] = observations;
        }
        if let Some(sites) = &self.sites {
            sites.write_sites(dir, survey, threshold, manifest, &self.points)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Observation {
    footprint: Option<Boundaries>,
    missing: usize,
    excluded: usize,
    observed: usize,
}

impl Observation {
    fn filter(&mut self, height: f32, (lon, lat): (f64, f64)) -> f32 {
        // Count missing stored data first so the categories never overlap.
        // Infinite values still reach the survey's normal validation.
        if height.is_nan() {
            self.missing += 1;
        } else if height.is_finite()
            && self
                .footprint
                .as_ref()
                .is_some_and(|mask| !mask.sites.iter().any(|part| part.contains(lon, lat)))
        {
            self.excluded += 1;
            return f32::NAN;
        } else {
            self.observed += 1;
        }
        height
    }

    fn save(&self, dir: &Path, name: &str, files: &mut Vec<Value>, area: f64) -> Result<Value> {
        if let Some(mask) = &self.footprint {
            File::create_new(dir.join(name))?.write_all(&mask.input)?;
            files.push(json!(name));
        }
        Ok(json!({
            "footprint": self.footprint.as_ref().map(|_| name),
            "stored_missing_cells": self.missing, "stored_missing_area_m2": self.missing as f64 * area,
            "excluded_stored_cells": self.excluded, "excluded_stored_area_m2": self.excluded as f64 * area,
            "observed_cells": self.observed, "observed_area_m2": self.observed as f64 * area
        }))
    }
}
