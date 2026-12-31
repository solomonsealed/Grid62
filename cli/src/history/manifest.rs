//! Parse the small JSON sidecar without adding a dependency to the example.

use std::collections::HashSet;

use super::{Query, Result, SnapshotId, Value};

pub(super) struct Catalog<'a> {
    pub layer: &'a str,
    pub reference: &'a str,
    pub keys: Option<&'a str>,
    pub sources: &'a [Value],
    pub entries: Vec<Entry<'a>>,
}

pub(super) struct Entry<'a> {
    pub id: SnapshotId,
    pub published: &'a str,
    pub event: &'a str,
}

pub(super) fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("expected a non-empty {name} string").into())
}

// Fixed-width Gregorian dates sort in publication order.
fn date(s: &str) -> Result<&str> {
    if s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        let year: u16 = s[..4].parse()?;
        let month: usize = s[5..7].parse()?;
        let day: u8 = s[8..].parse()?;
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let lengths = [
            0,
            31,
            28 + u8::from(leap),
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        if year > 0 && day > 0 && month <= 12 && day <= lengths[month] {
            return Ok(s);
        }
    }
    Err(format!("expected a YYYY-MM-DD date, got {s:?}").into())
}

pub(super) fn load<'a>(v: &'a Value, q: &Query<'_>) -> Result<Catalog<'a>> {
    if date(q.from)? > date(q.to)? {
        return Err("FROM must precede or equal TO".into());
    }
    if !(-180.0..=180.0).contains(&q.lon) {
        return Err("longitude must be between -180 and 180 degrees".into());
    }
    let (keys, sources) = match (v.get("source_layer"), v.get("sources")) {
        (None, None) => (None, &[][..]),
        (Some(_), Some(Value::Array(list))) if (1..=255).contains(&list.len()) => {
            let mut revisions = HashSet::new();
            for survey in list {
                let name = field(survey, "survey")?;
                date(field(survey, "acquired")?)?;
                let revision = survey["revision"]
                    .as_u64()
                    .filter(|&n| n > 0)
                    .ok_or("expected a positive revision number")?;
                if !revisions.insert((name, revision)) {
                    return Err("duplicate survey revision".into());
                }
            }
            (Some(field(v, "source_layer")?), list.as_slice())
        }
        _ => return Err("provide source_layer and 1 to 255 sources together, or omit both".into()),
    };
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut last = "";
    for row in v["snapshots"]
        .as_array()
        .ok_or("expected snapshots array")?
    {
        let published = date(field(row, "published")?)?;
        let event = field(row, "event")?;
        if !matches!(event, "survey" | "correction" | "withdrawal" | "update") {
            return Err(format!("unknown publication event {event:?}").into());
        }
        let id = field(row, "snapshot")?;
        let id = SnapshotId::try_from(id).map_err(|_| format!("invalid snapshot ID {id:?}"))?;
        if !seen.insert(id.clone()) || published < last {
            return Err("expected distinct snapshot IDs in publication order".into());
        }
        last = published;
        // End-of-day state at FROM, then every publication through TO.
        // Later entries win ties on the opening day.
        if published <= q.from {
            entries.clear();
        }
        if published <= q.to {
            entries.push(Entry {
                id,
                published,
                event,
            });
        }
    }
    if entries.is_empty() {
        return Err("no publications on or before TO".into());
    }
    Ok(Catalog {
        layer: field(v, "layer")?,
        reference: field(v, "vertical_reference")?,
        keys,
        sources,
        entries,
    })
}

#[test]
fn calendar() {
    assert!(date("2000-02-29").is_ok());
    for s in [
        "1900-02-29",
        "2024-11-31",
        "2024-13-01",
        "24-1-1",
        "0000-01-01",
        "2020-00-10",
        "日付",
    ] {
        assert!(date(s).is_err());
    }
}
