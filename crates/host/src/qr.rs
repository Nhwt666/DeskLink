//! Minimal pure-Rust ISO/IEC 18004 QR Code Version 3-L encoder (29x29 modules, up to 53 bytes).
//! Zero external crates; ideal for LAN URLs like `http://192.168.1.238:48723`.

pub const QR_SIZE: usize = 29;
const DATA_CODEWORDS: usize = 55;
const EC_CODEWORDS: usize = 15;

#[derive(Clone)]
pub struct QrMatrix {
    pub size: usize,
    /// `true` = dark module, `false` = light module.
    pub modules: [bool; QR_SIZE * QR_SIZE],
}

impl QrMatrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D; // primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D)
        }
        b >>= 1;
    }
    res
}

fn reed_solomon_ec(data: &[u8; DATA_CODEWORDS]) -> [u8; EC_CODEWORDS] {
    // Build generator polynomial of degree EC_CODEWORDS: prod_{i=0..15} (x - alpha^i)
    let mut gen = [0u8; EC_CODEWORDS + 1];
    gen[0] = 1;
    let mut root = 1u8;
    for deg in 1..=EC_CODEWORDS {
        for j in (1..=deg).rev() {
            gen[j] ^= gf_mul(gen[j - 1], root);
        }
        root = gf_mul(root, 2);
    }

    let mut rem = [0u8; EC_CODEWORDS];
    for &byte in data {
        let factor = byte ^ rem[0];
        for i in 0..(EC_CODEWORDS - 1) {
            rem[i] = rem[i + 1] ^ gf_mul(gen[i + 1], factor);
        }
        rem[EC_CODEWORDS - 1] = gf_mul(gen[EC_CODEWORDS], factor);
    }
    rem
}

