//! Reduce a complete set of aligned source blocks to the next coarser level.

use crate::{Error, Level, Result, Window};

/// How to combine cells when building an overview.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Reduction {
    /// Arithmetic mean of the non-NaN cells, accumulated in f64.
    Mean,
    /// Most frequent non-NaN value. The first to reach the winning count wins a tie.
    Mode,
}

impl Reduction {
    /// Name stored with each overview, `"mean"` or `"mode"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mean => "mean",
            Self::Mode => "mode",
        }
    }
}

impl Level {
    /// Next coarser overview and the number of input cells per output side.
    ///
    /// The intermediate resolutions 2, 20, 25 and 200 m join the main
    /// sequence at the first whole multiple of their cell size.
    pub fn parent(self) -> Option<(Self, usize)> {
        use Level::*;
        let parent = match self {
            Cm10 => Cm50,
            Cm50 => M1,
            M1 => M5,
            M2 | M5 => M10,
            M10 | M25 => M50,
            M20 | M50 => M100,
            M100 => M500,
            M200 | M500 => Km1,
            Km1 => return None,
        };
        Some((parent, parent as usize / self as usize))
    }

    // Every level a rebuild stores for native cells of this size, finest first.
    pub(crate) fn overviews(self) -> impl Iterator<Item = Self> {
        std::iter::successors(self.parent(), |(level, _)| level.parent()).map(|(level, _)| level)
    }
}

impl Window {
    /// Reduce north-first values to the next overview, retaining the exact footprint.
    ///
    /// All four edges must fall on coarse cell boundaries. A block needs at
    /// least half its cells present, otherwise the output is NaN. This is
    /// an in-memory operation and does not change the Icechunk repository.
    ///
    /// ```
    /// use grid62::{Level, Reduction, Window, Zone};
    ///
    /// let fine = Window::new(Zone::new(10)?, Level::M25, 100, 60, 2, 2)?;
    /// let (coarse, cells) = fine.overview(&[10., 15., f32::NAN, 20.], Reduction::Mean)?;
    /// assert_eq!(coarse.level(), Level::M50);
    /// assert_eq!(cells, [15.]);
    /// # Ok::<(), grid62::Error>(())
    /// ```
    pub fn overview(self, values: &[f32], reduction: Reduction) -> Result<(Self, Vec<f32>)> {
        let (level, factor) = self
            .level()
            .parent()
            .ok_or(Error::NoOverview(self.level()))?;
        let expected = self.rows() * self.cols();
        if values.len() != expected {
            return Err(Error::Shape {
                expected,
                actual: values.len(),
            });
        }
        let edges = [self.row(), self.col(), self.rows(), self.cols()];
        if edges.iter().any(|n| !n.is_multiple_of(factor)) {
            return Err(Error::Unaligned(level));
        }
        let [row, col, rows, cols] = edges.map(|n| n / factor);
        let coarse = Self::new(self.zone(), level, row, col, rows, cols)?;
        let mut result = Vec::with_capacity(rows * cols);
        // The largest reduction is 5 by 5. Reuse one small buffer across blocks.
        let mut valid = Vec::with_capacity(factor * factor);
        for band in values.chunks_exact(factor * self.cols()) {
            for x in (0..self.cols()).step_by(factor) {
                valid.clear();
                for row in band.chunks_exact(self.cols()) {
                    valid.extend(row[x..x + factor].iter().copied().filter(|v| !v.is_nan()));
                }
                result.push(if valid.len() * 2 < factor * factor {
                    f32::NAN
                } else {
                    match reduction {
                        Reduction::Mean => {
                            (valid.iter().copied().map(f64::from).sum::<f64>() / valid.len() as f64)
                                as f32
                        }
                        Reduction::Mode => mode(&valid),
                    }
                });
            }
        }
        Ok((coarse, result))
    }
}

// Count through the current sample only, preserving row order on ties.
fn mode(values: &[f32]) -> f32 {
    let (mut best, mut votes) = (values[0], 0);
    for (i, &value) in values.iter().enumerate() {
        let count = 1 + values[..i].iter().filter(|&&v| v == value).count();
        if count > votes {
            best = value;
            votes = count;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Zone;

    #[test]
    fn each_resolution_reaches_one_kilometre_in_whole_steps() {
        for mut level in Level::ALL {
            while let Some((parent, factor)) = level.parent() {
                assert!(matches!(factor, 2 | 5));
                assert_eq!(parent.metres(), level.metres() * factor as f64);
                level = parent;
            }
            assert_eq!(level, Level::Km1);
        }
        assert_eq!(Level::M20.parent(), Some((Level::M100, 5)));
        assert_eq!(Level::M25.parent(), Some((Level::M50, 2)));
    }

    #[test]
    fn reduce_across_chunk_edges_without_moving_the_origin() {
        let zone = Zone::new(10).unwrap();
        let fine = Window::new(zone, Level::M25, 998, 998, 4, 4).unwrap();
        let n = f32::NAN;
        let values = [1., 3., 5., n, 2., 4., 7., n, 1., 2., 1., n, 2., 1., n, n];
        let (window, means) = fine.overview(&values, Reduction::Mean).unwrap();
        assert_eq!(
            window,
            Window::new(zone, Level::M50, 499, 499, 2, 2).unwrap()
        );
        assert_eq!(means[..3], [2.5, 6., 1.5]);
        assert!(means[3].is_nan());
        let (_, modes) = fine.overview(&values, Reduction::Mode).unwrap();
        assert_eq!(modes[..3], [1., 5., 2.]);
        assert!(modes[3].is_nan());
    }

    #[test]
    fn odd_blocks_require_thirteen_valid_cells_and_accumulate_in_f64() {
        let fine = Window::new(Zone::new(61).unwrap(), Level::M1, 0, 0, 5, 5).unwrap();
        let mut cells = [f32::NAN; 25];
        cells[..12].fill(f32::MAX);
        assert!(fine.overview(&cells, Reduction::Mean).unwrap().1[0].is_nan());
        cells[12] = f32::MAX;
        assert_eq!(
            fine.overview(&cells, Reduction::Mean).unwrap().1,
            [f32::MAX]
        );
    }

    #[test]
    fn reject_partial_blocks_and_wrong_sample_counts() {
        let zone = Zone::new(33).unwrap();
        for (col, cols) in [(1, 2), (2, 3)] {
            let fine = Window::new(zone, Level::M25, 0, col, 2, cols).unwrap();
            assert!(matches!(
                fine.overview(&vec![0.; cols * 2], Reduction::Mode),
                Err(Error::Unaligned(_))
            ));
            assert!(matches!(
                fine.overview(&[], Reduction::Mode),
                Err(Error::Shape { .. })
            ));
        }
        let last = Window::new(zone, Level::Km1, 0, 0, 1, 1).unwrap();
        assert!(matches!(
            last.overview(&[1.], Reduction::Mean),
            Err(Error::NoOverview(_))
        ));
    }
}
