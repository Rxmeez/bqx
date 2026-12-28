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
        Some(Provider::Antigravity) => antigravity_pixels(),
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

/// Google Antigravity sweeping A-arch with exact 4-color mesh gradient
/// (yellow `#FBBC04`, red `#FC413D`, green `#00B95C`, blue `#3186FF`).
fn antigravity_pixels() -> [[Option<Color>; 14]; 14] {
    #[rustfmt::skip]
    const RAW: [[Option<(u8, u8, u8)>; 14]; 14] = [
        /*  0 ......##...... */ [None, None, None, None, None, None, Some((246,184,38)), Some((250,126,56)), None, None, None, None, None, None],
        /*  1 .....####..... */ [None, None, None, None, None, Some((218,200,52)), Some((244,174,56)), Some((252,118,64)), Some((250,76,62)), None, None, None, None, None],
        /*  2 ....######.... */ [None, None, None, None, Some((154,202,76)), Some((186,208,82)), Some((178,158,92)), Some((204,118,88)), Some((248,92,78)), Some((244,68,66)), None, None, None, None],
        /*  3 ....######.... */ [None, None, None, None, Some((88,196,104)), Some((108,186,124)), Some((118,154,140)), Some((154,126,134)), Some((198,100,114)), Some((230,78,86)), None, None, None, None],
        /*  4 ...########... */ [None, None, None, Some((48,188,128)), Some((74,192,148)), Some((74,166,174)), Some((84,150,192)), Some((108,134,192)), Some((146,114,174)), Some((194,100,148)), Some((210,84,118)), None, None, None],
        /*  5 ...########... */ [None, None, None, Some((42,180,152)), Some((58,180,190)), Some((56,154,214)), Some((58,146,232)), Some((72,138,232)), Some((98,126,216)), Some((148,122,204)), Some((174,104,172)), None, None, None],
        /*  6 ...########... */ [None, None, None, Some((44,168,188)), Some((50,158,220)), Some((50,146,244)), Some((54,144,255)), Some((62,142,255)), Some((76,134,248)), Some((104,130,234)), Some((132,122,212)), None, None, None],
        /*  7 ...########... */ [None, None, None, Some((46,156,220)), Some((49,148,246)), Some((49,138,252)), Some((50,136,255)), Some((54,136,255)), Some((64,136,255)), Some((80,138,255)), Some((104,136,248)), None, None, None],
        /*  8 ..###....###.. */ [None, None, Some((45,152,226)), Some((49,154,252)), Some((49,140,254)), None, None, None, None, Some((64,138,255)), Some((84,148,255)), Some((92,138,248)), None, None],
        /*  9 ..##......##.. */ [None, None, Some((44,146,238)), Some((49,150,255)), None, None, None, None, None, None, Some((68,146,255)), Some((76,138,254)), None, None],
        /* 10 ..##......##.. */ [None, None, Some((49,152,255)), Some((49,136,254)), None, None, None, None, None, None, Some((58,136,255)), Some((70,152,255)), None, None],
        /* 11 .##........##. */ [None, Some((46,144,248)), Some((49,144,255)), None, None, None, None, None, None, None, None, Some((58,142,255)), Some((60,140,255)), None],
        /* 12 ##..........## */ [Some((46,142,250)), Some((49,144,255)), None, None, None, None, None, None, None, None, None, None, Some((56,140,255)), Some((54,138,255))],
        /* 13 ##..........## */ [Some((49,140,255)), Some((49,138,255)), None, None, None, None, None, None, None, None, None, None, Some((52,138,255)), Some((49,136,255))],
    ];
    let mut out = [[None; 14]; 14];
    for y in 0..14 {
        for x in 0..14 {
            out[y][x] = RAW[y][x].map(|(r, g, b)| Color::Rgb(r, g, b));
        }
    }
    out
}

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
