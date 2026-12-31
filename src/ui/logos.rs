//! Razor-sharp 20×20 half-block (`▀`/`▄`/`█`) truecolor brand logos rendered
//! directly into `ratatui::buffer::Buffer` (20 columns × 10 rows, 1:1 square
//! pixels). Uses pure opaque pixels with zero blurred alpha halo.
use crate::ai::Provider;
use crate::ui::theme::Theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

pub const LOGO_W: u16 = 20;
pub const LOGO_H: u16 = 10;

/// Draws a 20×20 pixel brand logo into `r` (up to 20×10 cells) over `bg`.
pub fn draw(b: &mut Buffer, r: Rect, p: Option<Provider>, bg: Color, t: &Theme) {
    blit(b, r, &pixels(p, t), bg);
}

fn blit(b: &mut Buffer, r: Rect, grid: &[[Option<Color>; 20]; 20], bg: Color) {
    let rows = (r.height as usize).min(10);
    let cols = (r.width as usize).min(20);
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

/// The mark of bqx: the b and the q are one shape, turned by half a circle around the x.
/// `scripts/logo.py` draws the same one for paper.
const BQX: [&str; 20] = [
    "bbb...........",
    "bbb...........",
    "bbb...........",
    "bbb..bbbb.....",
    "bbbbbbbbbbb...",
    "bbbbbbbbbb.q..",
    "bbbbb.....qqq.",
    "bbbb......qqqq",
    "bbb..x..x..qqq",
    "bbb...xx...qqq",
    "bbb...xx...qqq",
    "bbb..x..x..qqq",
    "bbbb......qqqq",
    ".bbb.....qqqqq",
    "..b.qqqqqqqqqq",
    "...qqqqqqqqqqq",
    ".....qqqq..qqq",
    "...........qqq",
    "...........qqq",
    "...........qqq",
];
pub const BQX_W: u16 = 14;

/// The mark of bqx in the colours of the theme, `BQX_W` × `LOGO_H` cells.
pub fn bqx(b: &mut Buffer, r: Rect, bg: Color, t: &Theme) {
    let grid = raster(BQX, |ch, _, _| match ch {
        'b' => Some(t.accent2),
        'q' => Some(t.accent),
        'x' => Some(t.text),
        _ => None,
    });
    blit(b, r, &grid, bg);
}

/// The name of bqx where there is one line only: its letters wear the colours of the mark.
pub fn name(t: &Theme) -> [(&'static str, Style); 3] {
    [("b", t.bold(t.accent2)), ("q", t.bold(t.accent)), ("x", t.bold(t.text))]
}

/// Brand accent color used for headers, borders, and active pills.
pub fn brand_color(p: Option<Provider>, t: &Theme) -> Color {
    let raw = match p {
        None => return t.dim,
        Some(Provider::Ollama) => {
            if t.is_light() {
                Color::Rgb(34, 40, 52)
            } else {
                Color::Rgb(240, 244, 248)
            }
        }
        Some(Provider::ClaudeCli | Provider::Anthropic) => Color::Rgb(217, 119, 87),
        Some(Provider::CodexCli | Provider::OpenAi) => Color::Rgb(16, 163, 127),
        Some(Provider::Antigravity) => Color::Rgb(66, 153, 255),
    };
    t.adapt(raw)
}

fn pixels(p: Option<Provider>, t: &Theme) -> [[Option<Color>; 20]; 20] {
    let mut grid = match p {
        None => raster(NO_AI, |ch, _, _| match ch {
            '#' => Some(t.dim),
            '/' => Some(t.bad),
            _ => None,
        }),
        Some(Provider::ClaudeCli | Provider::Anthropic) => raster(CLAUDE, |ch, _, _| match ch {
            '#' => Some(Color::Rgb(217, 119, 87)),
            _ => None,
        }),
        Some(Provider::CodexCli | Provider::OpenAi) => raster(OPENAI, |ch, x, y| match ch {
            '#' => {
                let k = (x + y) as f32 / 38.0;
                Some(lerp_rgb((52, 211, 153), (16, 163, 127), k))
            }
            _ => None,
        }),
        Some(Provider::Antigravity) => antigravity_pixels(),
        Some(Provider::Ollama) => {
            let fg = if t.is_light() { Color::Rgb(34, 40, 52) } else { Color::Rgb(244, 247, 252) };
            raster(OLLAMA, |ch, _, _| match ch {
                '#' => Some(fg),
                _ => None,
            })
        }
    };
    if !t.blends() {
        for row in &mut grid {
            for cell in row.iter_mut().flatten() {
                *cell = t.adapt(*cell);
            }
        }
    }
    grid
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color::Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn raster(rows: [&str; 20], color: impl Fn(char, usize, usize) -> Option<Color>) -> [[Option<Color>; 20]; 20] {
    let mut out = [[None; 20]; 20];
    for (y, row) in rows.iter().enumerate() {
        for (x, ch) in row.chars().take(20).enumerate() {
            out[y][x] = color(ch, x, y);
        }
    }
    out
}

/// Official Claude `#D97757` asymmetric sunburst SVG (20×20 crisp binary raster).
const CLAUDE: [&str; 20] = [
    ".....##....#........",
    ".....##....##.......",
    ".....###...#...##...",
    "......##..##..###...",
    "..##..###.##..###...",
    "..###..##.##.###....",
    "...############.....",
    ".....##########.....",
    "......########.#####",
    "#####..############.",
    ".##############.....",
    ".......#############",
    ".....#########...###",
    "....###.#######.....",
    "..###..##.#.####....",
    "..#...##.##.##.##...",
    ".....##..##..##..#..",
    ".....#...##...##....",
    ".........##.........",
    ".........#..........",
];

/// Official OpenAI 6-petal interlocking blossom SVG (20×20 crisp binary raster).
const OPENAI: [&str; 20] = [
    "......#####.........",
    ".....##...#####.....",
    "....##....#######...",
    "....#...###.....##..",
    "..###..##...#....#..",
    ".####.##...####..##.",
    "##.##.##.###..#####.",
    "#..##.#######...###.",
    "#..##.##....##....#.",
    "#..##.##....####..##",
    "##..####....##.##..#",
    ".#....##....##.##..#",
    ".###...#######.##..#",
    ".#####..###.##.##.##",
    ".##..####...##.####.",
    "..#....#...##..###..",
    "..##.....###...#....",
    "...#######....##....",
    ".....#####...##.....",
    ".........#####......",
];

/// Official Ollama line-art llama SVG (20×20 crisp binary raster).
const OLLAMA: [&str; 20] = [
    ".....##......##.....",
    "....####....####....",
    "....#.##.##.##.#....",
    "....#..######..#....",
    "....####....####....",
    "....###......###....",
    "...##..........##...",
    "..##............##..",
    "..##.##......##.##..",
    "..##....####....##..",
    "...#...#.##.#...#...",
    "...#...#....#...#...",
    "..##....####....##..",
    "..##............##..",
    "..##............##..",
    "...#............#...",
    "...##..........##...",
    "...#............#...",
    "...#............#...",
    "...#............#...",
];

/// Official Google Antigravity sweeping A-arch SVG (20×20 vivid 4-color raster).
fn antigravity_pixels() -> [[Option<Color>; 20]; 20] {
    #[rustfmt::skip]
    const RAW: [[Option<(u8, u8, u8)>; 20]; 20] = [
        [None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None],
        [None, None, None, None, None, None, None, None, Some((238,184,42)), Some((248,158,44)), Some((252,120,54)), Some((252,86,62)), None, None, None, None, None, None, None, None],
        [None, None, None, None, None, None, None, Some((198,200,58)), Some((214,182,58)), Some((224,154,64)), Some((236,124,68)), Some((248,96,68)), Some((250,76,66)), None, None, None, None, None, None, None],
        [None, None, None, None, None, None, Some((154,204,78)), Some((168,194,78)), Some((178,176,84)), Some((194,154,88)), Some((212,128,86)), Some((230,104,80)), Some((244,86,74)), Some((246,74,74)), None, None, None, None, None, None],
        [None, None, None, None, None, None, Some((120,200,96)), Some((124,188,108)), Some((134,172,118)), Some((152,152,122)), Some((176,130,118)), Some((200,110,108)), Some((224,94,96)), Some((238,80,86)), None, None, None, None, None, None],
        [None, None, None, None, None, Some((92,198,116)), Some((96,192,122)), Some((96,178,138)), Some((100,164,152)), Some((114,148,158)), Some((138,132,156)), Some((166,118,146)), Some((194,102,130)), Some((218,88,112)), Some((226,82,106)), None, None, None, None, None],
        [None, None, None, None, None, Some((72,192,134)), Some((76,184,148)), Some((74,170,168)), Some((76,158,184)), Some((84,146,192)), Some((104,134,190)), Some((128,122,182)), Some((158,110,166)), Some((186,100,148)), Some((204,92,134)), None, None, None, None, None],
        [None, None, None, None, None, Some((58,184,156)), Some((60,174,176)), Some((58,162,196)), Some((60,152,212)), Some((66,142,220)), Some((80,136,220)), Some((100,128,214)), Some((126,120,200)), Some((154,112,182)), Some((178,104,162)), None, None, None, None, None],
        [None, None, None, None, Some((50,176,174)), Some((54,172,182)), Some((54,162,202)), Some((54,152,220)), Some((54,144,234)), Some((58,140,240)), Some((66,136,242)), Some((80,132,238)), Some((100,128,228)), Some((124,122,214)), Some((148,116,198)), Some((156,114,190)), None, None, None, None],
        [None, None, None, None, Some((48,170,188)), Some((52,162,204)), Some((52,154,224)), Some((50,146,238)), Some((50,140,248)), Some((52,138,252)), Some((58,136,254)), Some((68,134,252)), Some((82,132,246)), Some((100,130,236)), Some((120,126,224)), Some((134,122,214)), None, None, None, None],
        [None, None, None, None, Some((46,160,206)), Some((48,152,224)), Some((48,146,240)), Some((49,140,250)), Some((49,136,255)), Some((50,135,255)), Some((54,134,255)), Some((60,134,255)), Some((70,134,254)), Some((82,134,250)), Some((98,134,244)), Some((112,132,234)), None, None, None, None],
        [None, None, None, None, Some((46,154,222)), Some((48,146,238)), Some((49,141,250)), Some((49,138,255)), None, None, None, None, Some((62,136,255)), Some((70,136,255)), Some((82,136,254)), Some((96,136,248)), None, None, None, None],
        [None, None, None, Some((44,150,226)), Some((46,146,238)), Some((47,141,248)), Some((48,138,255)), None, None, None, None, None, None, Some((64,136,255)), Some((70,138,255)), Some((80,138,254)), Some((88,138,250)), None, None, None],
        [None, None, None, Some((43,146,234)), Some((46,142,246)), Some((47,138,254)), None, None, None, None, None, None, None, None, Some((62,136,255)), Some((70,138,255)), Some((76,138,255)), None, None, None],
        [None, None, None, Some((43,142,244)), Some((46,138,252)), Some((47,136,255)), None, None, None, None, None, None, None, None, Some((58,136,255)), Some((62,138,255)), Some((68,138,255)), None, None, None],
        [None, None, Some((42,140,244)), Some((45,138,252)), Some((46,136,255)), None, None, None, None, None, None, None, None, None, None, Some((56,136,255)), Some((62,138,255)), Some((64,136,255)), None, None],
        [None, Some((42,140,248)), Some((44,139,252)), Some((46,136,255)), None, None, None, None, None, None, None, None, None, None, None, None, Some((55,136,255)), Some((59,136,255)), Some((60,136,255)), None],
        [None, Some((44,138,252)), Some((46,136,255)), Some((47,136,255)), None, None, None, None, None, None, None, None, None, None, None, None, Some((53,136,255)), Some((54,136,255)), Some((55,136,255)), None],
        [Some((44,137,252)), Some((46,136,255)), None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, Some((52,135,255)), Some((54,135,255))],
        [None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None],
    ];
    let mut out = [[None; 20]; 20];
    for y in 0..20 {
        for x in 0..20 {
            out[y][x] = RAW[y][x].map(|(r, g, b)| Color::Rgb(r, g, b));
        }
    }
    out
}

/// Crisp 20×20 No AI prohibition emblem.
const NO_AI: [&str; 20] = [
    "......########......",
    "....############....",
    "...####......####...",
    "..###..........###..",
    ".###............###.",
    ".##../...........##.",
    "##..../...........##",
    "##...../..........##",
    "##....../.........##",
    "##......./........##",
    "##......../.......##",
    "##........./......##",
    "##........../.....##",
    "##.........../....##",
    ".##.........../..##.",
    ".###............###.",
    "..###..........###..",
    "...####......####...",
    "....############....",
    "......########......",
];
