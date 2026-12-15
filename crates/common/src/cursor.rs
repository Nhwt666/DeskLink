/// DXGI_OUTDUPL_POINTER_SHAPE_TYPE values.
pub const SHAPE_MONOCHROME: u32 = 1;
pub const SHAPE_COLOR: u32 = 2;
pub const SHAPE_MASKED_COLOR: u32 = 4;

/// Converts DXGI Desktop Duplication pointer shape data into straight RGBA8 pixels.
/// For monochrome XOR pixels (e.g. text I-beam), synthesizes a high-contrast dark+light glyph
/// so the cursor remains crisp on both light and dark windows without requiring framebuffer readback.
pub fn convert_dxgi_pointer_to_rgba(
    shape_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    raw: &[u8],
) -> Option<(u32, u32, Vec<u8>)> {
    if width == 0 || height == 0 || width > 512 || height > 1024 {
        return None;
    }

    match shape_type {
        SHAPE_MONOCHROME => {
            // Monochrome buffers stack AND mask (top half) and XOR mask (bottom half).
            let actual_h = height / 2;
            if actual_h == 0 || actual_h > 512 {
                return None;
            }
            let pitch = pitch as usize;
            let needed = pitch.checked_mul(height as usize)?;
            if raw.len() < needed || pitch * 8 < width as usize {
                return None;
            }

            let w = width as usize;
            let h = actual_h as usize;
            let mut rgba = vec![0u8; w * h * 4];
            let mut xor_mask = vec![false; w * h];

            for y in 0..h {
                let and_row = &raw[y * pitch..(y + 1) * pitch];
                let xor_row = &raw[(y + h) * pitch..(y + h + 1) * pitch];
                for x in 0..w {
                    let byte_idx = x / 8;
                    let bit = 0x80u8 >> (x % 8);
                    let and_bit = (and_row[byte_idx] & bit) != 0;
                    let xor_bit = (xor_row[byte_idx] & bit) != 0;
                    let dst = (y * w + x) * 4;
                    match (and_bit, xor_bit) {
                        (true, false) => {} // transparent
                        (false, false) => {
                            rgba[dst..dst + 4].copy_from_slice(&[0, 0, 0, 255]);
                        }
                        (false, true) => {
                            rgba[dst..dst + 4].copy_from_slice(&[255, 255, 255, 255]);
                        }
                        (true, true) => {
                            // Inverted pixel (I-beam): bright white core + 1px dark outline added below
                            xor_mask[y * w + x] = true;
                            rgba[dst..dst + 4].copy_from_slice(&[245, 245, 245, 255]);
                        }
                    }
                }
            }

            // Add 1px dark outline around XOR pixels where background is transparent
            for y in 0..h {
                for x in 0..w {
                    if rgba[(y * w + x) * 4 + 3] != 0 {
                        continue;
                    }
                    let mut near_xor = false;
                    for dy in -1isize..=1 {
                        for dx in -1isize..=1 {
                            let nx = x as isize + dx;
                            let ny = y as isize + dy;
                            if nx >= 0
                                && ny >= 0
                                && (nx as usize) < w
                                && (ny as usize) < h
                                && xor_mask[ny as usize * w + nx as usize]
                            {
                                near_xor = true;
                            }
                        }
                    }
                    if near_xor {
                        let dst = (y * w + x) * 4;
                        rgba[dst..dst + 4].copy_from_slice(&[16, 16, 16, 220]);
                    }
                }
            }
            Some((width, actual_h, rgba))
        }
        SHAPE_COLOR | SHAPE_MASKED_COLOR => {
            if height > 512 {
                return None;
            }
            let pitch = pitch as usize;
            let w = width as usize;
            let h = height as usize;
            let needed = pitch.checked_mul(h)?;
            if raw.len() < needed || pitch < w * 4 {
                return None;
            }
            let mut rgba = vec![0u8; w * h * 4];
            for y in 0..h {
                let row = &raw[y * pitch..y * pitch + w * 4];
                for x in 0..w {
                    let s = x * 4;
                    let d = (y * w + x) * 4;
                    let (b, g, r, a) = (row[s], row[s + 1], row[s + 2], row[s + 3]);
                    if shape_type == SHAPE_COLOR {
                        rgba[d] = r;
                        rgba[d + 1] = g;
                        rgba[d + 2] = b;
                        rgba[d + 3] = a;
                    } else if a == 0 {
                        // MASKED_COLOR: alpha 0 = opaque RGB pixel
                        rgba[d] = r;
                        rgba[d + 1] = g;
                        rgba[d + 2] = b;
                        rgba[d + 3] = 255;
                    } else if r == 0 && g == 0 && b == 0 {
                        // XOR with 0 = transparent
                    } else {
                        // XOR with non-zero RGB
                        rgba[d] = r;
                        rgba[d + 1] = g;
                        rgba[d + 2] = b;
                        rgba[d + 3] = 235;
                    }
                }
            }
            Some((width, height, rgba))
        }
        _ => None,
    }
}

/// Generates a crisp 14x20 white arrow cursor with black outline (hot_x=0, hot_y=0)
/// so clients always display a visible cursor immediately upon connect before the first OS shape change.
pub fn default_arrow_cursor() -> (u32, u32, i32, i32, Vec<u8>) {
    const ROWS: [&str; 20] = [
        "B.............",
        "BB............",
        "BWB...........",
        "BWWB..........",
        "BWWWB.........",
        "BWWWWB........",
        "BWWWWWB.......",
        "BWWWWWWB......",
        "BWWWWWWWB.....",
        "BWWWWWWWWB....",
        "BWWWWWWWWWB...",
        "BWWWWWWBBBB...",
        "BWWWBWWB......",
        "BWWB.BWWB.....",
        "BWB..BWWB.....",
        "BB....BWWB....",
        "B.....BWWB....",
        ".......BWB....",
        ".......BB.....",
        "..............",
    ];
    let w = 14u32;
    let h = ROWS.len() as u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for (y, row) in ROWS.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate() {
            let i = (y * w as usize + x) * 4;
            match ch {
                b'B' => rgba[i..i + 4].copy_from_slice(&[12, 12, 12, 255]),
                b'W' => rgba[i..i + 4].copy_from_slice(&[255, 255, 255, 255]),
                _ => {}
            }
        }
    }
    (w, h, 0, 0, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monochrome_ibeam_produces_visible_pixels_and_outline() {
        // 8x4 monochrome (actual 8x2): AND=0xFF everywhere, XOR has 1 bit at (3,0)
        let raw = [0xFFu8, 0xFF, 0x10, 0x00];
        let (w, h, rgba) = convert_dxgi_pointer_to_rgba(SHAPE_MONOCHROME, 8, 4, 1, &raw).unwrap();
        assert_eq!((w, h), (8, 2));
        // Core pixel at (3,0) is opaque white-ish
        assert_eq!(rgba[3 * 4 + 3], 255);
        // Neighbor (2,0) gets dark outline
        assert!(rgba[2 * 4 + 3] > 0);
        // Far pixel (7,1) remains transparent
        assert_eq!(rgba[(8 + 7) * 4 + 3], 0);
    }

    #[test]
    fn color_bgra_to_rgba() {
        // 1x1 BGRA = (10, 20, 30, 255) -> RGBA = (30, 20, 10, 255)
        let raw = [10u8, 20, 30, 255];
        let (w, h, rgba) = convert_dxgi_pointer_to_rgba(SHAPE_COLOR, 1, 1, 4, &raw).unwrap();
        assert_eq!((w, h), (1, 1));
        assert_eq!(rgba, vec![30, 20, 10, 255]);
    }
}
