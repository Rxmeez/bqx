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
    let grid = pixels(p, bg, t);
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

fn pixels(p: Option<Provider>, bg: Color, t: &Theme) -> [[Option<Color>; 14]; 14] {
    match p {
        None => raster(NO_AI, |ch, _, _| match ch {
            '#' => Some(t.dim),
            '/' => Some(t.bad),
            _ => None,
        }),
        Some(Provider::ClaudeCli | Provider::Anthropic) => alpha_raster(&CLAUDE_ALPHA, bg, |_, _| (217, 119, 87)),
        Some(Provider::CodexCli | Provider::OpenAi) => alpha_raster(&OPENAI_ALPHA, bg, |x, y| {
            let k = (x + y) as f32 / 26.0;
            lerp_rgb((52, 211, 153), (16, 163, 127), k)
        }),
        Some(Provider::Antigravity) => antigravity_pixels(),
        Some(Provider::Ollama) => alpha_raster(&OLLAMA_ALPHA, bg, |_, _| (241, 245, 249)),
    }
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn alpha_raster(alpha: &[[u8; 14]; 14], bg: Color, fg: impl Fn(usize, usize) -> (u8, u8, u8)) -> [[Option<Color>; 14]; 14] {
    let bg_rgb = match bg {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (20, 22, 32),
    };
    let mut out = [[None; 14]; 14];
    for y in 0..14 {
        for x in 0..14 {
            let a = alpha[y][x];
            if a >= 22 {
                // Slight gamma lift keeps thin vector strokes crisp on dark backgrounds.
                let t = (a as f32 / 255.0).powf(0.8);
                let (r, g, b) = lerp_rgb(bg_rgb, fg(x, y), t);
                out[y][x] = Some(Color::Rgb(r, g, b));
            }
        }
    }
    out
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

/// Official Claude SVG rasterized to 14×14 anti-aliased alpha coverage.
#[rustfmt::skip]
const CLAUDE_ALPHA: [[u8; 14]; 14] = [
    [  0,   6,   2, 170, 212,   2,   1,  70, 141,   1,   0,   0,   0,   0],
    [  0,   0,   0, 146, 255,  67,   1, 153, 208,   0,  24,  90,   4,   0],
    [  0,  77,  29,   3, 243, 196,   0, 176, 146,   0, 204, 255,  21,   0],
    [  0, 209, 248,  52,  81, 255,  43, 180,  89, 144, 255, 121,   3,   7],
    [  5,  24, 177, 255, 122, 212, 194, 178, 173, 255, 173,   0,   0,   0],
    [  0,   0,   0,  77, 228, 242, 253, 243, 255, 225,  34,  59, 111, 121],
    [129, 129, 113,  83, 104, 220, 253, 255, 254, 234, 204, 207, 181, 124],
    [ 92, 121, 134, 132, 119, 211, 255, 251, 253, 218, 175, 122,  75,  24],
    [  0,   0,   0,  23, 165, 198, 245, 255, 255, 184,  97, 178, 237, 213],
    [  5,  19, 147, 243, 120, 171, 181, 199, 244, 217, 137,   0,   0,  13],
    [  0,  99, 205,  28, 108, 177,  92, 132, 137, 205, 141, 183,  18,   0],
    [  0,   5,   0,  73, 248,  11, 145, 131,   3, 246, 114,  95,  91,   1],
    [  0,   0,   3, 173,  58,   0, 211, 108,   0,  78, 187,   0,   0,   0],
    [  0,   0,   1,   0,   0,   1, 196,  69,   1,   0,   0,   3,   1,   0],
];

/// Official OpenAI blossom SVG rasterized to 14×14 anti-aliased alpha coverage.
#[rustfmt::skip]
const OPENAI_ALPHA: [[u8; 14]; 14] = [
    [  0,   2,   1,  21, 176, 206, 197, 167,  56,  44,  17,   0,   1,   0],
    [  2,   0,   0, 193, 114,   0,  15, 201, 221, 175, 194, 127,   0,   2],
    [  0,   2, 140, 158,   0,  94, 205, 115,   4,   0,   7, 185, 126,   0],
    [ 25, 179, 228,  67,  85, 202,  22,  18, 167, 193,  58,   0, 194,  21],
    [183,  92, 119,  86, 103, 126, 115, 255, 106,  52, 195, 155, 186,  38],
    [211,   0, 140,  77,  85, 236, 120, 112, 184,  84,   0, 107, 239,  49],
    [208,   0, 150, 116,  95, 127,   0,   0, 118, 232, 179,  21,  72, 195],
    [195,  73,  21, 179, 232, 118,   0,   0, 127,  95, 116, 150,   0, 208],
    [ 49, 239, 107,   0,  84, 184, 112, 120, 236,  85,  77, 140,   0, 211],
    [ 38, 186, 155, 196,  52, 106, 255, 116, 126, 103,  86, 119,  92, 183],
    [ 21, 194,   0,  58, 193, 167,  18,  22, 202,  86,  68, 228, 179,  25],
    [  0, 126, 185,   7,   0,   4, 115, 205,  94,   0, 158, 140,   2,   0],
    [  2,   0, 126, 194, 175, 222, 202,  15,   0, 114, 193,   0,   0,   2],
    [  0,   1,   0,  17,  44,  56, 166, 197, 206, 176,  21,   1,   2,   0],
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

/// Official Ollama line-art llama SVG rasterized to 14×14 anti-aliased alpha coverage.
#[rustfmt::skip]
const OLLAMA_ALPHA: [[u8; 14]; 14] = [
    [  0,   2,   1, 166, 220,  16,   0,   0,  16, 220, 166,   1,   2,   0],
    [  2,   0,  44, 167, 137, 110,  60,  60, 111, 137, 167,  44,   0,   2],
    [  2,   1,  65, 141,  68, 245, 163, 163, 245,  68, 141,  65,   1,   2],
    [  3,   0,  54, 236, 200,  92,   0,   0,  92, 200, 236,  54,   0,   3],
    [  2,   9, 192,  90,  13,   0,   0,   0,   0,  13,  89, 192,   9,   2],
    [  0,  77, 164,   0,  10,   0,  47,  47,   0,  10,   0, 164,  77,   0],
    [  0,  94, 134,  38, 173, 118, 128, 128, 118, 172,  37, 134,  93,   0],
    [  0,  21, 207,  17,  77, 107,  39,  34, 108,  77,  17, 207,  21,   0],
    [  0,  37, 188,   5,  15, 141, 108, 107, 141,  15,   5, 188,  37,   0],
    [  0,  80, 152,   0,   1,  15,  72,  72,  15,   1,   0, 152,  80,   0],
    [  0,  51, 180,   4,   3,   0,   0,   0,   0,   3,   4, 180,  51,   0],
    [  1,   1, 202,  39,   0,   2,   3,   3,   2,   0,  39, 202,   1,   1],
    [  0,  35, 181,   3,   1,   0,   0,   0,   0,   1,   3, 181,  35,   0],
    [  0,  48, 176,   0,   2,   0,   0,   0,   0,   2,   0, 175,  48,   0],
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