pub fn encode_qr_v3_l(text: &str) -> Option<QrMatrix> {
    let bytes = text.as_bytes();
    if bytes.len() > 53 {
        return None;
    }

    // 1. Encode Byte-mode bitstream: 4-bit mode (0100) + 8-bit length + payload + terminator + padding
    let mut bits = Vec::with_capacity(DATA_CODEWORDS * 8);
    fn push_bits(bits: &mut Vec<bool>, val: u32, count: usize) {
        for i in (0..count).rev() {
            bits.push(((val >> i) & 1) != 0);
        }
    }
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, bytes.len() as u32, 8);
    for &b in bytes {
        push_bits(&mut bits, b as u32, 8);
    }
    let max_bits = DATA_CODEWORDS * 8;
    let term = (max_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    let mut codewords = [0u8; DATA_CODEWORDS];
    let mut cw_idx = 0;
    for chunk in bits.as_chunks::<8>().0 {
        let mut b = 0u8;
        for &bit in chunk {
            b = (b << 1) | u8::from(bit);
        }
        codewords[cw_idx] = b;
        cw_idx += 1;
    }
    let pad = [0xECu8, 0x11u8];
    let mut p = 0;
    while cw_idx < DATA_CODEWORDS {
        codewords[cw_idx] = pad[p & 1];
        cw_idx += 1;
        p += 1;
    }

    // 2. Append 15 Reed-Solomon EC bytes (total 70 codewords = 560 bits)
    let ec = reed_solomon_ec(&codewords);
    let mut all_bytes = [0u8; DATA_CODEWORDS + EC_CODEWORDS];
    all_bytes[..DATA_CODEWORDS].copy_from_slice(&codewords);
    all_bytes[DATA_CODEWORDS..].copy_from_slice(&ec);

    // 3. Place function patterns and mark reserved cells
    let mut modules = [false; QR_SIZE * QR_SIZE];
    let mut reserved = [false; QR_SIZE * QR_SIZE];

    let set_fn = |mods: &mut [bool], res: &mut [bool], x: isize, y: isize, dark: bool| {
        if x >= 0 && y >= 0 && (x as usize) < QR_SIZE && (y as usize) < QR_SIZE {
            let idx = (y as usize) * QR_SIZE + (x as usize);
            mods[idx] = dark;
            res[idx] = true;
        }
    };

    // 3 Finder patterns + 1-module light separator
    for (fx, fy) in [(0isize, 0isize), ((QR_SIZE - 7) as isize, 0), (0, (QR_SIZE - 7) as isize)] {
        for dy in -1..=7 {
            for dx in -1..=7 {
                let dark = if (0..=6).contains(&dx) && (0..=6).contains(&dy) {
                    dx == 0 || dx == 6 || dy == 0 || dy == 6 || ((2..=4).contains(&dx) && (2..=4).contains(&dy))
                } else {
                    false
                };
                set_fn(&mut modules, &mut reserved, fx + dx, fy + dy, dark);
            }
        }
    }

    // Single alignment pattern at center (22, 22) for Version 3
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dark = dx.abs() == 2 || dy.abs() == 2 || (dx == 0 && dy == 0);
            set_fn(&mut modules, &mut reserved, 22 + dx, 22 + dy, dark);
        }
    }

    // Timing patterns on row 6 and column 6
    for i in 8..(QR_SIZE - 8) {
        let dark = (i % 2) == 0;
        set_fn(&mut modules, &mut reserved, i as isize, 6, dark);
        set_fn(&mut modules, &mut reserved, 6, i as isize, dark);
    }

    // Fixed dark module at (8, 4*3 + 9) = (8, 21)
    set_fn(&mut modules, &mut reserved, 8, 21, true);

    // Reserve format information cells (written after data placement)
    for i in 0..9 {
        if i != 6 {
            reserved[8 * QR_SIZE + i] = true;
            reserved[i * QR_SIZE + 8] = true;
        }
    }
    for i in (QR_SIZE - 8)..QR_SIZE {
        reserved[8 * QR_SIZE + i] = true;
    }
    for i in (QR_SIZE - 7)..QR_SIZE {
        reserved[i * QR_SIZE + 8] = true;
    }

    // 4. Zig-zag data placement with Mask 0: (row + col) % 2 == 0
    let mut bit_idx = 0usize;
    let total_bits = all_bytes.len() * 8;
    let mut col = (QR_SIZE as isize) - 1;
    let mut upward = true;
    while col > 0 {
        if col == 6 {
            col -= 1; // skip vertical timing column
        }
        for step in 0..QR_SIZE {
            let y = if upward { QR_SIZE - 1 - step } else { step };
            for dx in 0..2 {
                let x = (col - dx) as usize;
                let idx = y * QR_SIZE + x;
                if reserved[idx] {
                    continue;
                }
                let data_bit = if bit_idx < total_bits {
                    let byte = all_bytes[bit_idx / 8];
                    ((byte >> (7 - (bit_idx % 8))) & 1) != 0
                } else {
                    false
                };
                bit_idx += 1;
                let mask_bit = (x + y).is_multiple_of(2);
                modules[idx] = data_bit ^ mask_bit;
            }
        }
        col -= 2;
        upward = !upward;
    }

    // 5. Write 15-bit BCH format info for Level L (01) + Mask 0 (000) -> 0x77C4 (MSB bit 14 .. LSB bit 0)
    let fmt: u16 = 0x77C4;
    let bit = |i: usize| ((fmt >> i) & 1) != 0;

    // Copy 1 (around top-left finder)
    let tl_coords: [(usize, usize); 15] = [
        (0, 8), (1, 8), (2, 8), (3, 8), (4, 8), (5, 8), (7, 8), (8, 8),
        (8, 7), (8, 5), (8, 4), (8, 3), (8, 2), (8, 1), (8, 0),
    ];
    for (idx, &(x, y)) in tl_coords.iter().enumerate() {
        modules[y * QR_SIZE + x] = bit(14 - idx);
    }

    // Copy 2 (bottom-left vertical + top-right horizontal)
    for i in 0..7 {
        modules[(QR_SIZE - 1 - i) * QR_SIZE + 8] = bit(14 - i);
    }
    for i in 0..8 {
        modules[8 * QR_SIZE + (QR_SIZE - 8 + i)] = bit(7 - i);
    }

    Some(QrMatrix {
        size: QR_SIZE,
        modules,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Independent ISO/IEC 18004 Version 3-L decoder + Reed-Solomon syndrome verifier.
    fn decode_and_verify_v3_l(qr: &QrMatrix) -> String {
        assert_eq!(qr.size, 29);

        // 1. Read and cross-check both 15-bit format information copies (Level L + Mask 0 = 0x77C4)
        let tl_coords: [(usize, usize); 15] = [
            (0, 8), (1, 8), (2, 8), (3, 8), (4, 8), (5, 8), (7, 8), (8, 8),
            (8, 7), (8, 5), (8, 4), (8, 3), (8, 2), (8, 1), (8, 0),
        ];
        let mut fmt1 = 0u16;
        for &(x, y) in &tl_coords {
            fmt1 = (fmt1 << 1) | u16::from(qr.get(x, y));
        }
        let mut fmt2 = 0u16;
        for i in 0..7 {
            fmt2 = (fmt2 << 1) | u16::from(qr.get(8, QR_SIZE - 1 - i));
        }
        for i in 0..8 {
            fmt2 = (fmt2 << 1) | u16::from(qr.get(QR_SIZE - 8 + i, 8));
        }
        assert_eq!(fmt1, 0x77C4, "Copy 1 format bits mismatch");
        assert_eq!(fmt2, 0x77C4, "Copy 2 format bits mismatch");

        // 2. Build reserved function mask identically to ISO 18004 Version 3
        let is_function = |x: usize, y: usize| -> bool {
            // Finders + separators + format
            if x <= 8 && y <= 8 {
                return true;
            }
            if x >= QR_SIZE - 8 && y <= 8 {
                return true;
            }
            if x <= 8 && y >= QR_SIZE - 8 {
                return true;
            }
            // Timing
            if x == 6 || y == 6 {
                return true;
            }
            // Alignment at (22, 22) +/- 2
            if (20..=24).contains(&x) && (20..=24).contains(&y) {
                return true;
            }
            false
        };

        // 3. Extract 70 codewords (560 bits) in zig-zag order and unmask (Mask 0: (x+y)%2 == 0)
        let mut raw_bits = Vec::with_capacity(567);
        let mut col = (QR_SIZE as isize) - 1;
        let mut upward = true;
        while col > 0 {
            if col == 6 {
                col -= 1;
            }
            for step in 0..QR_SIZE {
                let y = if upward { QR_SIZE - 1 - step } else { step };
                for dx in 0..2 {
                    let x = (col - dx) as usize;
                    if is_function(x, y) {
                        continue;
                    }
                    let mask = (x + y).is_multiple_of(2);
                    raw_bits.push(qr.get(x, y) ^ mask);
                }
            }
            col -= 2;
            upward = !upward;
        }
        assert_eq!(raw_bits.len(), 567, "Version 3 must have 567 data+EC+remainder bits");

        let mut codewords = [0u8; DATA_CODEWORDS + EC_CODEWORDS];
        for (idx, chunk) in raw_bits[..560].as_chunks::<8>().0.iter().enumerate() {
            let mut b = 0u8;
            for &bit in chunk {
                b = (b << 1) | u8::from(bit);
            }
            codewords[idx] = b;
        }

        // 4. Verify all 15 Reed-Solomon syndromes evaluate to 0 at alpha^0 .. alpha^14
        let mut alpha_pow = 1u8;
        for syn_idx in 0..EC_CODEWORDS {
            let mut val = 0u8;
            for &cw in &codewords {
                val = gf_mul(val, alpha_pow) ^ cw;
            }
            assert_eq!(val, 0, "RS syndrome {syn_idx} must be zero");
            alpha_pow = gf_mul(alpha_pow, 2);
        }

        // 5. Decode byte-mode header (0100) + 8-bit length + UTF-8 payload
        let read_bits = |start: usize, count: usize| -> u32 {
            let mut v = 0u32;
            for i in 0..count {
                v = (v << 1) | u32::from(raw_bits[start + i]);
            }
            v
        };
        assert_eq!(read_bits(0, 4), 0b0100, "Byte mode indicator");
        let len = read_bits(4, 8) as usize;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            out.push(read_bits(12 + i * 8, 8) as u8);
        }
        String::from_utf8(out).expect("valid UTF-8")
    }

    #[test]
    fn generates_and_decodes_valid_v3_qr_with_zero_rs_syndromes() {
        for sample in [
            "",
            "A",
            "http://192.168.1.238:48723",
            "http://255.255.255.255:48723",
            &"x".repeat(53),
        ] {
            let qr = encode_qr_v3_l(sample).expect("encode qr");
            assert!(qr.get(0, 0) && qr.get(6, 0) && qr.get(0, 6) && qr.get(3, 3));
            assert!(qr.get(22, 22) && !qr.get(21, 22));
            assert!(qr.get(8, 21));
            assert_eq!(decode_and_verify_v3_l(&qr), sample);
        }
        // Rejects strings > 53 bytes cleanly
        assert!(encode_qr_v3_l(&"a".repeat(54)).is_none());
    }
}
