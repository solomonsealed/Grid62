//! Integer layers preserve the public f32 API and use native Zarr codes on disk.

use std::sync::Arc;

use grid62::{DataType, Error, Level, Patch, Window, World, Zone};
use icechunk::{Repository, Store, format::ByteRange, repository::VersionInfo};
use serde_json::Value;
use tokio::sync::RwLock;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn world() -> Result<World> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    Ok(World::create(repo).await?)
}

async fn reader(world: &World) -> Result<Store> {
    let version = VersionInfo::SnapshotId(world.latest().await?);
    let session = world.repository().readonly_session(&version).await?;
    Ok(Store::from_session(Arc::new(RwLock::new(session))).await)
}

#[tokio::test]
async fn integer_codes_and_fill_round_trip_across_chunks() -> Result<()> {
    let world = world().await?;
    let area = Window::new(Zone::new(10)?, Level::M1, 0, 999, 1, 4)?;
    for (ty, name, min, max, fill, bytes) in [
        (
            DataType::UInt8,
            "uint8",
            0.,
            254.,
            255,
            &[0u8, 255, 0, 255][..],
        ),
        (
            DataType::Int16,
            "int16",
            -32767.,
            32767.,
            -32768,
            &[1, 128, 0, 128, 0, 0, 0, 128],
        ),
        (
            DataType::UInt16,
            "uint16",
            0.,
            65534.,
            65535,
            &[0, 0, 255, 255, 0, 0, 255, 255],
        ),
    ] {
        world
            .create_layer_with_type(name, Level::M1, "1", ty)
            .await?;
        let before = world.write(name, area, &[max, min, f32::NAN, 0.]).await?;
        let store = reader(&world).await?;
        let path = format!("10/{name}/1m/{name}");
        let array: Value = serde_json::from_slice(
            &store
                .get(&format!("{path}/zarr.json"), &ByteRange::ALL)
                .await?,
        )?;
        assert_eq!(array["data_type"], name);
        assert_eq!(array["fill_value"], fill);
        assert_eq!(array["attributes"]["_FillValue"], fill);

        // The second chunk starts with min, fill, zero, then an unwritten cell.
        let key = format!("{path}/c/0/1");
        let encoded = store.get(&key, &ByteRange::ALL).await?;
        let size = bytes.len() / 4 * 1_000_000;
        let raw = zstd::bulk::decompress(&encoded, size)?;
        assert_eq!(raw.len(), size);
        assert!(raw.starts_with(bytes));

        world.write(name, area, &[f32::NAN; 4]).await?;
        assert!(!reader(&world).await?.exists(&key).await?);
        assert!(world.read(name, area).await?.iter().all(|v| v.is_nan()));
        let old = world.read_at(&before, name, area).await?;
        assert_eq!([old[0], old[1], old[3]], [max, min, 0.]);
        assert!(old[2].is_nan());
    }
    Ok(())
}

#[tokio::test]
async fn sampled_integer_edits_keep_neighbours_and_delete_the_last_value() -> Result<()> {
    let world = world().await?;
    let level = Level::M100;
    world
        .create_layer_with_type("cover", level, "1", DataType::UInt8)
        .await?;
    let pair = Window::new(Zone::new(32)?, level, 27_447, 5672, 1, 2)?;
    let before = world.write("cover", pair, &[17., 254.]).await?;

    // Only the western centre at (11.999234, 60.000417) is inside.
    let west = [11.9992, 60.0004, 11.9993, 60.0005];
    let zero = world
        .write_from("cover", west, level, |_, _| Some(0.))
        .await?;
    assert_eq!(world.read("cover", pair).await?, [0., 254.]);
    assert_eq!(world.read_at(&before, "cover", pair).await?, [17., 254.]);
    assert_eq!(
        world
            .write_from("cover", west, level, |_, _| Some(0.))
            .await?,
        zero
    );
    for value in [255., -1., 0.5] {
        let result = world
            .write_from("cover", west, level, |_, _| Some(value))
            .await;
        assert!(matches!(result, Err(Error::InvalidValue { .. })));
        assert_eq!(world.latest().await?, zero);
    }

    let both = [11.99, 59.995, 12.01, 60.005];
    let cleared = world
        .write_from("cover", both, level, |_, _| Some(f32::NAN))
        .await?;
    assert!(
        !reader(&world)
            .await?
            .exists("32/cover/100m/cover/c/27/5")
            .await?
    );
    assert_eq!(
        world
            .write_from("cover", both, level, |_, _| Some(f32::NAN))
            .await?,
        cleared
    );
    Ok(())
}

#[tokio::test]
async fn invalid_codes_abort_the_entire_update() -> Result<()> {
    let world = world().await?;
    let window = Window::new(Zone::new(10)?, Level::M1, 0, 0, 1, 1)?;
    world.create_layer("depth", Level::M1, "m").await?;
    for (ty, name, lower, upper) in [
        (DataType::UInt8, "cover", -1., 255.),
        (DataType::Int16, "elevation", -32768., 32768.),
        (DataType::UInt16, "count", -1., 65535.),
    ] {
        let head = world
            .create_layer_with_type(name, Level::M1, "1", ty)
            .await?;
        for v in [lower, upper, 0.5, f32::INFINITY, f32::NEG_INFINITY] {
            let result = world
                .update(&[
                    Patch {
                        layer: "depth",
                        window,
                        values: &[1.5],
                    },
                    Patch {
                        layer: name,
                        window,
                        values: &[v],
                    },
                ])
                .await;
            assert!(
                matches!(result, Err(Error::InvalidValue {data_type, value}) if data_type == ty && value == v)
            );
        }
        assert_eq!(world.latest().await?, head);
        assert!(world.read("depth", window).await?[0].is_nan());
    }
    Ok(())
}
