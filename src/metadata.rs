//! Zarr v3 groups and arrays for native-resolution layers.

use icechunk::{Store, format::ByteRange};
use serde_json::{Value, json};

use crate::{DataType, Error, Level, Result, Window, Zone, chunks::SIDE, grid::OVERLAP_M};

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
    Ok(serde_json::from_slice(
        &store.get(key, &ByteRange::ALL).await?,
    )?)
}

// Check the pinned session, including when a caller has moved the branch.
pub(crate) async fn checked(store: Store) -> Result<Store> {
    let root = metadata(&store, "zarr.json").await?;
    let attrs = &root["attributes"];
    if root["node_type"] != "group"
        || root["zarr_format"] != 3
        || attrs["grid62:version"] != 1
        || attrs["utm:grid"] != grid()
    {
        return Err(Error::Incompatible("zarr.json".into()));
    }
    Ok(store)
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
        if store.exists(&format!("{path}/zarr.json")).await? {
            return Err(Error::AlreadyExists(name.into()));
        }
        group(store, &path, json!({})).await?;
        group(store, &format!("{path}/{level}"), json!({})).await?;
        let key = format!("{path}/{level}/{name}/zarr.json");
        let array = array_metadata(zone, level, units, data_type);
        store.set(&key, array.to_string().into()).await?;
    }
    Ok(())
}

pub(crate) struct ArrayPath {
    pub key: String,
    pub data_type: DataType,
}

// Never decode or replace chunks using assumptions from another storage layout.
pub(crate) async fn array_path(store: &Store, name: &str, window: Window) -> Result<ArrayPath> {
    let key = layer_key(name)?;
    if !store.exists(&key).await? {
        return Err(Error::NoLayer(name.into()));
    }
    let info = metadata(store, &key).await?;
    let layer = &info["attributes"]["utm:layer"];
    let level = window.level();
    if layer["native"] != level.to_string() {
        return Err(Error::NoLevel(name.into(), level));
    }
    let variable = &layer["variables"][0];
    let Some(units) = variable["units"].as_str() else {
        return Err(Error::Incompatible(key));
    };
    let Some(data_type) = variable["data_type"].as_str().and_then(DataType::from_name) else {
        return Err(Error::Incompatible(key));
    };
    if info["attributes"] != layer_metadata(name, level, units, data_type) {
        return Err(Error::Incompatible(key));
    }
    let zone = window.zone();
    let path = format!("{zone}/{name}/{level}/{name}");
    let key = format!("{path}/zarr.json");
    if metadata(store, &key).await? != array_metadata(zone, level, units, data_type) {
        return Err(Error::Incompatible(key));
    }
    Ok(ArrayPath {
        key: path,
        data_type,
    })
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
