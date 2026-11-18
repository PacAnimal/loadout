//! Joins light box-drawing lines that meet: a `│` ending on a `─` makes it `┬`/`┴`, and so on.
//! Panels, rules and dividers are drawn separately, each with plain line glyphs; this pass gives the
//! cells where they meet the junction glyph, so the lines connect in the terminal and the GUI alike.

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;

const UP: u8 = 1;
const DOWN: u8 = 2;
const LEFT: u8 = 4;
const RIGHT: u8 = 8;

/// The arms of a light line glyph (a rounded corner has those of the sharp one).
fn arms(symbol: &str) -> Option<u8> {
    Some(match symbol {
        "─" => LEFT | RIGHT,
        "│" => UP | DOWN,
        "┌" | "╭" => DOWN | RIGHT,
        "┐" | "╮" => DOWN | LEFT,
        "└" | "╰" => UP | RIGHT,
        "┘" | "╯" => UP | LEFT,
        "├" => UP | DOWN | RIGHT,
        "┤" => UP | DOWN | LEFT,
        "┬" => DOWN | LEFT | RIGHT,
        "┴" => UP | LEFT | RIGHT,
        "┼" => UP | DOWN | LEFT | RIGHT,
        "╴" => LEFT,
        "╵" => UP,
        "╶" => RIGHT,
        "╷" => DOWN,
        _ => return None,
    })
}

/// The sharp light glyph with exactly these arms.
fn glyph(arms: u8) -> &'static str {
    match arms {
        a if a == LEFT | RIGHT => "─",
        a if a == UP | DOWN => "│",
        a if a == DOWN | RIGHT => "┌",
        a if a == DOWN | LEFT => "┐",
        a if a == UP | RIGHT => "└",
        a if a == UP | LEFT => "┘",
        a if a == UP | DOWN | RIGHT => "├",
        a if a == UP | DOWN | LEFT => "┤",
        a if a == DOWN | LEFT | RIGHT => "┬",
        a if a == UP | LEFT | RIGHT => "┴",
        a if a == UP | DOWN | LEFT | RIGHT => "┼",
        a if a == LEFT => "╴",
        a if a == UP => "╵",
        a if a == RIGHT => "╶",
        _ => "╷",
    }
}

