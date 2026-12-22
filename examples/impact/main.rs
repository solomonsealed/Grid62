//! Reuse unaffected XYZ tiles, then audit every decision by rendering the full set.
//! Run `cargo run --locked --example impact`.

mod product;

use std::{collections::BTreeMap, time::Instant};

use grid62::{Level, Reduction, SnapshotId, Window, World, Zone, icechunk};
use product::{Product, manifest};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Images = BTreeMap<Product, Vec<u8>>;

const LAYER: &str = "height";
const NATIVE: Level = Level::M500;
const RENDERER: &str = "native-grey-v1";

async fn fixture() -> Result<(World, SnapshotId, SnapshotId)> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = icechunk::Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    world.create_layer(LAYER, NATIVE, "m").await?;

    // Four tiles meet the date line at the equator. These two cells supply the
    // last and first pixels of the northern pair. The other site, just east of
    // Greenwich, is stored in both zone 30 (overlap) and zone 31 (primary).
    let west = Window::new(Zone::new(60)?, NATIVE, 18_799, 1467, 1, 1)?;
    let east = Window::new(Zone::new(1)?, NATIVE, 18_799, 132, 1, 1)?;
    let restored = Window::new(Zone::new(46)?, NATIVE, 18_799, 132, 1, 1)?;
    for cell in [west, east, restored] {
        world.write(LAYER, cell, &[10.]).await?;
    }
    let site = [0.01, 0., 0.03, 0.02];
    world
        .write_from(LAYER, site, NATIVE, |_, _| Some(25.))
        .await?;
    let before = world.rebuild_overviews(LAYER, Reduction::Mean).await?;

    // Leave the overviews stale. All styles below use only native samples.
    for value in [12., 10.] {
        world.write(LAYER, restored, &[value]).await?;
    }
    world
        .write_from(LAYER, site, NATIVE, |_, _| Some(f32::NAN))
        .await?;
    let after = world.write(LAYER, west, &[100.]).await?;
    Ok((world, before, after))
}

async fn full(world: &World, id: &SnapshotId) -> Result<(Images, usize)> {
    let mut bytes = 0;
    let mut images = Images::new();
    for product in manifest() {
        images.insert(product, product.render(world, id, &mut bytes).await?);
    }
    Ok((images, bytes))
}

struct Cache {
    source: SnapshotId,
    renderer: &'static str,
    images: Images,
}

async fn audit(world: &World, cache: Cache, target: &SnapshotId) -> Result<Value> {
    let start = Instant::now();
    let products = manifest();
    let history = if cache.renderer != RENDERER {
        Err("renderer version changed".to_owned())
    } else if !products.iter().all(|p| cache.images.contains_key(p)) {
        Err("incomplete cache".to_owned())
    } else {
        world
            .changed_windows(&cache.source, target, LAYER)
            .await
            .map_err(|e| e.to_string())
    };
    let touched = history.as_deref().ok();

    // Only changed outputs enter the publication queue. Read errors propagate
    // before any results can be published.
    let mut updates = Images::new();
    let mut decisions = BTreeMap::new();
    let mut bytes = 0;
    for &product in &products {
        if let Some(reason) = product.candidate(touched) {
            let image = product.render(world, target, &mut bytes).await?;
            if cache.images.get(&product) != Some(&image) {
                updates.insert(product, image);
            }
            decisions.insert(product, reason);
        }
    }
    let elapsed = start.elapsed();

    // Independent full run. No history, footprint index or reuse on this path.
    let start = Instant::now();
    let (expected, full_bytes) = full(world, target).await?;
    let full_elapsed = start.elapsed();
    let mut entries = BTreeMap::new();
    for (product, image) in expected {
        let replacement = updates.get(&product);
        let result = replacement.or_else(|| cache.images.get(&product));
        assert!(result == Some(&image), "missed change in {}", product.id());
        let reason = decisions.get(&product);
        let mut entry = product.description()?;
        entry["candidate"] = json!(reason.is_some());
        entry["publish"] = json!(replacement.is_some());
        entry["reason"] =
            json!(reason.map_or("no touched chunk intersects the footprint", String::as_str));
        entries.insert(product.id(), entry);
    }
    Ok(json!({
        "backend": "in-memory Icechunk",
        "source": cache.source.to_string(), "target": target.to_string(),
        "renderer": RENDERER, "layer": LAYER, "native_metres": NATIVE.metres(),
        "products": entries,
        "touched_chunks": touched.map(<[Window]>::len),
        "full_refresh_reason": history.as_ref().err(),
        "selective": {
            "candidates": decisions.len(),
            "skipped": products.len() - decisions.len(),
            "false_positives": decisions.len() - updates.len(),
            "publish": updates.len(),
            "logical_read_bytes": bytes, "elapsed_us": elapsed.as_micros(),
        },
        "full": {
            "products": products.len(), "logical_read_bytes": full_bytes,
            "elapsed_us": full_elapsed.as_micros(),
        },
        "verified_byte_for_byte": true,
    }))
}

async fn run() -> Result<Value> {
    let (world, source, target) = fixture().await?;
    let (images, _) = full(&world, &source).await?;
    let cache = Cache {
        source,
        renderer: RENDERER,
        images,
    };
    audit(&world, cache, &target).await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&run().await?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn selective_publication_matches_a_fresh_render() -> Result<()> {
        let report = run().await?;
        assert_eq!(report["full"]["products"], 7);
        let summary = &report["selective"];
        assert_eq!(summary["candidates"], 5);
        assert_eq!(summary["skipped"], 2);
        assert_eq!(summary["false_positives"], 2);
        assert_eq!(summary["publish"], 3);
        assert_eq!(
            summary["logical_read_bytes"],
            (4 * 256 * 256 + 258 * 258) * 4
        );
        let products = &report["products"];
        assert_eq!(products["height/10/0/511"]["candidate"], false);
        assert_eq!(products["relief/10/0/511"]["publish"], true);
        assert_eq!(products["height/10/1023/511"]["publish"], true);
        assert_eq!(products["height/10/512/511"]["publish"], true);
        for id in ["height/10/511/511", "height/10/768/511"] {
            assert_eq!(products[id]["candidate"], true);
            assert_eq!(products[id]["publish"], false);
        }
        Ok(())
    }
}
