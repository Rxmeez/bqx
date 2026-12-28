//! Sharp 16×16 half-block (`▀`/`▄`/`█`) truecolor brand logos rendered directly
//! into `ratatui::buffer::Buffer` (16 columns × 8 rows, 1:1 square pixels).
//! Rasterized from the official SVGs with BOX area sampling and steep S-curve
//! edge sharpening so strokes stay crisp with zero blurry halo.
use crate::ai::Provider;
use crate::ui::theme::Theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

pub const LOGO_W: u16 = 16;
pub const LOGO_H: u16 = 8;

/// Draws a 16×16 pixel brand logo into `r` (up to 16×8 cells) over `bg`.
pub fn draw(b: &mut Buffer, r: Rect, p: Option<Provider>, bg: Color, t: &Theme) {
    let grid = pixels(p, bg, t);
    let rows = (r.height as usize).min(8);
    let cols = (r.width as usize).min(16);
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
        Some(Provider::Ollama) => Color::Rgb(236, 240, 246),
        Some(Provider::ClaudeCli | Provider::Anthropic) => Color::Rgb(217, 119, 87),
        Some(Provider::CodexCli | Provider::OpenAi) => Color::Rgb(16, 163, 127),
        Some(Provider::Antigravity) => Color::Rgb(66, 153, 255),
    }
}

