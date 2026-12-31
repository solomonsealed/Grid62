//! Zarr v3 groups and arrays for layers and their overviews.

use icechunk::{Store, format::ByteRange};
use serde_json::{Value, json};

use crate::{
    DataType, Error, Level, Reduction, Result, SnapshotId, Window, Zone, chunks::SIDE,
    grid::OVERLAP_M, task::run,
};

fn grid() -> Value {
    json!({
        "version": 1,
        "ladder": Level::ALL.map(|level| level.to_string()),
        "chunk": SIDE, "overlap_m": OVERLAP_M,
        "frame": "WGS 84 (G2296), aligned with ITRF2020", "epoch": 2020.0
    })
}

async fn group(store: &Store, path: &str, attrs: Value) -> Result<()> {
    let key = if path.is_empty() {
        "zarr.json".to_owned()
    } else {
        format!("{path}/zarr.json")
    };
    let group = json!({"zarr_format": 3, "node_type": "group", "attributes": attrs});
    count!(metadata_writes);
    store.set(&key, group.to_string().into()).await?;
    Ok(())
}

pub(crate) async fn initialize(store: &Store) -> Result<()> {
    group(store, "", json!({"grid62:version": 1, "utm:grid": grid()})).await?;
    group(store, "layers", json!({})).await?;
    for id in 1..=62 {
        let zone = Zone::new(id)?;
        group(
            store,
            &zone.to_string(),
            json!({"proj:code": format!("EPSG:{}", zone.epsg())}),
        )
        .await?;
    }
    Ok(())
}

async fn metadata(store: &Store, key: &str) -> Result<Value> {
    count!(metadata_reads);
    let (store, key) = (store.clone(), key.to_owned());
    let bytes = run(async move { Ok(store.get(&key, &ByteRange::ALL).await?) }).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn is_v3_group(node: &Value) -> bool {
    node["zarr_format"] == 3 && node["node_type"] == "group"
}

// Check the pinned session, including when a caller has moved the branch.
pub(crate) async fn check_root(store: &Store) -> Result<()> {
    let root = metadata(store, "zarr.json").await?;
    let attrs = &root["attributes"];
    if !is_v3_group(&root) || attrs["grid62:version"] != 1 || attrs["utm:grid"] != grid() {
        return Err(Error::Incompatible("zarr.json".into()));
    }
    Ok(())
}

fn layer_key(name: &str) -> Result<String> {
    if name.is_empty()
        || name == "zarr.json"
        || name.starts_with("__")
        || name.bytes().all(|b| b == b'.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(Error::InvalidName(name.into()));
    }
    Ok(format!("layers/{name}/zarr.json"))
}

fn layer_metadata(name: &str, level: Level, units: &str, data_type: DataType) -> Value {
    json!({"utm:layer": {
        "name": name, "native": level.to_string(), "spatial_chunk": SIDE,
        "variables": [{"name": name, "data_type": data_type.name(), "units": units, "aggregate": "mean"}]
    }})
}

pub(crate) async fn create_layer(
    store: &Store,
    name: &str,
    level: Level,
    units: &str,
    data_type: DataType,
) -> Result<()> {
    if store.exists(&layer_key(name)?).await? {
        return Err(Error::AlreadyExists(name.into()));
    }
    let attrs = layer_metadata(name, level, units, data_type);
    group(store, &format!("layers/{name}"), attrs).await?;
    for id in 1..=62 {
        let zone = Zone::new(id)?;
        let path = format!("{zone}/{name}");
        let level_path = format!("{path}/{level}");
        let key = format!("{level_path}/{name}/zarr.json");
        // Icechunk allows child nodes without explicit parent groups. Check
        // each destination before a set can replace a pre-existing document.
        if store.exists(&format!("{path}/zarr.json")).await?
            || store.exists(&format!("{level_path}/zarr.json")).await?
            || store.exists(&key).await?
        {
            return Err(Error::AlreadyExists(name.into()));
        }
        group(store, &path, json!({})).await?;
        group(store, &level_path, json!({})).await?;
        let array = array_metadata(zone, level, units, data_type);
        count!(metadata_writes);
        store.set(&key, array.to_string().into()).await?;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct ArrayPath {
    pub key: String,
    pub data_type: DataType,
}

/// Checked catalog entry for a single native raster layer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayerInfo {
    /// Cell size of the native arrays in each projection.
    pub native: Level,
    /// Storage type of the native samples.
    pub data_type: DataType,
    /// Units declared by the layer, such as `"m"` or `"1"`.
    pub units: String,
}

pub(crate) async fn layer_info(store: &Store, name: &str) -> Result<LayerInfo> {
    let layer = layer(store, name).await?;
    Ok(LayerInfo {
        native: layer.native,
        data_type: layer.data_type,
        units: layer.units,
    })
}

#[derive(PartialEq)]
pub(crate) struct Layer<'a> {
    name: &'a str,
    pub native: Level,
    units: String,
    data_type: DataType,
}

pub(crate) async fn layer<'a>(store: &Store, name: &'a str) -> Result<Layer<'a>> {
    let key = layer_key(name)?;
    if !store.exists(&key).await? {
        return Err(Error::NoLayer(name.into()));
    }
    let info = metadata(store, &key).await?;
    let layer = &info["attributes"]["utm:layer"];
    let Some(level) = Level::ALL
        .into_iter()
        .find(|level| layer["native"] == level.to_string())
    else {
        return Err(Error::Incompatible(key));
    };
    let variable = &layer["variables"][0];
    let Some(units) = variable["units"].as_str() else {
        return Err(Error::Incompatible(key));
    };
    let Some(data_type) = variable["data_type"].as_str().and_then(DataType::from_name) else {
        return Err(Error::Incompatible(key));
    };
    if !is_v3_group(&info) || info["attributes"] != layer_metadata(name, level, units, data_type) {
        return Err(Error::Incompatible(key));
    }
    Ok(Layer {
        name,
        native: level,
        units: units.into(),
        data_type,
    })
}

