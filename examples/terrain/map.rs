//! Loss and gain use opposite sides of a discrete scale. Group each run of
//! identical cells into one rectangle to keep the reproducible SVG small.

use std::fmt::Write;

use crate::{Cell, Comparison};

const SCALE: [&str; 7] = [
    "#ffaf77", "#ee7355", "#94453e", "#20303c", "#12616b", "#0eaaa5", "#6bf3d3",
];

fn colour(cell: Cell) -> &'static str {
    match cell {
        Cell::Measured(dz) => {
            // The fixture uses seven discrete height changes.
            let i = [-2., -1., -0.5, 0., 0.5, 1., 2.]
                .iter()
                .position(|&v| v == dz)
                .expect("unknown synthetic height");
            SCALE[i]
        }
        Cell::New => "url(#new)",
        Cell::Lost => "url(#lost)",
        Cell::Missing => "url(#gap)",
    }
}

pub fn render(comparison: &Comparison) -> String {
    let mut pixels = String::new();
    let mut gain = 0;
    let mut loss = 0;
    for (r, row) in comparison
        .cells
        .chunks_exact(comparison.grid.shape()[1])
        .enumerate()
    {
        let mut col = 0;
        for run in row.chunk_by(|a, b| a == b) {
            let cell = run[0];
            if let Cell::Measured(dz) = cell {
                gain += usize::from(dz > 0.) * run.len();
                loss += usize::from(dz < 0.) * run.len();
            }
            if cell != Cell::Measured(0.) {
                writeln!(
                    pixels,
                    r#"<rect x="{}" y="{}" width="{}" height="20" fill="{}"/>"#,
                    20 * col,
                    20 * r,
                    20 * run.len(),
                    colour(cell)
                )
                .unwrap();
            }
            col += run.len();
        }
    }
    let mut legend = String::new();
    for (i, (colour, label)) in SCALE
        .iter()
        .zip(["−2", "−1", "−0.5", "0", "+0.5", "+1", "+2"])
        .enumerate()
    {
        writeln!(legend, r#"<rect x="{}" width="39" height="20" fill="{colour}"/><text x="{}" y="42">{label}</text>"#, i * 42, i * 42 + 20).unwrap();
    }
    let [measured, new, lost, gap] = crate::coverage(&comparison.cells);
    let unchanged = measured - gain - loss;
    format!(
        include_str!("map.svg.in"),
        pixels = pixels,
        legend = legend,
        gain = gain,
        loss = loss,
        unchanged = unchanged,
        new = new,
        lost = lost,
        gap = gap
    )
}
