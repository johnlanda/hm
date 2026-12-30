//! The launch screen: the Belay title, played while the first queue is
//! read. It is a function of how far the sequence has run, so a test draws
//! any moment of it.
//!
//! The art is in `frames/`, drawn by `frames/generate.py`: 66 frames a
//! scene, one digit a pixel, on a canvas of 192 by 144 pixels whose middle
//! 96 by 48 is the picture. Two pixels, one above the other, make one
//! terminal cell, drawn as `▀` with the upper pixel as its colour and the
//! lower as its background. The picture is shown in the middle of the
//! window at the largest whole number of cells a pixel that fits it, and
//! the rest of the canvas fills the window around it. That takes 24-bit
//! colour and 96 by 24 cells; a terminal with less gets the knot and the
//! name as text.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::App;

const FRAME_MS: u64 = 70;
const FRAMES: usize = 66;
/// How long the sequence runs, in milliseconds. Its last frame stays for as
/// long as the queue is still being read.
pub const MILLIS: u64 = FRAME_MS * FRAMES as u64;

/// The smallest window, in cells, that the art is drawn in: its own size.
pub const ART: (u16, u16) = (96, 24);

/// The colours of the digits: six from graphite to ivory, the orange and
/// its highlight.
const COLORS: [u32; 9] = [
    0x20211f, 0x353632, 0x50514a, 0x989a91, 0xbfc4c3, 0xe0dfd6, 0xf7f6eb, 0xff5b13, 0xff9b55,
];

/// The climb to the top.
const ASCENT: &str = include_str!("frames/Ascent.txt");
/// The same climb with a fall, held by the rope.
const CATCH: &str = include_str!("frames/Catch.txt");

/// The figure eight knot, the mark of the tool: 33 by 9 pixels.
pub const KNOT: [&str; 9] = [
    "..........#####...#####..........",
    ".........#....##.##....#.........",
    "........#......#........#........",
    "..............#.#.......#........",
    "##############..#..####.#.#######",
    "..................#.....#........",
    "........#.......##......#........",
    ".........#....###.#....#.........",
    "..........#####...#####..........",
];

/// The canvas in pixels, and where the picture's top left corner is on it.
const CANVAS: (usize, usize) = (192, 144);
const PICTURE_AT: (usize, usize) = (48, 48);

/// The pixels of one frame, a digit each, row after row. In the file a row
/// is a line of runs: a digit, then a character whose code is 32 more than
/// the run's length; a blank line ends a frame.
fn pixels(fall: bool, index: usize) -> Vec<u8> {
    let scene = if fall { CATCH } else { ASCENT };
    let frame = scene.split("\n\n").nth(index.min(FRAMES - 1)).unwrap_or("");
    let mut out = Vec::with_capacity(CANVAS.0 * CANVAS.1);
    for row in frame.lines() {
        for [digit, length] in row.as_bytes().as_chunks::<2>().0 {
            out.extend(std::iter::repeat_n(*digit, (*length - 32) as usize));
        }
    }
    out
}

/// Which frame is shown at `progress`.
fn frame_at(progress: f32) -> usize {
    ((progress.max(0.0) * FRAMES as f32) as usize).min(FRAMES - 1)
}

/// Draw the frame over the whole of `area`, the picture in its middle. A
/// window larger than the canvas at this scale repeats the canvas's edge.
fn draw_art(buf: &mut Buffer, area: Rect, data: &[u8]) {
    // Cells a pixel across; a pixel is half a cell high, so as many half
    // cells down.
    let scale = (area.width / 96).min(area.height / 24).max(1) as i32;
    let left = (area.width as i32 - 96 * scale) / 2;
    let top = (area.height as i32 * 2 - 48 * scale) / 2;
    let color = |cx: i32, half: i32| {
        let x = PICTURE_AT.0 as i32 + (cx - left).div_euclid(scale);
        let y = PICTURE_AT.1 as i32 + (half - top).div_euclid(scale);
        let x = x.clamp(0, CANVAS.0 as i32 - 1) as usize;
        let y = y.clamp(0, CANVAS.1 as i32 - 1) as usize;
        Color::from_u32(COLORS[(data[y * CANVAS.0 + x] - b'0') as usize])
    };
    for cy in 0..area.height {
        for cx in 0..area.width {
            let cell = &mut buf[(area.x + cx, area.y + cy)];
            cell.reset();
            cell.set_char('▀')
                .set_fg(color(cx as i32, cy as i32 * 2))
                .set_bg(color(cx as i32, cy as i32 * 2 + 1));
        }
    }
}

/// The knot in half blocks, five lines of 33 characters, in one colour.
pub fn knot_lines() -> Vec<String> {
    let on = |row: usize, x: usize| KNOT.get(row).is_some_and(|r| r.as_bytes()[x] == b'#');
    (0..5)
        .map(|y| {
            (0..33)
                .map(|x| match (on(2 * y, x), on(2 * y + 1, x)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                })
                .collect()
        })
        .collect()
}