// Keep native data and derived levels separate, especially on write.
pub(crate) async fn native_layer<'a>(
    store: &Store,
    name: &'a str,
    level: Level,
) -> Result<Layer<'a>> {
    let info = layer(store, name).await?;
    if level != info.native {
        return Err(Error::NoLevel(name.into(), level));
    }
    Ok(info)
}

pub(crate) async fn array_path(store: &Store, name: &str, window: Window) -> Result<ArrayPath> {
    let info = native_layer(store, name, window.level()).await?;
    info.array(store, window.zone(), info.native).await
}

impl Layer<'_> {
    pub fn path(&self, zone: Zone, level: Level) -> ArrayPath {
        ArrayPath {
            key: format!("{zone}/{}/{level}/{}", self.name, self.name),
            data_type: if level == self.native {
                self.data_type
            } else {
                DataType::Float32
            },
        }
    }

    pub async fn array(&self, store: &Store, zone: Zone, level: Level) -> Result<ArrayPath> {
        let path = self.path(zone, level);
        let key = format!("{}/zarr.json", path.key);
        if metadata(store, &key).await? != array_metadata(zone, level, &self.units, path.data_type)
        {
            return Err(Error::Incompatible(key));
        }
        Ok(path)
    }

    fn overview_key(&self, zone: Zone, level: Level) -> String {
        format!("{zone}/{}/{level}/zarr.json", self.name)
    }

    pub async fn provenance(
        &self,
        store: &Store,
        zone: Zone,
        level: Level,
    ) -> Result<(SnapshotId, Reduction)> {
        let key = self.overview_key(zone, level);
        if !self.native.overviews().any(|stored| stored == level) || !store.exists(&key).await? {
            return Err(Error::NoLevel(self.name.into(), level));
        }
        let info = metadata(store, &key).await?;
        let attrs = &info["attributes"]["grid62:overview"];
        let source = attrs["source"]
            .as_str()
            .and_then(|s| SnapshotId::try_from(s).ok());
        let reduction = match attrs["reduction"].as_str() {
            Some("mean") => Reduction::Mean,
            Some("mode") => Reduction::Mode,
            _ => return Err(Error::Incompatible(key)),
        };
        let Some(source) = source else {
            return Err(Error::Incompatible(key));
        };
        // A rebuild replaces the group, so refuse to discard unrecognised fields.
        if info
            != json!({"zarr_format":3, "node_type":"group", "attributes": overview_attributes(&source,reduction)})
        {
            return Err(Error::Incompatible(key));
        }
        Ok((source, reduction))
    }

    // A build records one source and reduction in all zones. Cells from
    // different builds must not end up in the same raster.
    pub async fn check_provenance(
        &self,
        store: &Store,
        zone: Zone,
        level: Level,
        expected: (&SnapshotId, Reduction),
    ) -> Result<()> {
        let (source, reduction) = self.provenance(store, zone, level).await?;
        if (&source, reduction) != expected {
            return Err(Error::Incompatible(self.overview_key(zone, level)));
        }
        Ok(())
    }

    // The record that all zones and levels share. If another program left out or
    // removed some, the history shows it.
    pub async fn common_provenance(&self, store: &Store) -> Result<(SnapshotId, Reduction)> {
        let (first, _) = self.native.parent().ok_or(Error::NoOverview(self.native))?;
        let mut common = None;
        for id in 1..=62 {
            let zone = Zone::new(id)?;
            for level in self.native.overviews() {
                let record = match self.provenance(store, zone, level).await {
                    Err(Error::NoLevel(..)) => continue,
                    record => record?,
                };
                if *common.get_or_insert_with(|| record.clone()) != record {
                    return Err(Error::Incompatible(self.overview_key(zone, level)));
                }
            }
        }
        common.ok_or_else(|| Error::NoLevel(self.name.into(), first))
    }

    pub async fn prepare_overview(
        &self,
        store: &Store,
        zone: Zone,
        level: Level,
        source: &SnapshotId,
        reduction: Reduction,
    ) -> Result<ArrayPath> {
        let group_path = format!("{zone}/{}/{level}", self.name);
        let path = self.path(zone, level);
        let key = format!("{}/zarr.json", path.key);
        // Never adopt an unrelated level or overwrite a foreign array.
        let exists = store.exists(&format!("{group_path}/zarr.json")).await?;
        if exists {
            self.provenance(store, zone, level).await?;
            self.array(store, zone, level).await?;
        } else if store.exists(&key).await? {
            return Err(Error::Incompatible(key));
        }
        group(store, &group_path, overview_attributes(source, reduction)).await?;
        if !exists {
            let array = array_metadata(zone, level, &self.units, path.data_type);
            count!(metadata_writes);
            store.set(&key, array.to_string().into()).await?;
        }
        Ok(path)
    }
}

