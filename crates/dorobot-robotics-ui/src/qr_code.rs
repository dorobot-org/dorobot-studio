//! Pure-Rust ISO/IEC 18004 Byte-Mode QR encoder (Versions 1–6, EC Level L).
//!
//! Zero external crates. Covers payloads up to 134 UTF-8 bytes, sufficient for
//! LAN/relay HTTPS PICO 4 pairing URLs.

/// Encoded QR module matrix (`row * size + col`, `true` = dark module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: u8,
    pub size: usize,
    pub modules: Vec<bool>,
}

struct VersionSpec {
    version: u8,
    capacity_bytes: usize,
    data_codewords: usize,
    ec_codewords_per_block: usize,
    num_blocks: usize,
    align_center: Option<usize>,
}

const VERSIONS_EC_L: [VersionSpec; 6] = [
    VersionSpec {
        version: 1,
        capacity_bytes: 17,
        data_codewords: 19,
        ec_codewords_per_block: 7,
        num_blocks: 1,
        align_center: None,
    },
    VersionSpec {
        version: 2,
        capacity_bytes: 32,
        data_codewords: 34,
        ec_codewords_per_block: 10,
        num_blocks: 1,
        align_center: Some(18),
    },
    VersionSpec {
        version: 3,
        capacity_bytes: 53,
        data_codewords: 55,
        ec_codewords_per_block: 15,
        num_blocks: 1,
        align_center: Some(22),
    },
    VersionSpec {
        version: 4,
        capacity_bytes: 78,
        data_codewords: 80,
        ec_codewords_per_block: 20,
        num_blocks: 1,
        align_center: Some(26),
    },
    VersionSpec {
        version: 5,
        capacity_bytes: 106,
        data_codewords: 108,
        ec_codewords_per_block: 26,
        num_blocks: 1,
        align_center: Some(30),
    },
    VersionSpec {
        version: 6,
        capacity_bytes: 134,
        data_codewords: 136,
        ec_codewords_per_block: 18,
        num_blocks: 2,
        align_center: Some(34),
    },
];

impl QrMatrix {
    pub fn get(&self, row: usize, col: usize) -> bool {
        self.modules[row * self.size + col]
    }

    /// Render the QR matrix to a square `BGRAu8_32` pixel buffer with at least
    /// 4 quiet-zone light modules on every side (`0xFF000000` dark, `0xFFFFFFFF` light).
    pub fn to_bgra_u32(&self, target_px: usize, quiet_modules: usize) -> (usize, Vec<u32>) {
        let quiet = quiet_modules.max(4);
        let total_modules = self.size + quiet * 2;
        let scale = (target_px / total_modules).max(1);
        let px = total_modules * scale;
        let mut out = vec![0xFFFF_FFFFu32; px * px];
        for r in 0..self.size {
            for c in 0..self.size {
                if !self.get(r, c) {
                    continue;
                }
                let y0 = (r + quiet) * scale;
                let x0 = (c + quiet) * scale;
                for dy in 0..scale {
                    let row_off = (y0 + dy) * px;
                    for dx in 0..scale {
                        out[row_off + x0 + dx] = 0xFF00_0000u32;
                    }
                }
            }
        }
        (px, out)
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
            a ^= 0x1D; // primitive polynomial 0x11D mod 256
        }
        b >>= 1;
    }
    res
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut gen = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; gen.len() + 1];
        for (i, &coeff) in gen.iter().enumerate() {
            next[i] ^= coeff;
            next[i + 1] ^= gf_mul(coeff, root);
        }
        gen = next;
        root = gf_mul(root, 2);
    }
    gen
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let gen = rs_generator(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= gf_mul(gen[i + 1], factor);
        }
    }
    rem
}

