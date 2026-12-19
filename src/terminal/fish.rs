use std::fmt::Write as _;

pub(crate) const FISH_ROWS: usize = 7;
pub(crate) const FISH_WIDTH: usize = 2 * BODY.len() - 1;
const PERIOD_MS: u64 = 1600;

// Top and bottom of each stroke with the tail raised and lowered, respectively.
// The drawing uses the same pitch horizontally (two cells) and vertically (one row).
// Six drawing units correspond to half a terminal row.
type Stroke = [(u8, u8); 2];
const BODY: [Stroke; 14] = [
    [(17, 24), (58, 71)],
    [(18, 29), (41, 63)],
    [(17, 45), (36, 64)],
    [(34, 56), (25, 51)],
    [(30, 68), (22, 59)],
    [(26, 63), (20, 60)],
    [(19, 62), (13, 58)],
    [(14, 58), (7, 54)],
    [(10, 50), (4, 46)],
    [(9, 41), (2, 37)],
    [(8, 40), (1, 36)],
    [(9, 37), (2, 33)],
    [(12, 34), (12, 34)],
    [(19, 32), (19, 32)],
];
const FIN: Stroke = [(14, 21), (68, 78)];
const BELLY: [Stroke; 6] = [
    [(54, 62), (48, 59)],
    [(46, 63), (39, 59)],
    [(44, 63), (36, 59)],
    [(41, 61), (34, 57)],
    [(38, 56), (38, 56)],
    [(36, 46), (36, 46)],
];

fn paint(column: &mut [u8; FISH_ROWS * 2], stroke: Stroke, swing: f64, ink: u8) {
    let [(top, bottom), (low_top, low_bottom)] = stroke;
    let top = f64::from(top) * (1.0 - swing) + f64::from(low_top) * swing;
    let bottom = f64::from(bottom) * (1.0 - swing) + f64::from(low_bottom) * swing;
    for (i, cell) in column.iter_mut().enumerate() {
        let center = (i * 6 + 3) as f64;
        if (top..bottom).contains(&center) {
            *cell = ink;
        }
    }
}

// Keep full and half cells in the same palette, including terminals without true color.
fn shade(x: usize, width: usize) -> u8 {
    const OCEAN: [u8; 14] = [49, 50, 51, 45, 45, 39, 75, 75, 69, 105, 105, 141, 141, 183];
    OCEAN[x * (OCEAN.len() - 1) / width.saturating_sub(1).max(1)]
}

pub(crate) fn fish(ms: u64, energy: f64, color: bool) -> [String; FISH_ROWS] {
    draw(ms, energy, color, &[])
}

pub(crate) fn reacting(ms: u64, color: bool, trail: &[u8]) -> [String; FISH_ROWS] {
    let energy = trail.iter().rev().take(3).copied().max().unwrap_or(0);
    draw(ms, f64::from(energy) / 7., color, trail)
}

fn draw(ms: u64, energy: f64, color: bool, trail: &[u8]) -> [String; FISH_ROWS] {
    let angle = std::f64::consts::TAU * (ms % PERIOD_MS) as f64 / PERIOD_MS as f64;
    let swing = 0.5 * (1.0 - angle.cos()) * energy.clamp(0.0, 1.0);
    let mut rows: [String; FISH_ROWS] = Default::default();
    for (x, &stroke) in BODY.iter().enumerate() {
        // Carry recent audio peaks towards the tail while keeping the silhouette readable.
        let age = (BODY.len() - 1 - x) / 2;
        let peak = trail.iter().rev().nth(age).copied().unwrap_or(0);
        let lift = (peak / 3).min(2) * 3;
        let stroke = stroke.map(|(top, bottom)| (top.saturating_sub(lift), bottom));
        let tint = shade(x, BODY.len());
        let mut column = [0; FISH_ROWS * 2];
        if x >= BODY.len() - BELLY.len() {
            paint(&mut column, BELLY[x - (BODY.len() - BELLY.len())], swing, 1);
        }
        if x == 3 {
            paint(&mut column, FIN, swing, 2);
        }
        paint(&mut column, stroke, swing, 2);
        for (row, &[top, bottom]) in rows.iter_mut().zip(column.as_chunks::<2>().0) {
            // A whole cell for every stroke and exactly one empty cell between them.
            if x != 0 {
                row.push(' ');
            }
            // Fill the cell itself for a continuous stem even with terminal line padding.
            if color && top == bottom && top != 0 {
                let bg = if top == 2 { tint } else { 245 };
                let _ = write!(row, "\x1b[48;5;{bg}m \x1b[0m");
                continue;
            }
            if color && matches!((top, bottom), (2, 1) | (1, 2)) {
                let body = if top == 2 { '▀' } else { '▄' };
                let _ = write!(row, "\x1b[38;5;{tint};48;5;245m{body}\x1b[0m");
                continue;
            }
            let (glyph, ink) = match (top, bottom) {
                (0, 0) => (' ', 0),
                (top, bottom) if top == bottom => ('█', top),
                (top, bottom) if top > bottom => ('▀', top),
                (_, bottom) => ('▄', bottom),
            };
            if color && ink != 0 {
                let fg = if ink == 1 { 245 } else { tint };
                let _ = write!(row, "\x1b[38;5;{fg}m{glyph}\x1b[0m");
            } else {
                row.push(glyph);
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fish_keeps_fourteen_equally_spaced_strokes_throughout_the_cycle() {
        let at_rest = fish(0, 1.0, false);
        assert_ne!(at_rest, fish(800, 1.0, false));
        assert_eq!(at_rest, fish(1600, 1.0, false));
        assert_eq!(at_rest, fish(800, 0.0, false));
        for ms in (0..1600).step_by(25) {
            let rows = fish(ms, 1.0, false);
            let mut occupied = [false; 27];
            for (row, rest) in rows.iter().zip(&at_rest) {
                assert_eq!(row.chars().count(), occupied.len());
                assert!(row.chars().skip(24).eq(rest.chars().skip(24)));
                for (x, glyph) in row.chars().enumerate() {
                    occupied[x] |= glyph != ' ';
                }
            }
            for (x, &stroke) in occupied.iter().enumerate() {
                assert_eq!(stroke, x % 2 == 0, "time {ms}, column {x}");
            }
        }
    }
}
