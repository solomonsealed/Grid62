//! A footprint restricts valid observations for one snapshot. Sites only
//! select which classified cells contribute to each work-area report.

use std::{fs::File, io::Write, path::Path};

use grid62::MosaicGrid;
use serde_json::{Value, json};

use super::{Boundaries, Summary, geometry::Kind};
use crate::{Result, common::Cell};

#[derive(Default)]
pub struct Masks {
    sites: Option<Boundaries>,
    // One for each site.
    summaries: Vec<Summary>,
    before: Observation,
    after: Observation,
}

impl Masks {
    pub fn load(&mut self, flag: &str, path: &str, grid: &MosaicGrid) -> Result<()> {
        let (slot, kind) = match flag {
            "--sites" => (&mut self.sites, Kind::Sites),
            "--before-footprint" => (&mut self.before.footprint, Kind::Footprint),
            "--after-footprint" => (&mut self.after.footprint, Kind::Footprint),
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
        let sites = self.sites.as_ref().map_or(0, |mask| mask.sites.len());
        self.summaries = vec![Summary::new(); sites];
        Ok(())
    }

    pub fn has_footprints(&self) -> bool {
        self.before.footprint.is_some() || self.after.footprint.is_some()
    }

    /// Number of stored heights outside the footprint, for `before` and `after`.
    pub fn excluded(&self) -> [usize; 2] {
        [self.before.excluded, self.after.excluded]
    }

    pub fn filter(&mut self, point: (f64, f64), before: f32, after: f32) -> (f32, f32) {
        if !self.has_footprints() {
            return (before, after);
        }
        (
            self.before.filter(before, point),
            self.after.filter(after, point),
        )
    }

    /// Count a classified cell in each site that contains its centre.
    pub fn count(
        &mut self,
        (lon, lat): (f64, f64),
        cell: Cell,
        area: f64,
        threshold: f64,
    ) -> Result<()> {
        let sites = self.sites.iter().flat_map(|mask| &mask.sites);
        for (site, summary) in sites.zip(&mut self.summaries) {
            if site.contains(lon, lat) {
                summary.add(cell, area, threshold)?;
            }
        }
        Ok(())
    }

    pub fn write(&self, dir: &Path, area: f64, threshold: f64, manifest: &mut Value) -> Result<()> {
        if self.has_footprints() {
            let files = manifest["files"]
                .as_array_mut()
                .ok_or("missing comparison file inventory")?;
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
            sites.write_sites(dir, area, threshold, manifest, &self.summaries)?;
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
