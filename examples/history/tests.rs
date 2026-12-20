use super::*;

#[tokio::test]
async fn trace_pinned_publications() -> Result<()> {
    let storage = icechunk::new_in_memory_storage().await?;
    let repo = Repository::create(None, storage, Default::default(), None, true).await?;
    let world = World::create(repo).await?;
    let mut input = seed(&world).await?;
    let report = trace(&world, &input, &DEMO).await?;
    let rows = report["samples"].as_array().unwrap();
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0]["height_m"], 0.);
    assert_eq!(rows[0]["source_key"], 0);
    assert_eq!(rows[2]["delta_m"], 2.25);
    assert_eq!(rows[3]["delta_m"], -0.5);
    assert_eq!(rows[3]["source"]["revision"], 2);
    assert_eq!(rows[3]["source"]["acquired"], rows[2]["source"]["acquired"]);
    assert_eq!(rows[4]["source"], rows[1]["source"]);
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
    assert_eq!(single["samples"].as_array().unwrap().len(), 1);
    assert_eq!(single["samples"][0]["published"], "2024-05-18");
    assert!(single["samples"][0]["delta_m"].is_null());
    assert!(!chart::render(&single).contains("NaN"));
    let outside = Query { lon: 9.1, ..day };
    let empty = trace(&world, &input, &outside).await?;
    assert_eq!(empty["samples"][0]["change"], "missing");
    assert!(!chart::render(&empty).contains("<circle"));

    input["snapshots"][7]["snapshot"] = json!(later.to_string());
    assert!(
        trace(&world, &input, &DEMO)
            .await
            .unwrap_err()
            .to_string()
            .contains("coverage differ")
    );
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
    assert_eq!(plain["samples"][0]["height_m"], 3.);
    assert!(plain["samples"][0]["source"].is_null());

    input["snapshots"].as_array_mut().unwrap().swap(0, 1);
    assert!(manifest::load(&input, &day).is_err());
    Ok(())
}