fn encode_codewords(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let mut bits: Vec<bool> = Vec::with_capacity(spec.data_codewords * 8);
    let mut push_bits = |val: u32, count: usize| {
        for i in (0..count).rev() {
            bits.push(((val >> i) & 1) != 0);
        }
    };

    // Byte mode indicator (0100) + 8-bit byte length (Versions 1–9).
    push_bits(0b0100, 4);
    push_bits(data.len() as u32, 8);
    for &b in data {
        push_bits(b as u32, 8);
    }

    // Terminator (up to 4 zero bits) and byte alignment.
    let total_data_bits = spec.data_codewords * 8;
    let term = (total_data_bits - (12 + data.len() * 8)).min(4);
    push_bits(0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    let mut cw = Vec::with_capacity(spec.data_codewords);
    for chunk in bits.chunks_exact(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        cw.push(byte);
    }
    let pads = [0xECu8, 0x11u8];
    let mut pad_idx = 0;
    while cw.len() < spec.data_codewords {
        cw.push(pads[pad_idx % 2]);
        pad_idx += 1;
    }

    if spec.num_blocks == 1 {
        let ec = rs_remainder(&cw, spec.ec_codewords_per_block);
        cw.extend_from_slice(&ec);
        return cw;
    }
    let block_data_len = spec.data_codewords / spec.num_blocks;
    let data_blocks: Vec<&[u8]> = cw.chunks_exact(block_data_len).collect();
    let ec_blocks: Vec<Vec<u8>> = data_blocks
        .iter()
        .map(|b| rs_remainder(b, spec.ec_codewords_per_block))
        .collect();
    let mut out = Vec::with_capacity(spec.data_codewords + spec.num_blocks * spec.ec_codewords_per_block);
    for i in 0..block_data_len {
        for b in &data_blocks {
            out.push(b[i]);
        }
    }
    for i in 0..spec.ec_codewords_per_block {
        for ec in &ec_blocks {
            out.push(ec[i]);
        }
    }
    out
}

fn set_fn(modules: &mut [bool], is_fn: &mut [bool], size: usize, r: usize, c: usize, val: bool) {
    let idx = r * size + c;
    modules[idx] = val;
    is_fn[idx] = true;
}

fn draw_finder(modules: &mut [bool], is_fn: &mut [bool], size: usize, top: usize, left: usize) {
    for dr in -1isize..=7 {
        for dc in -1isize..=7 {
            let r = top as isize + dr;
            let c = left as isize + dc;
            if r < 0 || c < 0 || r >= size as isize || c >= size as isize {
                continue;
            }
            let in_box = (0..=6).contains(&dr) && (0..=6).contains(&dc);
            let dark = in_box
                && (dr == 0
                    || dr == 6
                    || dc == 0
                    || dc == 6
                    || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
            set_fn(modules, is_fn, size, r as usize, c as usize, dark);
        }
    }
}

fn draw_alignment(modules: &mut [bool], is_fn: &mut [bool], size: usize, center: usize) {
    for dr in -2isize..=2 {
        for dc in -2isize..=2 {
            let r = (center as isize + dr) as usize;
            let c = (center as isize + dc) as usize;
            let dark = dr.abs().max(dc.abs()) != 1;
            set_fn(modules, is_fn, size, r, c, dark);
        }
    }
}

fn reserve_format_strips(is_fn: &mut [bool], size: usize) {
    for i in 0..=8 {
        if i != 6 {
            is_fn[8 * size + i] = true;
            is_fn[i * size + 8] = true;
        }
    }
    for i in 0..7 {
        is_fn[(size - 1 - i) * size + 8] = true;
    }
    for i in 0..8 {
        is_fn[8 * size + (size - 8 + i)] = true;
    }
}

fn write_format_bits(modules: &mut [bool], size: usize, mask: u8) {
    // EC-L indicator = 01
    let data = (0b01u32 << 3) | (mask as u32 & 0b111);
    let mut rem = data << 10;
    for i in (10..=14).rev() {
        if (rem & (1 << i)) != 0 {
            rem ^= 0x537 << (i - 10);
        }
    }
    let bits = ((data << 10) | rem) ^ 0x5412;
    let bit = |pos: u32| ((bits >> pos) & 1) != 0;

    // Copy 1: around top-left finder
    for i in 0..=5 {
        modules[8 * size + i] = bit(14 - i as u32);
    }
    modules[8 * size + 7] = bit(8);
    modules[8 * size + 8] = bit(7);
    modules[7 * size + 8] = bit(6);
    for i in 0..=5 {
        modules[(5 - i) * size + 8] = bit(5 - i as u32);
    }

    // Copy 2: around bottom-left and top-right finders
    for i in 0..7 {
        modules[(size - 1 - i) * size + 8] = bit(14 - i as u32);
    }
    for i in 0..8 {
        modules[8 * size + (size - 8 + i)] = bit(7 - i as u32);
    }
}

fn mask_bit(mask: u8, r: usize, c: usize) -> bool {
    match mask {
        0 => (r + c) % 2 == 0,
        1 => r % 2 == 0,
        2 => c % 3 == 0,
        3 => (r + c) % 3 == 0,
        4 => ((r / 2) + (c / 3)) % 2 == 0,
        5 => ((r * c) % 2) + ((r * c) % 3) == 0,
        6 => (((r * c) % 2) + ((r * c) % 3)) % 2 == 0,
        _ => (((r + c) % 2) + ((r * c) % 3)) % 2 == 0,
    }
}

fn penalty_score(modules: &[bool], size: usize) -> u32 {
    let at = |r: usize, c: usize| modules[r * size + c];
    let mut score = 0u32;

    // Rule 1: runs of 5+ same-colored modules in rows and columns.
    for r in 0..size {
        let mut run_color = at(r, 0);
        let mut run_len = 1u32;
        for c in 1..size {
            if at(r, c) == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len - 5);
                }
                run_color = at(r, c);
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len - 5);
        }
    }
    for c in 0..size {
        let mut run_color = at(0, c);
        let mut run_len = 1u32;
        for r in 1..size {
            if at(r, c) == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len - 5);
                }
                run_color = at(r, c);
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len - 5);
        }
    }

    // Rule 2: 2x2 solid blocks.
    for r in 0..(size - 1) {
        for c in 0..(size - 1) {
            let v = at(r, c);
            if v == at(r, c + 1) && v == at(r + 1, c) && v == at(r + 1, c + 1) {
                score += 3;
            }
        }
    }

    // Rule 3: finder-like 1:1:3:1:1 patterns with 4-module light margin.
    const P1: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const P2: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    for r in 0..size {
        for c in 0..=(size - 11) {
            let m1 = (0..11).all(|k| at(r, c + k) == P1[k]);
            let m2 = (0..11).all(|k| at(r, c + k) == P2[k]);
            if m1 || m2 {
                score += 40;
            }
        }
    }
    for c in 0..size {
        for r in 0..=(size - 11) {
            let m1 = (0..11).all(|k| at(r + k, c) == P1[k]);
            let m2 = (0..11).all(|k| at(r + k, c) == P2[k]);
            if m1 || m2 {
                score += 40;
            }
        }
    }

    // Rule 4: dark module balance deviation from 50%.
    let dark = modules.iter().filter(|&&m| m).count();
    let total = modules.len();
    let pct = (dark * 100) / total;
    let prev5 = (pct / 5) * 5;
    let next5 = prev5 + 5;
    let d1 = prev5.abs_diff(50) / 5;
    let d2 = next5.abs_diff(50) / 5;
    score += (d1.min(d2) * 10) as u32;
    score
}