fn pixels(p: Option<Provider>, bg: Color, t: &Theme) -> [[Option<Color>; 16]; 16] {
    match p {
        None => raster(NO_AI, |ch, _, _| match ch {
            '#' => Some(t.dim),
            '/' => Some(t.bad),
            _ => None,
        }),
        Some(Provider::ClaudeCli | Provider::Anthropic) => alpha_raster(&CLAUDE_ALPHA, bg, |_, _| (217, 119, 87)),
        Some(Provider::CodexCli | Provider::OpenAi) => alpha_raster(&OPENAI_ALPHA, bg, |x, y| {
            let k = (x + y) as f32 / 30.0;
            lerp_rgb((52, 211, 153), (16, 163, 127), k)
        }),
        Some(Provider::Antigravity) => antigravity_pixels(),
        Some(Provider::Ollama) => alpha_raster(&OLLAMA_ALPHA, bg, |_, _| (244, 247, 252)),
    }
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn alpha_raster(alpha: &[[u8; 16]; 16], bg: Color, fg: impl Fn(usize, usize) -> (u8, u8, u8)) -> [[Option<Color>; 16]; 16] {
    let bg_rgb = match bg {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (20, 22, 32),
    };
    let mut out = [[None; 16]; 16];
    for y in 0..16 {
        for x in 0..16 {
            let a = alpha[y][x];
            if a >= 250 {
                let (r, g, b) = fg(x, y);
                out[y][x] = Some(Color::Rgb(r, g, b));
            } else if a > 0 {
                let t = a as f32 / 255.0;
                let (r, g, b) = lerp_rgb(bg_rgb, fg(x, y), t);
                out[y][x] = Some(Color::Rgb(r, g, b));
            }
        }
    }
    out
}

fn raster(rows: [&str; 16], color: impl Fn(char, usize, usize) -> Option<Color>) -> [[Option<Color>; 16]; 16] {
    let mut out = [[None; 16]; 16];
    for (y, row) in rows.iter().enumerate() {
        for (x, ch) in row.chars().take(16).enumerate() {
            out[y][x] = color(ch, x, y);
        }
    }
    out
}

/// Official Claude `#D97757` sunburst SVG (16×16 sharpened BOX raster).
#[rustfmt::skip]
const CLAUDE_ALPHA: [[u8; 16]; 16] = [
    [  0,   0,   0,   0, 255, 180,   0,   0,   0, 252,   0,   0,   0,   0,   0,   0],
    [  0,   0,   0,   0, 255, 255,   0,   0, 183, 255,   0,   0,   0,   0,   0,   0],
    [  0,   0,   0,   0, 255, 255, 156,   0, 220, 255,   0,   0, 255, 255,   0,   0],
    [  0, 255, 255,   0,   0, 255, 255,   0, 255, 250,   0, 255, 255, 197,   0,   0],
    [  0, 139, 255, 255, 137, 194, 255, 156, 255, 177, 255, 255, 255,   0,   0,   0],
    [  0,   0,   0, 255, 255, 252, 255, 255, 255, 255, 255, 255,   0,   0,   0,   0],
    [  0,   0,   0,   0, 190, 255, 255, 255, 255, 255, 255, 129,   0, 176, 243, 235],
    [221, 216, 188, 159, 130, 152, 255, 255, 255, 255, 255, 255, 255, 255, 255, 133],
    [119, 181, 202, 219, 231, 242, 255, 255, 255, 255, 255, 255, 162, 125,   0,   0],
    [  0,   0,   0,   0,   0, 255, 255, 255, 255, 255, 255, 203, 255, 255, 255, 255],
    [  0,   0,   0, 241, 255, 235, 255, 255, 255, 255, 255, 255,   0,   0,   0,   0],
    [  0,   0, 255, 255,   0, 173, 255, 140, 255, 255, 255, 253, 255,   0,   0,   0],
    [  0,   0, 158,   0,   0, 255,   0, 202, 230,   0, 255, 221, 179, 255,   0,   0],
    [  0,   0,   0,   0, 255, 158,   0, 255, 192,   0, 172, 255,   0,   0,   0,   0],
    [  0,   0,   0, 125, 181,   0,   0, 255, 155,   0,   0, 242,   0,   0,   0,   0],
    [  0,   0,   0,   0,   0,   0,   0, 255,   0,   0,   0,   0,   0,   0,   0,   0],
];

/// Official OpenAI 6-petal blossom SVG (16×16 sharpened BOX raster).
#[rustfmt::skip]
const OPENAI_ALPHA: [[u8; 16]; 16] = [
    [  0,   0,   0,   0,   0, 255, 255, 255, 255,   0,   0,   0,   0,   0,   0,   0],
    [  0,   0,   0,   0, 255, 119,   0,   0, 239, 255, 255, 255, 255,   0,   0,   0],
    [  0,   0,   0, 255,   0,   0,   0, 255, 255, 132,   0,   0, 197, 255,   0,   0],
    [  0,   0, 255, 255,   0, 183, 255, 181,   0,   0, 168,   0,   0, 198, 252,   0],
    [  0, 255, 165, 255,   0, 255,   0,   0, 210, 255, 255, 255, 144,   0, 255,   0],
    [255, 118,   0, 255,   0, 255, 210, 255, 255, 165,   0,   0, 255, 255, 255,   0],
    [255,   0,   0, 255,   0, 255, 255,   0,   0, 255, 255,   0,   0, 148, 255,   0],
    [255,   0,   0, 255,   0, 255,   0,   0,   0,   0, 255, 255, 252,   0, 161, 255],
    [255, 152,   0, 246, 255, 255,   0,   0,   0,   0, 255,   0, 255,   0,   0, 255],
    [  0, 255, 150,   0,   0, 255, 255,   0,   0, 255, 255,   0, 255,   0,   0, 255],
    [  0, 255, 255, 255,   0,   0, 181, 255, 255, 199, 255,   0, 255,   0, 143, 255],
    [  0, 255,   0, 134, 255, 255, 255, 191,   0,   0, 255,   0, 255, 155, 255,   0],
    [  0, 255, 197,   0,   0, 163,   0,   0, 202, 255, 163,   0, 255, 255,   0,   0],
    [  0,   0, 255, 198,   0,   0, 144, 255, 255,   0,   0, 115, 255,   0,   0,   0],
    [  0,   0,   0, 252, 255, 255, 255, 241,   0,   0, 143, 255,   0,   0,   0,   0],
    [  0,   0,   0,   0,   0,   0,   0, 255, 255, 255, 255,   0,   0,   0,   0,   0],
];

/// Official Ollama line-art llama SVG (16×16 sharpened BOX raster).
#[rustfmt::skip]
const OLLAMA_ALPHA: [[u8; 16]; 16] = [
    [  0,   0,   0,   0, 255, 243,   0,   0,   0,   0, 255, 255,   0,   0,   0,   0],
    [  0,   0,   0, 255, 168, 255,   0,   0,   0,   0, 255, 173, 255,   0,   0,   0],
    [  0,   0,   0, 255,   0, 255, 255, 255, 255, 255, 255,   0, 255,   0,   0,   0],
    [  0,   0,   0, 255, 216, 255, 228,   0,   0, 237, 255, 216, 255,   0,   0,   0],
    [  0,   0,   0, 255, 255, 199,   0,   0,   0,   0, 199, 255, 255,   0,   0,   0],
    [  0,   0, 255, 147,   0,   0,   0,   0,   0,   0,   0,   0, 165, 255,   0,   0],
    [  0,   0, 255,   0,   0,   0,   0, 119, 116,   0,   0,   0,   0, 255,   0,   0],
    [  0,   0, 255,   0, 255, 224, 255, 173, 176, 255, 237, 255,   0, 255,   0,   0],
    [  0,   0, 255, 158,   0, 203,   0, 161, 141,   0, 195,   0, 173, 255,   0,   0],
    [  0,   0, 255, 111,   0, 121, 243,   0,   0, 255, 116,   0, 130, 255,   0,   0],
    [  0,   0, 255,   0,   0,   0, 118, 238, 237, 112,   0,   0,   0, 255,   0,   0],
    [  0,   0, 255,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0, 255,   0,   0],
    [  0,   0, 255, 148,   0,   0,   0,   0,   0,   0,   0,   0, 165, 255,   0,   0],
    [  0,   0, 250, 190,   0,   0,   0,   0,   0,   0,   0,   0, 203, 241,   0,   0],
    [  0,   0, 255,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0, 255,   0,   0],
    [  0,   0, 255,   0,   0,   0,   0,   0,   0,   0,   0,   0,   0, 255,   0,   0],
];

/// Official Google Antigravity sweeping A-arch SVG (16×16 crisp BOX raster).
fn antigravity_pixels() -> [[Option<Color>; 16]; 16] {
    #[rustfmt::skip]
    const RAW: [[Option<(u8, u8, u8)>; 16]; 16] = [
        [None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None],
        [None, None, None, None, None, None, Some((228,186,44)), Some((244,158,48)), Some((252,118,58)), Some((252,82,62)), None, None, None, None, None, None],
        [None, None, None, None, None, Some((172,204,70)), Some((192,188,68)), Some((208,158,76)), Some((228,124,78)), Some((246,94,72)), Some((248,74,68)), None, None, None, None, None],
        [None, None, None, None, None, Some((124,200,96)), Some((132,182,110)), Some((154,156,118)), Some((182,128,112)), Some((214,104,98)), Some((238,82,84)), None, None, None, None, None],
        [None, None, None, None, Some((88,198,116)), Some((96,188,128)), Some((98,172,146)), Some((112,152,158)), Some((138,132,156)), Some((172,112,142)), Some((206,96,120)), Some((222,84,106)), None, None, None, None],
        [None, None, None, None, Some((66,190,140)), Some((72,178,162)), Some((70,162,186)), Some((78,148,198)), Some((98,134,198)), Some((128,120,186)), Some((164,108,164)), Some((194,96,142)), None, None, None, None],
        [None, None, None, None, Some((52,178,168)), Some((56,164,196)), Some((56,152,216)), Some((60,142,230)), Some((74,136,232)), Some((96,128,224)), Some((126,120,206)), Some((158,112,184)), None, None, None, None],
        [None, None, None, Some((46,172,184)), Some((52,164,202)), Some((52,152,224)), Some((50,144,240)), Some((52,138,250)), Some((60,136,252)), Some((74,134,248)), Some((96,130,236)), Some((122,126,220)), Some((140,122,210)), None, None, None],
        [None, None, None, Some((46,158,208)), Some((49,152,226)), Some((49,144,244)), Some((49,138,254)), Some((52,136,255)), Some((56,134,255)), Some((64,134,255)), Some((76,134,252)), Some((94,134,244)), Some((112,132,236)), None, None, None],
        [None, None, None, Some((44,152,224)), Some((48,144,242)), Some((49,139,252)), None, None, None, None, Some((64,136,255)), Some((76,138,255)), Some((92,136,250)), None, None, None],
        [None, None, Some((42,148,232)), Some((46,144,242)), Some((48,138,252)), None, None, None, None, None, None, Some((64,136,255)), Some((74,138,255)), Some((82,138,254)), None, None],
        [None, None, Some((42,144,242)), Some((46,138,252)), Some((48,136,255)), None, None, None, None, None, None, Some((58,136,255)), Some((64,138,255)), Some((70,138,255)), None, None],
        [None, None, Some((44,140,250)), Some((47,136,255)), None, None, None, None, None, None, None, None, Some((58,136,255)), Some((62,138,255)), None, None],
        [None, Some((44,140,250)), Some((46,136,255)), None, None, None, None, None, None, None, None, None, None, Some((56,136,255)), Some((58,136,255)), None],
        [Some((44,138,252)), Some((46,136,255)), None, None, None, None, None, None, None, None, None, None, None, None, Some((54,135,255)), Some((55,135,255))],
        [None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None],
    ];
    let mut out = [[None; 16]; 16];
    for y in 0..16 {
        for x in 0..16 {
            out[y][x] = RAW[y][x].map(|(r, g, b)| Color::Rgb(r, g, b));
        }
    }
    out
}

/// Crisp 16×16 No AI prohibition emblem.
const NO_AI: [&str; 16] = [
    ".....######.....",
    "...##########...",
    "..###......###..",
    ".###........###.",
    ".##./........##.",
    "##.../........##",
    "##..../.......##",
    "##...../......##",
    "##....../.....##",
    "##......./....##",
    "##......../...##",
    ".##......../.##.",
    ".###........###.",
    "..###......###..",
    "...##########...",
    ".....######.....",
];
