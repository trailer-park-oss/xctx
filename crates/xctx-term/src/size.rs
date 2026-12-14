//! The size of a terminal grid, in cells and in pixels per cell.

/// A terminal's size: whole cells, and the pixel size of one cell reported to programs that
/// ask for the window size.
///
/// Every value is at least [`TermSize::MIN_COLS`] x [`TermSize::MIN_ROWS`]: the constructor
/// raises smaller grids to that, so code that receives a `TermSize` does not clamp again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TermSize {
    cols: u16,
    rows: u16,
    cell_width: u16,
    cell_height: u16,
}

impl TermSize {
    /// The fewest columns a terminal has.
    pub const MIN_COLS: u16 = 2;
    /// The fewest rows a terminal has.
    pub const MIN_ROWS: u16 = 1;

    /// A size of `cols` x `rows` cells of `cell_width` x `cell_height` pixels. Columns below
    /// [`TermSize::MIN_COLS`] and rows below [`TermSize::MIN_ROWS`] are raised to those.
    pub const fn new(cols: u16, rows: u16, cell_width: u16, cell_height: u16) -> Self {
        Self {
            cols: if cols < Self::MIN_COLS {
                Self::MIN_COLS
            } else {
                cols
            },
            rows: if rows < Self::MIN_ROWS {
                Self::MIN_ROWS
            } else {
                rows
            },
            cell_width,
            cell_height,
        }
    }

    /// Width in cells.
    pub const fn cols(&self) -> u16 {
        self.cols
    }

    /// Height in cells.
    pub const fn rows(&self) -> u16 {
        self.rows
    }

    /// Width of one cell in pixels.
    pub const fn cell_width(&self) -> u16 {
        self.cell_width
    }

    /// Height of one cell in pixels.
    pub const fn cell_height(&self) -> u16 {
        self.cell_height
    }

    /// The same cell size with `cols` x `rows` cells (clamped like [`TermSize::new`]).
    pub const fn with_grid(self, cols: u16, rows: u16) -> Self {
        Self::new(cols, rows, self.cell_width, self.cell_height)
    }

    /// The same grid with cells of `cell_width` x `cell_height` pixels.
    pub const fn with_cell_size(self, cell_width: u16, cell_height: u16) -> Self {
        Self::new(self.cols, self.rows, cell_width, cell_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_raises_to_the_minimum_grid() {
        let size = TermSize::new(0, 0, 9, 18);
        assert_eq!((size.cols(), size.rows()), (2, 1));
        assert_eq!((size.cell_width(), size.cell_height()), (9, 18));
        let size = TermSize::new(100, 30, 8, 16);
        assert_eq!((size.cols(), size.rows()), (100, 30));
    }

    #[test]
    fn with_grid_and_cell_size_keep_the_other_half() {
        let size = TermSize::new(80, 24, 8, 16).with_grid(1, 0);
        assert_eq!(size, TermSize::new(2, 1, 8, 16));
        let size = size.with_cell_size(9, 18);
        assert_eq!(size, TermSize::new(2, 1, 9, 18));
    }
}