fn overview_attributes(source: &SnapshotId, reduction: Reduction) -> Value {
    json!({"grid62:overview": {"source": source.to_string(), "reduction": reduction.name()}})
}

fn array_metadata(zone: Zone, level: Level, units: &str, data_type: DataType) -> Value {
    let shape = zone.shape(level);
    let transform = zone.transform(level);
    let [size, _, west, _, _, north] = transform;
    let east = west + shape[1] as f64 * size;
    let south = north - shape[0] as f64 * size;
    let fill = if data_type == DataType::Float32 {
        json!("NaN")
    } else {
        json!(data_type.fill() as i32)
    };
    let mut array = json!({
        "zarr_format": 3, "node_type": "array",
        "shape": shape, "dimension_names": ["y","x"],
        "data_type": data_type.name(), "fill_value": fill,
        "chunk_grid": {"name": "regular", "configuration": {"chunk_shape": [SIDE, SIDE]}},
        "chunk_key_encoding": {"name": "default", "configuration": {"separator": "/"}},
        "codecs": [
            {"name": "bytes", "configuration": {"endian": "little"}},
            {"name": "zstd", "configuration": {"level": 5, "checksum": true}}
        ],
        "attributes": {
            "units": units,
            "zarr_conventions": [
                convention("geo-proj", "proj:", "f17cb550-5864-4468-aeb7-f3180cfb622f"),
                convention("spatial", "spatial:", "689b58e2-cf7b-45e0-9fff-9cfc0883d6b4")
            ],
            "proj:code": format!("EPSG:{}", zone.epsg()),
            "spatial:dimensions": ["y", "x"],
            "spatial:transform_type": "affine",
            "spatial:transform": transform, "spatial:shape": shape,
            "spatial:bbox": [west, south, east, north],
            "spatial:registration": "pixel"
        }
    });
    if data_type != DataType::Float32 {
        array["attributes"]["_FillValue"] = fill;
    }
    array
}

fn convention(project: &str, name: &str, uuid: &str) -> Value {
    json!({
        "name": name, "uuid": uuid,
        "schema_url": format!("https://raw.githubusercontent.com/zarr-conventions/{project}/refs/tags/v1/schema.json"),
        "spec_url": format!("https://github.com/zarr-conventions/{project}/blob/v1/README.md")
    })
}