/// Encode `data` as an ISO/IEC 18004 Byte-Mode QR code (Versions 1–6, EC Level L).
pub fn encode_qr_matrix(data: &[u8]) -> Result<QrMatrix, String> {
    let spec = VERSIONS_EC_L
        .iter()
        .find(|s| data.len() <= s.capacity_bytes)
        .ok_or_else(|| {
            format!(
                "QR payload too long ({} bytes; max {} for Version 6-L)",
                data.len(),
                VERSIONS_EC_L[VERSIONS_EC_L.len() - 1].capacity_bytes
            )
        })?;
    let size = 17 + 4 * spec.version as usize;
    let mut base = vec![false; size * size];
    let mut is_fn = vec![false; size * size];

    draw_finder(&mut base, &mut is_fn, size, 0, 0);
    draw_finder(&mut base, &mut is_fn, size, 0, size - 7);
    draw_finder(&mut base, &mut is_fn, size, size - 7, 0);

    for i in 8..(size - 8) {
        let dark = i % 2 == 0;
        if !is_fn[6 * size + i] {
            set_fn(&mut base, &mut is_fn, size, 6, i, dark);
        }
        if !is_fn[i * size + 6] {
            set_fn(&mut base, &mut is_fn, size, i, 6, dark);
        }
    }

    if let Some(center) = spec.align_center {
        draw_alignment(&mut base, &mut is_fn, size, center);
    }

    // Mandatory dark module at (4*version + 9, 8).
    set_fn(&mut base, &mut is_fn, size, 4 * spec.version as usize + 9, 8, true);
    reserve_format_strips(&mut is_fn, size);

    // Place codewords in upward/downward 2-column zigzag skipping col 6.
    let codewords = encode_codewords(data, spec);
    let total_bits = codewords.len() * 8;
    let mut bit_idx = 0usize;
    let mut col = size as isize - 1;
    let mut upward = true;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        for step in 0..size {
            let r = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let c = (col - dx) as usize;
                let idx = r * size + c;
                if is_fn[idx] {
                    continue;
                }
                if bit_idx < total_bits {
                    let b = ((codewords[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0;
                    base[idx] = b;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        col -= 2;
    }

    let mut best_modules = Vec::new();
    let mut best_score = u32::MAX;
    for mask in 0u8..8 {
        let mut cand = base.clone();
        for r in 0..size {
            for c in 0..size {
                let idx = r * size + c;
                if !is_fn[idx] && mask_bit(mask, r, c) {
                    cand[idx] = !cand[idx];
                }
            }
        }
        write_format_bits(&mut cand, size, mask);
        let score = penalty_score(&cand, size);
        if score < best_score {
            best_score = score;
            best_modules = cand;
        }
    }

    Ok(QrMatrix {
        version: spec.version,
        size,
        modules: best_modules,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_versions_1_through_6_and_rejects_oversize() {
        let samples: &[(usize, u8, usize)] = &[
            (17, 1, 21),
            (32, 2, 25),
            (53, 3, 29),
            (78, 4, 33),
            (106, 5, 37),
            (134, 6, 41),
        ];
        for &(len, exp_v, exp_size) in samples {
            let payload = vec![b'A'; len];
            let qr = encode_qr_matrix(&payload).unwrap();
            assert_eq!(qr.version, exp_v);
            assert_eq!(qr.size, exp_size);
            assert_eq!(qr.modules.len(), exp_size * exp_size);
            // Mandatory dark module (4*v + 9, 8)
            assert!(qr.get(4 * exp_v as usize + 9, 8));
        }
        assert!(encode_qr_matrix(&vec![b'X'; 135]).is_err());
    }

    #[test]
    fn pairing_urls_render_bgra_with_quiet_zone_and_optional_dump() {
        let urls = [
            "https://192.168.123.103:8012/",
            "https://studio-vr.example.com/",
            "https://relay.example.com/a/very/long/pico4/pairing/route/with/query?session=0123456789abcdef&mode=webxr&view=triple-1344x480",
        ];
        let dump_dir = std::env::var_os("DOROBOT_QR_DUMP_DIR").map(std::path::PathBuf::from);
        for (i, url) in urls.iter().enumerate() {
            let qr = encode_qr_matrix(url.as_bytes()).unwrap();
            if i == 2 {
                assert_eq!(qr.version, 6);
                assert_eq!(qr.size, 41);
            }
            let (px, bgra) = qr.to_bgra_u32(164, 4);
            assert_eq!(bgra.len(), px * px);
            assert!(px >= qr.size + 8);
            // Quiet zone border pixels are pure white.
            for x in 0..px {
                assert_eq!(bgra[x], 0xFFFF_FFFF);
                assert_eq!(bgra[(px - 1) * px + x], 0xFFFF_FFFF);
                assert_eq!(bgra[x * px], 0xFFFF_FFFF);
                assert_eq!(bgra[x * px + (px - 1)], 0xFFFF_FFFF);
            }
            if let Some(dir) = &dump_dir {
                std::fs::create_dir_all(dir).unwrap();
                let mut bytes = Vec::with_capacity(8 + bgra.len() * 4);
                bytes.extend_from_slice(&(px as u32).to_le_bytes());
                bytes.extend_from_slice(&(px as u32).to_le_bytes());
                for p in &bgra {
                    bytes.extend_from_slice(&p.to_le_bytes());
                }
                std::fs::write(dir.join(format!("qr_{i}.bgra")), bytes).unwrap();
            }
        }
    }
}
