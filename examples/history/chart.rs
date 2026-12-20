//! A categorical plot of sampled values in publication order.

use std::fmt::Write;

use super::Value;

fn metres(value: f64) -> String {
    if value != 0. && !(0.01..10_000.).contains(&value.abs()) {
        format!("{value:.1e}")
    } else {
        format!("{value:.2}")
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn render(report: &Value) -> String {
    let rows = report["samples"].as_array().unwrap();
    let heights = rows.iter().filter_map(|r| r["height_m"].as_f64());
    let low = heights.clone().reduce(f64::min).unwrap_or(0.);
    let high = heights.reduce(f64::max).unwrap_or(1.);
    let (low, high) = if high == low {
        let padding = (low.abs() * 0.05).max(0.5);
        (low - padding, high + padding)
    } else {
        (low, high)
    };
    let lon = report["longitude"].as_f64().unwrap();
    let lat = report["latitude"].as_f64().unwrap();
    let level = report["native"].as_str().unwrap();
    let reference = report["vertical_reference"].as_str().unwrap();
    let reference = if reference.chars().count() > 30 || reference.chars().any(char::is_control) {
        "Datum in history.json".to_owned()
    } else {
        escape(reference)
    };
    let n = rows.len();
    let mut out = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1180 564" role="img" aria-labelledby="title desc">
<title id="title">Elevation history at {lon:.5}°, {lat:.5}°</title>
<desc id="desc">Elevation in metres at {n} published snapshots, in publication order. Crosses mark missing coverage. A correction can change a height without a new survey. See history.json for exact values and source revisions.</desc>
<style>
text {{ font: 15px system-ui, sans-serif; fill: #acc0d6 }}
.heading {{ font-size: 32px; font-weight: bold; fill: #f2f7ff }}
.tag {{ fill: #66ead4; font-size: 14px; letter-spacing: 2px; font-weight: bold }}
.number {{ font: 15px monospace; fill: #eff6ff }}
.update {{ fill: #acc0d6 }} .survey {{ fill: #66ead4 }} .withdrawal {{ fill: #f4a6cc }} .correction {{ fill: #ffd088 }}
</style>
<rect width="1180" height="564" rx="18" fill="#0b1522"/>
<text class="tag" x="40" y="40">GRID62   /   POINT HISTORY</text>
<text class="heading" x="38" y="84">Elevation history</text>
<g text-anchor="end"><text x="1140" y="40" class="number">{lon:.5}°  /  {lat:.5}°   ·   {level} cells</text>
<text x="1140" y="80">{reference}   ·   {n} snapshots</text></g>
<path stroke="#304354" d="M40 111H1140 M40 377H1140 M40 508H1140"/>
<text x="40" y="143">Height (m)</text>
<text x="40" y="408">Published</text>
<text x="40" y="435">Event</text>
<text x="40" y="462">Source</text>
<text x="40" y="489">Acquired</text>
<text x="40" y="541">Equal spacing shows publication order. Lines join adjacent measurements only. A cross marks missing coverage.</text>
"##
    );
    for i in 0..=4 {
        let t = f64::from(i) / 4.;
        let y = 174. + 172. * t;
        let tick = metres(high - (high - low) * t);
        writeln!(out, r##"<path d="M126 {y}H1140" stroke="#253748"/><text x="106" y="{}" text-anchor="end">{tick}</text>"##, y+5.).unwrap();
    }
    let step = 1014. / n as f64;
    let every = n.div_ceil(8);
    let radius = (step * 0.28).clamp(1.5, 7.);
    let mut last = None;
    for (i, row) in rows.iter().enumerate() {
        let x = 126. + (i as f64 + 0.5) * step;
        let event = row["event"].as_str().unwrap();
        let published = row["published"].as_str().unwrap();
        let acquired = row["source"]["acquired"].as_str().unwrap_or("—");
        let source = if let Some(key) = row["source_key"].as_u64() {
            let name = row["source"]["survey"].as_str().unwrap();
            let revision = &row["source"]["revision"];
            if name.len() <= 6
                && !name.chars().any(char::is_control)
                && revision.as_u64().unwrap() < 1000
            {
                format!("{} · r{revision}", escape(name))
            } else {
                format!("Key {key}")
            }
        } else {
            "—".to_owned()
        };
        let label = i.is_multiple_of(every);
        let height = row["height_m"].as_f64();
        let value = height.map(metres).unwrap_or_else(|| "No data".into());
        writeln!(out, r#"<g text-anchor="middle"><title>{published} · {event} · {value} · {source} · acquired {acquired}</title>"#).unwrap();
        if label {
            writeln!(out, r#"<g transform="translate({x:.2} 0)">
<text y="408">{published}</text><text y="435" class="{event}">{event}</text><text y="462">{source}</text><text y="489">{acquired}</text></g>"#).unwrap();
        }
        if let Some(h) = height {
            let y = 174. + 172. * ((high - h) / (high - low));
            if let Some((px, py)) = last {
                writeln!(out, r##"<path d="M{px:.2} {py:.2}L{x:.2} {y:.2}" stroke="#67bebe" stroke-width="2.5"/>"##).unwrap();
            }
            writeln!(out, r##"<circle cx="{x:.2}" cy="{y:.2}" r="{radius:.2}" class="{event}" stroke="#0b1522" stroke-width="2"/>"##).unwrap();
            if label {
                writeln!(out, r##"<text class="number" x="{x:.2}" y="{:.2}" stroke="#0b1522" stroke-width="5" paint-order="stroke">{value}</text>"##,y-18.).unwrap();
            }
            last = Some((x, y));
        } else {
            writeln!(out, r##"<path d="M{x:.2} 172V324" stroke="#506175" stroke-dasharray="3 6"/>
<path d="M-6 -6L6 6M6 -6L-6 6" transform="translate({x:.2} 346)" stroke="#f4a6cc" stroke-width="3"/>"##).unwrap();
            if label {
                writeln!(out, r#"<text x="{x:.2}" y="156">No data</text>"#).unwrap();
            }
            last = None;
        }
        out.push_str("</g>\n");
    }
    out.push_str("</svg>\n");
    out
}
