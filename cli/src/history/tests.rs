use super::*;

#[tokio::test]
async fn trace_pinned_publications() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    let empty_world = world.latest().await?;
    let mut input = seed(&world).await?;
    input["sources"][1]["notes"] = json!("x".repeat(16_384));
    let report = trace(&world, &input, &DEMO).await?;
    // Both appearances of survey B borrow the same complete manifest record.
    for i in [1, 4] {
        assert!(std::ptr::eq(
            report.samples[i].source.unwrap(),
            &input["sources"][1]
        ));
    }
    // The old JSON writer sorted object keys. Preserve that order on disk.
    let value = serde_json::to_value(&report)?;
    assert_eq!(
        serde_json::to_vec_pretty(&report)?,
        serde_json::to_vec_pretty(&value)?
    );
    let rows = value["samples"].as_array().unwrap();
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0]["height_m"], 0.);
    assert_eq!(rows[0]["source_key"], 0);
    assert_eq!(rows[2]["delta_m"], 2.25);
    assert_eq!(rows[3]["delta_m"], -0.5);
    assert_eq!(rows[3]["source"]["revision"], 2);
    assert_eq!(rows[3]["source"]["acquired"], rows[2]["source"]["acquired"]);
    assert_eq!(rows[4]["source"], rows[1]["source"]);
    assert_eq!(rows[4]["source"], input["sources"][1]);
    assert_eq!(rows[5]["change"], "coverage_lost");
    assert!(rows[5]["source"].is_null() && rows[5]["height_m"].is_null());
    assert_eq!(rows[6]["change"], "coverage_gained");
    assert!(rows[5]["delta_m"].is_null() && rows[6]["delta_m"].is_null());
    assert_eq!(rows[7]["change"], "unchanged");
    assert_ne!(rows[7]["source_key"], rows[6]["source_key"]);
    assert_eq!(chart::render(&report), include_str!("history.svg"));

    // A later write on main cannot alter the manifest's answers.
    let window = Window::new(Zone::new(32)?, Level::M10, 939_994, 40_000, 1, 1)?;
    let later = world.write("height", window, &[f32::NAN]).await?;
    assert_eq!(trace(&world, &input, &DEMO).await?, report);
    let day = Query {
        from: "2024-05-20",
        to: "2024-05-20",
        ..DEMO
    };
    let single = trace(&world, &input, &day).await?;
    assert_eq!(single.samples.len(), 1);
    assert_eq!(single.samples[0].published, "2024-05-18");
    assert!(single.samples[0].delta_m.is_none());
    assert!(!chart::render(&single).contains("NaN"));
    let outside = Query { lon: 9.1, ..day };
    let empty = trace(&world, &input, &outside).await?;
    assert_eq!(empty.samples[0].change, "missing");
    assert!(!chart::render(&empty).contains("<circle"));

    input["sources"][3]["acquired"] = json!("2024-06-01");
    assert!(
        trace(&world, &input, &day)
            .await
            .unwrap_err()
            .to_string()
            .contains("acquired after publication")
    );
    input["sources"][3]["acquired"] = json!("2024-05-02");
    input["snapshots"][7]["snapshot"] = json!(later.to_string());
    assert!(
        trace(&world, &input, &DEMO)
            .await
            .unwrap_err()
            .to_string()
            .contains("coverage differ")
    );
    // Publications are read together. Still the first one with a problem is reported,
    // also if another fails before its values have arrived.
    for (ids, problem) in [
        ([&later, &empty_world], "coverage differ"),
        ([&empty_world, &later], "unknown layer"),
    ] {
        let mut faulty = input.clone();
        faulty["snapshots"].as_array_mut().unwrap().truncate(7);
        for (i, id) in [2, 5].into_iter().zip(ids) {
            faulty["snapshots"][i]["snapshot"] = json!(id.to_string());
        }
        let error = trace(&world, &faulty, &DEMO).await.unwrap_err();
        assert!(error.to_string().contains(problem), "{error}");
    }
    input["sources"].as_array_mut().unwrap().truncate(3);
    assert!(
        trace(&world, &input, &day)
            .await
            .unwrap_err()
            .to_string()
            .contains("unlisted source")
    );
    input.as_object_mut().unwrap().remove("sources");
    assert!(manifest::load(&input, &day).is_err());
    input.as_object_mut().unwrap().remove("source_layer");
    let plain = trace(&world, &input, &day).await?;
    assert_eq!(plain.samples[0].height_m, Some(3.));
    assert!(plain.samples[0].source.is_none());

    input["snapshots"].as_array_mut().unwrap().swap(0, 1);
    assert!(manifest::load(&input, &day).is_err());
    Ok(())
}

#[tokio::test]
async fn height_only_history_at_caps_and_the_date_line() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(storage).execute().await?;
    let world = World::create(repo).await?;
    world.create_layer("height", Level::Km1, "m").await?;
    // Projected controls from tests/projector.rs and tests/mosaic.rs.
    for (zone, row, col, value) in [
        (61, 2537, 2116, 1.),
        (62, 1493, 1446, 2.),
        (1, 9399, 66, 0.),
    ] {
        let cell = Window::new(Zone::new(zone)?, Level::Km1, row, col, 1, 1)?;
        world.write("height", cell, &[value]).await?;
    }
    let input = json!({
        "layer": "height", "vertical_reference": "Synthetic",
        "snapshots": [{"published": "2024-01-01", "event": "survey", "snapshot": world.latest().await?.to_string()}]
    });
    for (lon, lat, zone, value) in [
        (12.25, 85.05, "upsn", 1.),
        (-47.5, -83.25, "upss", 2.),
        (180., 0.0005, "01", 0.),
    ] {
        let query = Query { lon, lat, ..DEMO };
        let report = trace(&world, &input, &query).await?;
        assert_eq!(report.zone, zone);
        assert_eq!(report.samples[0].height_m, Some(value));
        assert!(report.samples[0].source.is_none());
    }
    Ok(())
}