fn brand(app: &App) -> Style {
    if app.true_color {
        Style::new().fg(Color::Rgb(0xff, 0x5b, 0x13))
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    }
}

/// What to say once the sequence is over and the window still cannot open;
/// nothing before that.
pub fn waiting(app: &App, progress: f32) -> Option<&'static str> {
    (progress >= 1.0 && !app.loaded && app.queue_error.is_none()).then_some("reading the queue")
}

/// The screen for a terminal that cannot show the art: the knot, the name
/// and the status line.
pub fn text_lines(app: &App, progress: f32, width: usize) -> Vec<Line<'static>> {
    let center = |text: String, style: Style| {
        let pad = width.saturating_sub(Span::raw(text.as_str()).width()) / 2;
        Line::styled(format!("{}{text}", " ".repeat(pad)), style)
    };
    let mut out = Vec::new();
    if width >= 33 {
        // The rope is drawn through the knot from the left.
        let shown = (progress.clamp(0.0, 1.0) / 0.6 * 33.0) as usize;
        for line in knot_lines() {
            let line: String = line.chars().take(shown).collect();
            out.push(center(super::view::pad_cells(&line, 33), brand(app)));
        }
        out.push(Line::default());
    }
    out.push(center(
        "B E L A Y".into(),
        Style::new().add_modifier(Modifier::BOLD),
    ));
    let tagline = "safe automation: the agent climbs, you hold the rope";
    if width >= Span::raw(tagline).width() {
        out.push(center(tagline.into(), Style::new().fg(Color::DarkGray)));
    }
    out.push(Line::default());
    out.push(center(
        waiting(app, progress).unwrap_or("").into(),
        Style::new().fg(Color::DarkGray),
    ));
    out
}

pub fn draw(f: &mut Frame, app: &App, progress: f32) {
    let area = f.area();
    if app.true_color && area.width >= ART.0 && area.height >= ART.1 {
        draw_art(f.buffer_mut(), area, &pixels(app.fall, frame_at(progress)));
        if let Some(text) = waiting(app, progress) {
            // Written over the picture's last row, on the picture's colours.
            let cells = Span::raw(text).width() as u16;
            let mut x = area.x + area.width.saturating_sub(cells) / 2;
            let y = area.y + area.height - 1;
            for c in text.chars() {
                let cell = &mut f.buffer_mut()[(x, y)];
                let ground = cell.bg;
                cell.set_char(c)
                    .set_fg(Color::from_u32(COLORS[3]))
                    .set_bg(ground);
                x += Span::raw(c.to_string()).width() as u16;
            }
        }
        return;
    }
    let width = area.width.saturating_sub(4).min(72);
    let lines = text_lines(app, progress, width as usize);
    let height = (lines.len() as u16).min(area.height);
    let at = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    f.render_widget(Paragraph::new(lines), at);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scene_has_66_frames_of_the_canvas_in_digits() {
        for fall in [false, true] {
            let scene = if fall { CATCH } else { ASCENT };
            assert_eq!(scene.split("\n\n").count(), FRAMES);
            for index in 0..FRAMES {
                let frame = pixels(fall, index);
                assert_eq!(frame.len(), CANVAS.0 * CANVAS.1, "frame {index}");
                assert!(frame.iter().all(|b| (b'0'..=b'8').contains(b)));
            }
        }
    }

    #[test]
    fn the_fall_starts_as_the_climb_and_then_differs() {
        assert_eq!(pixels(true, 12), pixels(false, 12));
        assert_ne!(pixels(true, 40), pixels(false, 40));
        // Past the end, the last frame holds.
        assert_eq!(frame_at(0.0), 0);
        assert_eq!(frame_at(1.0), 65);
        assert_eq!(frame_at(7.5), 65);
    }

    #[test]
    fn the_knot_is_the_one_the_climb_ends_on() {
        let last = pixels(false, 65);
        for (y, row) in KNOT.iter().enumerate() {
            for (x, c) in row.bytes().enumerate() {
                let at = (PICTURE_AT.1 + 30 + y) * CANVAS.0 + PICTURE_AT.0 + 32 + x;
                let orange = matches!(last[at], b'7' | b'8');
                assert_eq!(orange, c == b'#', "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn the_rope_and_the_cliff_run_the_whole_height_of_the_canvas() {
        for fall in [false, true] {
            for index in [0, 20, 40] {
                let frame = pixels(fall, index);
                for y in 0..CANVAS.1 {
                    let row = &frame[y * CANVAS.0..(y + 1) * CANVAS.0];
                    // Within the picture the climber can hide the rope.
                    let outside = !(PICTURE_AT.1..PICTURE_AT.1 + 48).contains(&y);
                    let rope = row.contains(&b'7');
                    assert!(rope || !outside, "no rope in row {y} of frame {index}");
                    assert_ne!(row[CANVAS.0 - 1], b'0', "sky at the right of row {y}");
                }
            }
        }
    }
}
