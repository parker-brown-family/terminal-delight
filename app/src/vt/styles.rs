//! Room in rio-vt's style table, kept at TD's boundary (issue 836, item 8).
//!
//! rio-vt keeps a cell's colours and attributes in a table per grid and stores
//! a 16-bit id in the cell, so the table holds 65,535 styles. Since 0.5.32 the
//! core frees the ids no cell uses any more, but a history that really holds
//! more distinct styles than that keeps every id in use, and from then on each
//! new style is drawn in the default instead: 70,000 truecolour cells in
//! history, then `ESC[31m`, and the red text comes out in the terminal's own
//! foreground.
//!
//! TD keeps room in the table before the parser reads more output. It hands
//! the parser at most [`PIECE`] bytes at a time, and a piece can add at most
//! two styles for each escape it carries: the cursor's style, and the
//! background-only style an erase derives from it. So the guard knows the most
//! a piece can take. When the table might not have that much room, it counts
//! the styles cells use, and if more than [`KEEP`] are in use, the oldest
//! history gives up its styles, a row at a time, oldest first, until no more
//! than [`KEEP`] are. Those rows keep their text and lose their colour and
//! attributes. Nothing on the screen is touched. What a program draws now is
//! drawn in its own colours; the price is the colour of the oldest history,
//! and it is paid only once history holds more styles than the table can.

use rio_vt::crosswords::grid::{Dimensions, Grid};
use rio_vt::crosswords::pos::Line as RLine;
use rio_vt::crosswords::square::Square;
use rio_vt::crosswords::style::DEFAULT_STYLE_ID;

/// The most bytes the parser reads between two looks at the table.
pub(super) const PIECE: usize = 4 * 1024;

/// Ids the table can hand out besides the default's.
const IDS: usize = u16::MAX as usize - 1;

/// Styles the cells may still use once the oldest history has given some up:
/// all the table but room for two pieces of nothing but escapes (and the two
/// a cursor may be holding), so history keeps as much colour as it can and
/// two pieces in a row never both need a count.
pub(super) const KEEP: usize = IDS - 2 * (2 * PIECE) - 2;

/// How many new styles the table is known to have room for.
#[derive(Default)]
pub(super) struct StyleRoom {
    /// From the last count, less what every piece since could have taken.
    /// `None` before the first count.
    spare: Option<usize>,
}

impl StyleRoom {
    /// Make sure the table has room for every style `piece` could add, before
    /// the parser reads it.
    pub(super) fn before(&mut self, grid: &mut Grid<Square>, piece: &[u8]) {
        // Every escape is at least a byte, so this is the most without
        // reading the piece, and almost always the table has that much room
        // left to grow.
        if grid.styles().len() + 2 * piece.len() < IDS {
            return;
        }
        let most = 2 * memchr::memchr2_iter(0x1b, 0x9b, piece).count();
        if grid.styles().len() + most < IDS {
            return;
        }
        if let Some(spare) = self.spare.as_mut() {
            if *spare >= most {
                *spare -= most;
                return;
            }
        }
        let in_use = make_room(grid);
        // Two more for a style a cursor took up before this piece and has
        // not written to a cell yet.
        self.spare = Some(IDS.saturating_sub(in_use + most + 2));
    }
}

/// A cell's style id, unless it is the default's or the cell has none.
fn style(square: &Square) -> Option<u16> {
    square
        .style_id_checked()
        .filter(|&id| id != DEFAULT_STYLE_ID)
}

/// How many cells use each style id, counted where rio-vt's own sweep counts
/// them: every row it stores, and both cursors. Returns the uses and how many
/// ids are in use.
fn uses(grid: &Grid<Square>) -> (Vec<u32>, usize) {
    let mut uses = vec![0u32; 1 << 16];
    let mut add = |square: &Square| {
        if let Some(id) = style(square) {
            uses[id as usize] += 1;
        }
    };
    for row in grid.raw.rows().filter(|row| row.has_styles) {
        row.inner.iter().for_each(&mut add);
    }
    add(&grid.cursor.template);
    add(&grid.saved_cursor.template);
    let in_use = uses.iter().filter(|&&n| n > 0).count();
    (uses, in_use)
}

/// Give back every id no cell uses, and, if more than [`KEEP`] are still in
/// use, take the styles off the oldest history until no more than that are.
/// Returns how many ids are in use after.
pub(super) fn make_room(grid: &mut Grid<Square>) -> usize {
    let (_, in_use) = uses(grid);
    if in_use <= KEEP {
        grid.reclaim_styles();
        return in_use;
    }
    // Rows the ring keeps past history's end, for a scrollback that grows
    // again, still hold their ids, and are older than any history line. They
    // go back to the pool of empty rows.
    grid.raw.truncate();
    let (mut uses, mut in_use) = uses(grid);
    for back in (1..=grid.history_size()).rev() {
        if in_use <= KEEP {
            break;
        }
        let row = &mut grid[RLine(-(back as i32))];
        if !row.has_styles {
            continue;
        }
        for square in row.inner.iter_mut() {
            if let Some(id) = style(square) {
                let n = &mut uses[id as usize];
                *n -= 1;
                if *n == 0 {
                    in_use -= 1;
                }
                square.set_style_id(DEFAULT_STYLE_ID);
            }
        }
        row.has_styles = false;
        row.dirty = true;
    }
    grid.reclaim_styles();
    in_use
}
