use howl_ui::theme;
use nsh_core::prelude::*;

const GAP: f32 = theme::SPACE_4;
/// The game's line on a card, from the edge to the start of the person's
/// name, and to the edge from the mark's.
pub(super) const GAME_LEFT: f32 = theme::SPACE_4 + theme::SPACE_2;
pub(super) const GAME_RIGHT: f32 = theme::SPACE_5 + theme::ICON_SM + theme::SPACE_4;
/// Between the game's picture and its name.
pub(super) const GAME_GAP: f32 = theme::SPACE_4;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Grid {
    width: f32,
    pub height: f32,
    rows: usize,
    count: usize,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Cell {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Grid {
    pub fn fit(viewport: Size<Points>, count: usize) -> Self {
        let width = viewport.width.0;
        let height = viewport.height.0;
        let min_w = theme::MEMBER_CARD_MIN_WIDTH + GAP;
        let min_h = theme::MEMBER_CARD_MIN_HEIGHT + GAP;
        let columns = (((width + GAP) / min_w) as usize).max(1);
        let capacity = (((height + GAP) / min_h) as usize).max(1);
        // Aim for the card's natural aspect ratio. Only scroll when even the
        // densest arrangement would cut into a name or avatar.
        let ideal = if count == 2 {
            if width >= height { 1 } else { 2 }
        } else {
            let ratio = (height + GAP) / (width + GAP) * min_w / min_h;
            (count as f32 * ratio).sqrt().round() as usize
        };
        let rows = ideal
            .min(count)
            .min(capacity)
            .max(count.div_ceil(columns))
            .max(1);
        Self {
            width,
            height: height.max(rows as f32 * min_h - GAP),
            rows,
            count,
        }
    }

    pub fn cell(self, index: usize) -> Cell {
        // Distribute the remainder across the first rows. Each row fills
        // the width, including the shorter rows at the bottom.
        let base = self.count / self.rows;
        let extra = self.count % self.rows;
        let split = extra * (base + 1);
        let (first, start, columns) = if index < split {
            (0, 0, base + 1)
        } else {
            (extra, split, base.max(1))
        };
        let row = first + (index - start) / columns;
        let col = (index - start) % columns;
        let dx = (self.width + GAP) / columns as f32;
        let dy = (self.height + GAP) / self.rows as f32;
        Cell {
            x: col as f32 * dx,
            y: row as f32 * dy,
            width: dx - GAP,
            height: dy - GAP,
        }
    }
}

impl Cell {
    pub fn avatar(self) -> f32 {
        (self.width.min(self.height) * 0.38)
            .round()
            .clamp(theme::AVATAR_CARD_MIN, theme::AVATAR_CARD_MAX)
    }

    /// Whether the game's wide picture stands before its name, as high as
    /// the mark: it stays off the avatar's speaking ring, and the name has
    /// the picture's width at least, as one cut to a letter says nothing.
    pub fn holds_art(self) -> bool {
        let art = theme::game_width(theme::GAME_WIDE);
        let line = self.width - 2.0 * theme::BORDER_STRONG - GAME_LEFT - GAME_RIGHT;
        theme::SPACE_5 + theme::GAME_WIDE <= self.ring_top() && line - art - GAME_GAP >= art
    }

    /// How far under the card's edge the game's name starts where it stands
    /// alone: level with the mark across from it, or as much higher as a
    /// short card needs to keep the name off the avatar's speaking ring. In
    /// whole points, which no screen rounds onto the ring.
    pub fn game_top(self) -> f32 {
        let level = theme::SPACE_5 - theme::half(theme::FONT_NOTE.line - theme::ICON_SM);
        level.min((self.ring_top() - theme::FONT_NOTE.line).floor())
    }

    /// Where the ring around the avatar starts, under the card's edge.
    fn ring_top(self) -> f32 {
        let inside = self.height - 2.0 * theme::BORDER_STRONG;
        let (gap, line) = theme::ring(self.avatar());
        theme::half(inside - self.avatar() - theme::SPACE_6) - gap - line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picture goes with the name wherever both have room, and never
    /// on the smallest card, however wide or high a card is otherwise.
    #[test]
    fn only_a_card_with_room_holds_the_games_picture() {
        let least = (theme::MEMBER_CARD_MIN_WIDTH, theme::MEMBER_CARD_MIN_HEIGHT);
        for ((width, height), holds) in [
            (least, false),
            ((least.0, 400.), false),
            ((900., least.1), false),
            ((900., 156.), false),
            ((228., 180.), true),
            ((456., 632.), true),
            ((1100., 240.), true),
        ] {
            let cell = Cell {
                x: 0.,
                y: 0.,
                width,
                height,
            };
            assert_eq!(cell.holds_art(), holds, "{width} x {height}");
        }
    }

    #[test]
    fn rows_fill_the_stage_and_scroll_only_after_capacity() {
        for (width, height) in [(296., 108.), (312., 632.), (927., 618.), (1551.5, 337.5)] {
            let columns = ((width + GAP) / (theme::MEMBER_CARD_MIN_WIDTH + GAP)) as usize;
            let rows = ((height + GAP) / (theme::MEMBER_CARD_MIN_HEIGHT + GAP)) as usize;
            for n in 1..=128 {
                let grid = Grid::fit(size(px(width), px(height)), n);
                assert_eq!(grid.height > height, n > rows * columns);
                let (mut right, mut bottom) = (0., 0.);
                for i in 0..n {
                    let cell = grid.cell(i);
                    if cell.x == 0. {
                        if i > 0 {
                            assert!((width - right).abs() < 0.01);
                            assert!((cell.y - bottom - GAP).abs() < 0.01);
                        }
                        bottom = cell.y + cell.height;
                    } else {
                        assert!((cell.x - right - GAP).abs() < 0.01);
                        assert_eq!(cell.y + cell.height, bottom);
                    }
                    right = cell.x + cell.width;
                    assert!(cell.width >= theme::MEMBER_CARD_MIN_WIDTH);
                    assert!(cell.height >= theme::MEMBER_CARD_MIN_HEIGHT);
                    assert!(cell.avatar() + theme::SPACE_16 < cell.height);
                    let top = cell.game_top();
                    assert!(top > 0. && top + theme::FONT_NOTE.line <= cell.ring_top());
                    if cell.holds_art() {
                        let foot = theme::SPACE_5 + theme::GAME_WIDE;
                        assert!(foot <= cell.ring_top(), "{} x {}", cell.width, cell.height);
                    }
                }
                assert!((width - right).abs() < 0.01);
                assert!((grid.height - bottom).abs() < 0.01);
            }
        }
    }
}