/// Gives each line cell in `area` an arm toward every neighbouring line cell whose arm points at it.
/// Arms are only added, from a snapshot taken first; a cell that gains none keeps its glyph, so a
/// rounded corner stays rounded unless something joins it. Text, heavy lines and cells left to the
/// terminal (`Skip`: sized text, image placements) are left alone.
pub fn join_lines(buf: &mut Buffer, area: Rect) {
    let area = area.intersection(buf.area);
    let (w, h) = (usize::from(area.width), usize::from(area.height));
    let snap: Vec<Option<u8>> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            let c = &buf[(area.x + x as u16, area.y + y as u16)];
            if c.diff_option == CellDiffOption::Skip {
                None
            } else {
                arms(c.symbol())
            }
        })
        .collect();
    let at = |x: usize, y: usize| snap[y * w + x].unwrap_or(0);
    for y in 0..h {
        for x in 0..w {
            let Some(own) = snap[y * w + x] else {
                continue;
            };
            let mut add = 0;
            if y > 0 && at(x, y - 1) & DOWN != 0 {
                add |= UP;
            }
            if y + 1 < h && at(x, y + 1) & UP != 0 {
                add |= DOWN;
            }
            if x > 0 && at(x - 1, y) & RIGHT != 0 {
                add |= LEFT;
            }
            if x + 1 < w && at(x + 1, y) & LEFT != 0 {
                add |= RIGHT;
            }
            if add & !own == 0 {
                continue;
            }
            buf[(area.x + x as u16, area.y + y as u16)].set_symbol(glyph(own | add));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Color, Style};

    fn buf(rows: &[&str]) -> Buffer {
        let w = rows[0].chars().count() as u16;
        let mut b = Buffer::empty(Rect::new(0, 0, w, rows.len() as u16));
        for (y, r) in rows.iter().enumerate() {
            for (x, ch) in r.chars().enumerate() {
                b[(x as u16, y as u16)].set_symbol(&ch.to_string());
            }
        }
        b
    }

    fn rows(b: &Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect())
            .collect()
    }

    fn joined(input: &[&str]) -> Vec<String> {
        let mut b = buf(input);
        let area = b.area;
        join_lines(&mut b, area);
        rows(&b)
    }

    #[test]
    fn each_junction_forms() {
        assert_eq!(joined(&["───", " │ "]), ["─┬─", " │ "]);
        assert_eq!(joined(&[" │ ", "───"]), [" │ ", "─┴─"]);
        assert_eq!(joined(&[" │ ", "───", " │ "]), [" │ ", "─┼─", " │ "]);
        assert_eq!(joined(&["│  ", "│──", "│  "]), ["│  ", "├──", "│  "]);
        assert_eq!(joined(&["  │", "──│", "  │"]), ["  │", "──┤", "  │"]);
        // both lines meet: each gains the arm toward the other
        assert_eq!(joined(&["┐ ", "│─"]), ["┐ ", "├─"]);
    }

    #[test]
    fn a_rounded_corner_turns_sharp_only_when_joined() {
        assert_eq!(joined(&["╭──╮", "╰──╯"]), ["╭──╮", "╰──╯"]);
        assert_eq!(joined(&["╭─", "│ ", "╰─", "│ "]), ["╭─", "│ ", "├─", "│ "]);
        assert_eq!(joined(&[" │", "─╮"]), [" │", "─┤"]);
    }

    #[test]
    fn parallel_lines_text_and_heavy_lines_stay() {
        for input in [
            &["││", "││"][..],
            &["──", "──"][..],
            &["─a─", " │ "][..],
            &["—", "│"][..],
            &["━━━", " │ "][..],
            &[" ┃ ", "───"][..],
            &["▾─", "│ "][..],
        ] {
            assert_eq!(joined(input), input, "{input:?}");
        }
    }

    #[test]
    fn skip_cells_and_style_are_kept() {
        let mut b = buf(&["───", " │ "]);
        b[(1, 0)].set_diff_option(CellDiffOption::Skip);
        let area = b.area;
        join_lines(&mut b, area);
        assert_eq!(rows(&b), ["───", " │ "]);
        let mut b = buf(&["───", " │ "]);
        let style = Style::new().fg(Color::Red).bg(Color::Blue);
        b[(1, 0)].set_style(style);
        let area = b.area;
        join_lines(&mut b, area);
        assert_eq!(b[(1, 0)].symbol(), "┬");
        assert_eq!(b[(1, 0)].style(), b[(1, 0)].style().patch(style));
        assert_eq!(b[(1, 0)].fg, Color::Red);
        assert_eq!(b[(1, 0)].bg, Color::Blue);
    }

    #[test]
    fn idempotent_and_order_independent() {
        let input = ["╭──┬──╮", "│  │  │", "├──┼──┤", "│  │  │", "╰──┴──╯"];
        let once = joined(&input);
        let twice = {
            let r: Vec<&str> = once.iter().map(String::as_str).collect();
            joined(&r)
        };
        assert_eq!(once, twice);
        // a grid drawn from plain lines: every crossing joins, read from the lines as drawn
        let plain = ["┌─────┐", "│  │  │", "│─────│", "│  │  │", "└─────┘"];
        assert_eq!(joined(&plain), ["┌──┬──┐", "│  │  │", "├──┼──┤", "│  │  │", "└──┴──┘"]);
    }

    #[test]
    fn only_the_area_is_joined() {
        let mut b = buf(&["───", " │ "]);
        join_lines(&mut b, Rect::new(0, 1, 3, 1));
        assert_eq!(rows(&b), ["───", " │ "]);
    }
}
