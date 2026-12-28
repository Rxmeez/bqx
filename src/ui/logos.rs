//! High-resolution 14×14 half-block (`▀`/`█`) truecolor brand logos rendered
//! directly into `ratatui::buffer::Buffer` (14 columns × 7 rows, 1:1 square
//! pixels in standard monospace terminals, zero external image dependencies).
use crate::ai::Provider;
use crate::ui::theme::Theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

pub const LOGO_W: u16 = 14;
pub const LOGO_H: u16 = 7;

/// Draws a 14×14 pixel brand logo into `r` (at least 14×7 cells) over `bg`.
pub fn draw(b: &mut Buffer, r: Rect, p: Option<Provider>, bg: Color, t: &Theme) {
    let grid = pixels(p, t);
    let rows = (r.height as usize).min(7);
    let cols = (r.width as usize).min(14);
    for cy in 0..rows {
        let top_y = cy * 2;
        let bot_y = top_y + 1;
        for cx in 0..cols {
            let top = grid[top_y][cx];
            let bot = grid[bot_y][cx];
            let (sym, st) = match (top, bot) {
                (None, None) => continue,
                (Some(c1), Some(c2)) if c1 == c2 => ("█", Style::new().fg(c1).bg(bg)),
                (Some(c1), Some(c2)) => ("▀", Style::new().fg(c1).bg(c2)),
                (Some(c1), None) => ("▀", Style::new().fg(c1).bg(bg)),
                (None, Some(c2)) => ("▄", Style::new().fg(c2).bg(bg)),
            };
            let x = r.x + cx as u16;
            let y = r.y + cy as u16;
            if let Some(cell) = b.cell_mut((x, y)) {
                cell.set_symbol(sym).set_style(st);
            }
        }
    }
}

/// Brand accent color used for headers, borders, and active pills.
pub fn brand_color(p: Option<Provider>, t: &Theme) -> Color {
    match p {
        None => t.dim,
        Some(Provider::Ollama) => Color::Rgb(226, 232, 240),
        Some(Provider::ClaudeCli | Provider::Anthropic) => Color::Rgb(217, 119, 87),
        Some(Provider::CodexCli | Provider::OpenAi) => Color::Rgb(16, 163, 127),
        Some(Provider::Antigravity) => Color::Rgb(96, 165, 250),
    }
}

fn pixels(p: Option<Provider>, t: &Theme) -> [[Option<Color>; 14]; 14] {
    match p {
        None => raster(NO_AI, |ch, _, _| match ch {
            '#' => Some(t.dim),
            '/' => Some(t.bad),
            _ => None,
        }),
        Some(Provider::ClaudeCli | Provider::Anthropic) => raster(CLAUDE, |ch, _, _| match ch {
            '#' => Some(Color::Rgb(217, 119, 87)),  // Anthropic terracotta
            '+' => Some(Color::Rgb(236, 152, 118)), // warm highlight hub
            _ => None,
        }),
        Some(Provider::CodexCli | Provider::OpenAi) => raster(OPENAI, |ch, x, y| match ch {
            '#' => {
                // Subtle emerald gradient from top-left to bottom-right.
                let k = (x + y) as f32 / 26.0;
                Some(lerp((52, 211, 153), (16, 163, 127), k))
            }
            _ => None,
        }),
        Some(Provider::Antigravity) => raster(ANTIGRAVITY, |ch, x, y| match ch {
            '#' => {
                // Signature Google Gemini / Antigravity blue -> indigo -> cyan gradient.
                let k = (x as f32 * 0.6 + y as f32 * 0.4) / 13.0;
                if k < 0.5 {
                    Some(lerp((66, 133, 244), (155, 114, 203), k * 2.0))
                } else {
                    Some(lerp((155, 114, 203), (56, 189, 248), (k - 0.5) * 2.0))
                }
            }
            '*' => Some(Color::Rgb(125, 211, 252)),
            _ => None,
        }),
        Some(Provider::Ollama) => raster(OLLAMA, |ch, _, _| match ch {
            '#' => Some(Color::Rgb(241, 245, 249)), // crisp white llama
            's' => Some(Color::Rgb(203, 213, 225)), // soft ear/chin shade
            'e' => Some(Color::Rgb(24, 28, 40)),    // eyes & muzzle
            _ => None,
        }),
    }
}

fn lerp(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn raster(rows: [&str; 14], color: impl Fn(char, usize, usize) -> Option<Color>) -> [[Option<Color>; 14]; 14] {
    let mut out = [[None; 14]; 14];
    for (y, row) in rows.iter().enumerate() {
        for (x, ch) in row.chars().take(14).enumerate() {
            out[y][x] = color(ch, x, y);
        }
    }
    out
}

/// Claude / Anthropic radiating 12-beam starburst spark.
const CLAUDE: [&str; 14] = [
    "......##......",
    "..#...##...#..",
    "...#..##..#...",
    "....#.##.#....",
    ".##..++++..##.",
    "...++####++...",
    "####+####+####",
    "####+####+####",
    "...++####++...",
    ".##..++++..##.",
    "....#.##.#....",
    "...#..##..#...",
    "..#...##...#..",
    "......##......",
];

/// OpenAI hexagonal 6-lobe interlocking blossom with hollow hex core.
const OPENAI: [&str; 14] = [
    "....######....",
    "..##......##..",
    ".##..####..##.",
    "#...#....#..##",
    "#..#..##..#..#",
    "#..#.#..#.#..#",
    ".##..#..#..##.",
    ".##..#..#..##.",
    "#..#.#..#.#..#",
    "#..#..##..#..#",
    "##..#....#...#",
    ".##..####..##.",
    "..##......##..",
    "....######....",
];

/// Antigravity / Gemini concave 4-point sparkle + companion star.
const ANTIGRAVITY: [&str; 14] = [
    "......##....*.",
    "......##...***",
    ".....####...*.",
    ".....####.....",
    "....######....",
    "..##########..",
    "##############",
    "##############",
    "..##########..",
    "....######....",
    ".....####.....",
    ".....####.....",
    "......##......",
    "......##......",
];

/// Ollama llama head silhouette (upright ears, rounded cheeks, dark eyes & nose).
const OLLAMA: [&str; 14] = [
    "...##....##...",
    "...#s....s#...",
    "...###..###...",
    "...########...",
    "..##########..",
    "..##e####e##..",
    "..##########..",
    "..####ee####..",
    "...###ss###...",
    "....######....",
    "....######....",
    "...########...",
    "...########...",
    "..##########..",
];

/// No AI prohibition emblem.
const NO_AI: [&str; 14] = [
    "....######....",
    "..##########..",
    ".###......###.",
    ".##./......##.",
    ".##../.....##.",
    "##..../.....##",
    "##...../....##",
    "##....../...##",
    "##......./..##",
    ".##......./##.",
    ".##........##.",
    ".###......###.",
    "..##########..",
    "....######....",
];
