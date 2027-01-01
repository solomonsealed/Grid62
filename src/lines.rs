//! Follow a projection along straight lines instead of computing it for every cell.
//!
//! Projections are smooth, so lines between the corners of a small block of cells tell
//! where nearly all of its centres lie in a source. Only centres close to the edge of a
//! source cell have to be projected.

use std::{array, ops::Range};

// Smaller blocks gain nothing.
const BLOCK: usize = 256;

/// Values at the first and last centre of the first and last row of a block.
pub(crate) type Corners<const N: usize> = [[[f64; N]; 2]; 2];

/// Compute the corners of a block, and how far values on the lines between them can be off.
///
/// `exact` takes a place between the first centre (0, 0) and the last (1, 1), first down
/// and then to the right. None if it fails at one of the places that are compared.
pub(crate) fn corners<const N: usize>(
    mut exact: impl FnMut(f64, f64) -> Option<[f64; N]>,
) -> Option<(Corners<N>, [f64; N])> {
    let mut exact = |v, u| exact(v, u).filter(|place| place.iter().all(|x| x.is_finite()));
    let corners = [
        [exact(0., 0.)?, exact(0., 1.)?],
        [exact(1., 0.)?, exact(1., 1.)?],
    ];
    // A quadratic function shows 3/4 of its largest distance from a line here, so allow
    // twice as much. A cubic one can have no distance in the middle.
    const PLACES: [f64; 4] = [0., 0.25, 0.75, 1.];
    let mut off = [1e-9_f64; N];
    for v in PLACES {
        for u in PLACES {
            let (place, line) = (exact(v, u)?, between(&corners, v, u));
            for n in 0..N {
                off[n] = off[n].max(2. * (line[n] - place[n]).abs());
            }
        }
    }
    Some((corners, off))
}

// Go down both sides of a block, and then from one side to the other.
fn between<const N: usize>([first, last]: &Corners<N>, v: f64, u: f64) -> [f64; N] {
    array::from_fn(|n| {
        let west = first[0][n] + (last[0][n] - first[0][n]) * v;
        let east = first[1][n] + (last[1][n] - first[1][n]) * v;
        west + (east - west) * u
    })
}

/// Rows and columns of a source on straight lines through a block.
pub(crate) struct Lines {
    pub corners: Corners<2>,
    /// How far the lines can be off, in source cells.
    pub margin: f64,
}

impl Lines {
    /// The row and column at a place of the block, with fractions of a cell.
    pub fn place(&self, v: f64, u: f64) -> [f64; 2] {
        between(&self.corners, v, u)
    }

    /// The source cell that holds a place. None if the edge of a cell is too close to tell.
    pub fn cell(&self, place: [f64; 2]) -> Option<[u32; 2]> {
        let cell = place.map(|x| x as u32);
        let clear = |n: usize| (place[n] - f64::from(cell[n]) - 0.5).abs() < 0.5 - self.margin;
        (clear(0) && clear(1)).then_some(cell)
    }
}

/// Divides a grid until lines follow each block closely.
pub(crate) struct Blocks(Vec<(Range<usize>, Range<usize>)>);

impl Blocks {
    pub fn new(rows: Range<usize>, cols: Range<usize>) -> Self {
        Self(vec![(rows, cols)])
    }

    /// The next rows and columns with what `lines` returns for them, or None if every
    /// centre in them has to be projected. `margin` is that of the lines.
    pub fn next<T>(
        &mut self,
        mut lines: impl FnMut(&Range<usize>, &Range<usize>) -> Option<T>,
        margin: impl Fn(&T) -> f64,
    ) -> Option<(Range<usize>, Range<usize>, Option<T>)> {
        loop {
            let (rows, cols) = self.0.pop()?;
            let cells = rows.len() * cols.len();
            let found = (cells >= BLOCK).then(|| lines(&rows, &cols)).flatten();
            // Halve a block if its lines leave more than about 64 centres. Any of the four
            // edges of a cell can be too close.
            let share = found.as_ref().map_or(1., |lines| 4. * margin(lines));
            if cells < 2 * BLOCK || share * cells as f64 <= 64. {
                return Some((rows, cols, found));
            }
            if rows.len() > cols.len() {
                self.0.extend(halves(rows).map(|rows| (rows, cols.clone())));
            } else {
                self.0.extend(halves(cols).map(|cols| (rows.clone(), cols)));
            }
        }
    }
}

// The first half comes last, on top of the blocks that are left.
fn halves(range: Range<usize>) -> [Range<usize>; 2] {
    let middle = range.start + range.len() / 2;
    [middle..range.end, range.start..middle]
}
