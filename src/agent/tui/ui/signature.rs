//! A two-row-per-cell wordmark and a sampled surface in Braille cells.
//! The surface is decorative. No fonts, images, pixels or terminal protocols.
use super::tokens::Role::{self, *};
use ratatui::layout::Rect;

const WORD: [&str; 10] = [
    "##                      ##",
    "##                      ##",
    "##                        ",
    "##  ### ######  ####### ##",
    "## ###      ###     ### ##",
    "#####    ######    ###  ##",
    "#####   ###  ##   ###   ##",
    "## ###  ##   ##  ###    ##",
    "##  ### ### ### ###     ##",
    "##   ##  ###### ####### ##",
];
pub fn wordmark(ascii: bool, mut line_at: impl FnMut(u16, &str)) {
    if ascii {
        for (i, v) in [
            "##  ##   ####   ######  ##",
            "## ##   ##  ##     ##   ##",
            "####    ######    ##    ##",
            "## ##   ##  ##   ##     ##",
            "##  ##  ##  ##  ######  ##",
        ]
        .iter()
        .enumerate()
        {
            line_at(i as u16, v);
        }
        return;
    }
    for (i, rows) in WORD.chunks_exact(2).enumerate() {
        let line: String = rows[0]
            .bytes()
            .zip(rows[1].bytes())
            .map(|(a, b)| match (a == 35, b == 35) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                _ => ' ',
            })
            .collect();
        line_at(i as u16, &line);
    }
}
/// Sample a full-width wave in the space beside the wordmark.
pub fn wave(r: Rect, mut dot: impl FnMut(u16, u16, Role, char)) {
    if r.width < 20 || r.height == 0 {
        return;
    }
    // Map the two columns of dots onto one braille cell, front to back.
    const MASK: [[u8; 4]; 2] = [[1, 2, 4, 64], [8, 16, 32, 128]];
    let width = usize::from(r.width);
    let mut dots = vec![(0u8, 0.0f64); width * usize::from(r.height)];
    let height = f64::from(r.height * 4 - 1);
    for k in 0..19 {
        let t = k as f64 / 18.0;
        for i in 0..width * 2 {
            let x = i as f64 / (width * 2 - 1) as f64;
            let u = (x - 0.61) * 7.65 + 2.9 * t;
            let y = 0.50 - 0.32 * u.sin() * (0.72 + 0.28 * x)
                + 0.29 * (t - 0.5)
                + 0.07 * (x * 13.0 + t * 4.0).sin();
            let y = (y * height).round().clamp(0.0, height) as u16;
            let d = &mut dots[usize::from(y / 4) * width + i / 2];
            d.0 |= MASK[i % 2][usize::from(y % 4)];
            let light = (1.0 - t * 0.86) * (x * 4.0).min(1.0) * ((1.0 - x) * 5.5).min(1.0);
            d.1 = d.1.max(light);
        }
    }
    for (i, (m, light)) in dots.into_iter().enumerate() {
        if m == 0 {
            continue;
        }
        let c = if light > 0.82 {
            Focus
        } else if light > 0.55 {
            ArtHigh
        } else if light > 0.28 {
            ArtMid
        } else {
            ArtLow
        };
        let ch = char::from_u32(0x2800 + u32::from(m)).unwrap();
        dot(r.x + (i % width) as u16, r.y + (i / width) as u16, c, ch);
    }
}
