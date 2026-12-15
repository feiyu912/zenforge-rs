//! Minimal QR Code generator (ISO/IEC 18004 byte mode, ECC level L, versions
//! 1–10) producing a self-contained SVG. Pure stdlib so the pairing endpoint
//! can return a scannable code without any external crate.

/// One QR version's geometry and ECC block layout for level L.
struct Version {
    size: usize,
    data_codewords: usize,
    ec_per_block: usize,
    blocks: &'static [(usize, usize)],
}

const VERSIONS: [Version; 10] = [
    Version {
        size: 21,
        data_codewords: 19,
        ec_per_block: 7,
        blocks: &[(1, 19)],
    },
    Version {
        size: 25,
        data_codewords: 34,
        ec_per_block: 10,
        blocks: &[(1, 34)],
    },
    Version {
        size: 29,
        data_codewords: 55,
        ec_per_block: 15,
        blocks: &[(1, 55)],
    },
    Version {
        size: 33,
        data_codewords: 80,
        ec_per_block: 20,
        blocks: &[(1, 80)],
    },
    Version {
        size: 37,
        data_codewords: 108,
        ec_per_block: 26,
        blocks: &[(1, 108)],
    },
    Version {
        size: 41,
        data_codewords: 136,
        ec_per_block: 18,
        blocks: &[(2, 68)],
    },
    Version {
        size: 45,
        data_codewords: 156,
        ec_per_block: 20,
        blocks: &[(2, 78)],
    },
    Version {
        size: 49,
        data_codewords: 194,
        ec_per_block: 24,
        blocks: &[(2, 97)],
    },
    Version {
        size: 53,
        data_codewords: 232,
        ec_per_block: 30,
        blocks: &[(2, 116)],
    },
    Version {
        size: 57,
        data_codewords: 274,
        ec_per_block: 18,
        blocks: &[(2, 68), (2, 69)],
    },
];

/// GF(256) arithmetic with primitive polynomial 0x11D (`x^8+x^4+x^3+x^2+1`).
struct Gf;

impl Gf {
    fn mul(mut a: u8, mut b: u8) -> u8 {
        let mut result = 0u8;
        while b != 0 {
            if b & 1 != 0 {
                result ^= a;
            }
            let high = a & 0x80 != 0;
            a <<= 1;
            if high {
                a ^= 0x1D;
            }
            b >>= 1;
        }
        result
    }

    fn pow(mut base: u8, mut exp: usize) -> u8 {
        let mut result = 1u8;
        while exp > 0 {
            if exp & 1 != 0 {
                result = Self::mul(result, base);
            }
            base = Self::mul(base, base);
            exp >>= 1;
        }
        result
    }
}

/// Reed–Solomon error-correction codewords for one data block.
///
/// Divides the data polynomial (highest degree first) by the generator
/// `∏_{i=0}^{ec_len-1} (x - α^i)` in GF(256); the remainder is the ECC.
fn rs_ec(data: &[u8], ec_len: usize) -> Vec<u8> {
    let mut generator = vec![1u8]; // coefficients, highest degree first
    for i in 0..ec_len {
        let root = Gf::pow(2, i);
        let mut next = vec![0u8; generator.len() + 1];
        for (j, &coefficient) in generator.iter().enumerate() {
            next[j] ^= coefficient;
            next[j + 1] ^= Gf::mul(coefficient, root);
        }
        generator = next;
    }
    let mut rem = vec![0u8; ec_len];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= Gf::mul(generator[i + 1], factor);
        }
    }
    rem
}

/// Interleaves the data blocks and their error-correction blocks per spec.
fn interleave(data: &[u8], version: &Version) -> Vec<u8> {
    let mut data_blocks: Vec<&[u8]> = Vec::new();
    let mut ec_blocks: Vec<Vec<u8>> = Vec::new();
    let mut offset = 0;
    for &(count, len) in version.blocks {
        for _ in 0..count {
            let block = &data[offset..offset + len];
            offset += len;
            data_blocks.push(block);
            ec_blocks.push(rs_ec(block, version.ec_per_block));
        }
    }
    let mut out = Vec::with_capacity(data.len() + ec_blocks.len() * version.ec_per_block);
    for i in 0..data_blocks.iter().map(|b| b.len()).max().unwrap_or(0) {
        for block in &data_blocks {
            if let Some(&byte) = block.get(i) {
                out.push(byte);
            }
        }
    }
    for i in 0..version.ec_per_block {
        for block in &ec_blocks {
            out.push(block[i]);
        }
    }
    out
}

/// Encodes `data` as a byte-mode QR matrix, choosing the smallest version
/// that fits; returns `None` when it needs more than version 10-L.
fn encode_matrix(data: &[u8]) -> Option<Vec<Vec<bool>>> {
    let version = VERSIONS.iter().find(|v| {
        let count_bits = if v.size <= 41 { 8 } else { 16 };
        4 + count_bits + 8 * data.len() <= 8 * v.data_codewords
    })?;
    let size = version.size;

    // Bit stream: mode indicator (0100), char count, payload, terminator, pad.
    let mut bits: Vec<bool> = Vec::new();
    push_bits(&mut bits, 0b0100, 4);
    push_bits(
        &mut bits,
        data.len() as u32,
        if size <= 41 { 8 } else { 16 },
    );
    for &byte in data {
        push_bits(&mut bits, u32::from(byte), 8);
    }
    let capacity = 8 * version.data_codewords;
    let terminator = (capacity - bits.len()).min(4);
    push_bits(&mut bits, 0, terminator);
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut codewords: Vec<u8> = bits
        .chunks(8)
        .map(|chunk| {
            chunk
                .iter()
                .fold(0u8, |acc, &bit| (acc << 1) | u8::from(bit))
        })
        .collect();
    let mut pad = 0xECu8;
    while codewords.len() < version.data_codewords {
        codewords.push(pad);
        pad ^= 0xEC ^ 0x11;
    }
    let codewords = interleave(&codewords, version);

    // Function patterns first, then payload bits in the two-column zigzag
    // from the bottom-right, then the format-information bits.
    let mut modules = vec![vec![false; size]; size];
    let mut is_function = vec![vec![false; size]; size];
    place_function_patterns(&mut modules, &mut is_function, version);
    let mut bit_index = 0;
    let total_bits = codewords.len() * 8;
    let mut column = size - 1;
    let mut upward = true;
    loop {
        if column == 6 {
            column -= 1;
        }
        for row_step in 0..size {
            let row = if upward {
                size - 1 - row_step
            } else {
                row_step
            };
            for x in [column, column - 1] {
                if is_function[row][x] {
                    continue;
                }
                let bit = if bit_index < total_bits {
                    let byte = codewords[bit_index / 8];
                    (byte >> (7 - bit_index % 8)) & 1 != 0
                } else {
                    false
                };
                bit_index += 1;
                modules[row][x] = bit ^ mask_bit(row, x);
            }
        }
        if column < 2 {
            break;
        }
        column -= 2;
        upward = !upward;
    }
    apply_format_info(&mut modules);
    Some(modules)
}

fn push_bits(bits: &mut Vec<bool>, value: u32, count: usize) {
    for shift in (0..count).rev() {
        bits.push((value >> shift) & 1 != 0);
    }
}

/// Mask pattern 0: `(row + col) % 2 == 0`.
fn mask_bit(row: usize, col: usize) -> bool {
    (row + col).is_multiple_of(2)
}

fn place_function_patterns(
    modules: &mut [Vec<bool>],
    is_function: &mut [Vec<bool>],
    version: &Version,
) {
    let size = version.size;
    let mut set = |row: usize, col: usize, dark: bool| {
        modules[row][col] = dark;
        is_function[row][col] = true;
    };

    // Finder patterns (7×7) plus one-module light separators.
    for &(base_row, base_col) in &[(0usize, 0usize), (0, size - 7), (size - 7, 0)] {
        for row in base_row.saturating_sub(1)..=(base_row + 7).min(size - 1) {
            for col in base_col.saturating_sub(1)..=(base_col + 7).min(size - 1) {
                let in_finder =
                    row >= base_row && row < base_row + 7 && col >= base_col && col < base_col + 7;
                let dark = in_finder && is_finder_dark(row - base_row, col - base_col);
                set(row, col, dark);
            }
        }
    }

    // Alignment patterns: centers per version; ones overlapping finders skip.
    let centers: &[usize] = match size {
        21 => &[],
        25 => &[18],
        29 => &[22],
        33 => &[26],
        37 => &[30],
        41 => &[6, 34],
        45 => &[6, 22, 38],
        49 => &[6, 24, 42],
        53 => &[6, 26, 46],
        _ => &[6, 28, 50],
    };
    let alignment_centers: Vec<usize> = centers.to_vec();
    let finder_zones = [(0usize, 0usize), (0, size - 8), (size - 8, 0)];
    for &row_center in &alignment_centers {
        for &col_center in &alignment_centers {
            if finder_zones.iter().any(|&(r, c)| {
                row_center >= r && row_center < r + 8 && col_center >= c && col_center < c + 8
            }) {
                continue;
            }
            for row in (row_center - 2)..=(row_center + 2) {
                for col in (col_center - 2)..=(col_center + 2) {
                    let dark = row.abs_diff(row_center).max(col.abs_diff(col_center)) != 1;
                    set(row, col, dark);
                }
            }
        }
    }

    // Timing patterns on row 6 and column 6 between the finder separators.
    for i in 8..=size - 9 {
        set(6, i, i % 2 == 0);
        set(i, 6, i % 2 == 0);
    }

    // Reserve format-information areas (values filled in later).
    for i in 0..9 {
        set(8, i, false);
        set(i, 8, false);
    }
    for i in 0..8 {
        set(8, size - 1 - i, false);
        set(size - 1 - i, 8, false);
    }
    // The dark module is always on and never part of format info.
    set(size - 8, 8, true);

    // Timing patterns on row 6 and column 6 between the finder separators;
    // re-applied after the format reservation so the reserved cells at (6,8)
    // and (8,6) do not clobber it.
    for i in 8..=size - 9 {
        set(6, i, i % 2 == 0);
        set(i, 6, i % 2 == 0);
    }

    // Version information (versions 7–10): two 6×3 blocks.
    if version_number(version) >= 7 {
        let bits = version_info(version_number(version));
        for i in 0..18 {
            let dark = (bits >> i) & 1 != 0;
            let row = i / 3;
            let col = size - 11 + i % 3;
            set(row, col, dark);
            set(col, row, dark);
        }
    }
}

fn version_number(version: &Version) -> usize {
    (version.size - 17) / 4
}

fn is_finder_dark(row: usize, col: usize) -> bool {
    let outside = row == 0 || row == 6 || col == 0 || col == 6;
    let inside = (2..=4).contains(&row) && (2..=4).contains(&col);
    outside || inside
}

/// 18-bit version information for versions 7–10 (BCH(18,6), generator 0x1F25).
fn version_info(version: usize) -> u32 {
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    ((version as u32) << 12) | rem
}

/// Places the 15 format information bits for ECC level L (01) and mask 0.
fn apply_format_info(modules: &mut [Vec<bool>]) {
    let format = format_bits();
    let bit = |i: usize| format & (1u32 << i) != 0;
    let size = modules.len();

    // Around the top-left finder: bits 0..5 above column 8, bits 6..8 below
    // row 8, bits 9..14 right of the vertical timing column.
    for (i, row) in modules.iter_mut().take(6).enumerate() {
        row[8] = bit(i);
    }
    modules[7][8] = bit(6);
    modules[8][8] = bit(7);
    modules[8][7] = bit(8);
    for (i, cell) in modules[8].iter_mut().take(6).enumerate() {
        *cell = bit(14 - i);
    }

    // Second copy: bits 0..7 below the top-right finder (row 8, right side),
    // bits 9..14 to the right of the bottom-left finder (column 8, bottom).
    for i in 0..=7 {
        modules[8][size - 1 - i] = bit(i);
    }
    for i in 9..15 {
        modules[size - 1 - (i - 9)][8] = bit(i);
    }
}

/// The 15-bit format string for ECC level L (01) and mask pattern 0.
fn format_bits() -> u32 {
    let data = 0b01000u32;
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    ((data << 10) | rem) ^ 0x5412
}

/// Renders `data` as a crisp black-on-white SVG QR code with a 4-module quiet
/// zone; returns `None` when the payload exceeds version 10-L capacity.
pub fn svg(data: &str) -> Option<String> {
    let matrix = encode_matrix(data.as_bytes())?;
    let modules = matrix.len();
    let quiet = 4usize;
    let total = modules + quiet * 2;
    let mut rects = String::new();
    for (row, line) in matrix.iter().enumerate() {
        for (col, &dark) in line.iter().enumerate() {
            if dark {
                rects.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"1\" height=\"1\"/>",
                    col + quiet,
                    row + quiet
                ));
            }
        }
    }
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\" \
shape-rendering=\"crispEdges\" role=\"img\" aria-label=\"Pairing QR code\">\
<rect width=\"{total}\" height=\"{total}\" fill=\"#ffffff\"/>\
<g fill=\"#000000\">{rects}</g></svg>"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version_for(size: usize) -> &'static Version {
        VERSIONS
            .iter()
            .find(|v| v.size == size)
            .expect("known version")
    }

    /// Reads the raw (unmasked) codewords back from a matrix.
    fn read_codewords(matrix: &[Vec<bool>], version: &Version) -> Vec<u8> {
        let size = matrix.len();
        let mut is_function = vec![vec![false; size]; size];
        let mut scratch = vec![vec![false; size]; size];
        place_function_patterns(&mut scratch, &mut is_function, version);
        let mut bits: Vec<bool> = Vec::new();
        let mut column = size - 1;
        let mut upward = true;
        loop {
            if column == 6 {
                column -= 1;
            }
            for row_step in 0..size {
                let row = if upward {
                    size - 1 - row_step
                } else {
                    row_step
                };
                for x in [column, column - 1] {
                    if !is_function[row][x] {
                        bits.push(matrix[row][x] ^ mask_bit(row, x));
                    }
                }
            }
            if column < 2 {
                break;
            }
            column -= 2;
            upward = !upward;
        }
        let total_codewords = version.data_codewords
            + version.ec_per_block * version.blocks.iter().map(|b| b.0).sum::<usize>();
        bits.chunks(8)
            .take(total_codewords)
            .map(|chunk| chunk.iter().fold(0u8, |acc, &b| (acc << 1) | u8::from(b)))
            .collect()
    }

    /// Inverts the interleaving and checks every RS block's syndromes vanish.
    fn decode_payload(matrix: &[Vec<bool>], version: &Version) -> Vec<u8> {
        let raw = read_codewords(matrix, version);
        let total_data: usize = version.data_codewords;
        let total_ec = version.ec_per_block * version.blocks.iter().map(|b| b.0).sum::<usize>();
        assert_eq!(raw.len(), total_data + total_ec);

        // De-interleave into per-block data + ECC honoring block lengths.
        let mut lengths: Vec<usize> = Vec::new();
        for &(count, len) in version.blocks {
            lengths.extend(std::iter::repeat_n(len, count));
        }
        let block_count = lengths.len();
        let max_data = lengths.iter().copied().max().unwrap_or(0);
        let mut blocks: Vec<Vec<u8>> = vec![Vec::new(); block_count];
        let mut idx = 0;
        for i in 0..max_data {
            for (b, &len) in lengths.iter().enumerate() {
                if i < len {
                    blocks[b].push(raw[idx]);
                    idx += 1;
                }
            }
        }
        let mut ecs: Vec<Vec<u8>> = vec![Vec::new(); block_count];
        for _ in 0..version.ec_per_block {
            for ec in &mut ecs {
                ec.push(raw[idx]);
                idx += 1;
            }
        }
        let mut payload = Vec::new();
        for (b, block) in blocks.iter().enumerate() {
            let ec = &ecs[b];
            for root_index in 0..version.ec_per_block {
                let root = Gf::pow(2, root_index);
                let mut value = 0u8;
                for byte in block.iter().chain(ec.iter()) {
                    value = Gf::mul(value, root) ^ byte;
                }
                assert_eq!(value, 0, "block {b} syndrome at α^{root_index}");
            }
            payload.extend_from_slice(block);
        }
        payload
    }

    #[test]
    fn format_bits_match_the_spec_table() {
        assert_eq!(format_bits(), 0x77C4);
    }

    #[test]
    fn typical_pair_url_encodes_to_version_3_or_4() {
        let url = "http://192.168.1.23:8787/#pair=123456";
        let svg = svg(url).expect("pair url fits");
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("<rect"));
        assert!(svg.contains("fill=\"#ffffff\""));
        assert!(
            svg.contains("viewBox=\"0 0 37 37\""),
            "29 modules + 4 quiet each side"
        );
        let matrix = encode_matrix(url.as_bytes()).unwrap();
        assert!(
            matrix.len() == 29 || matrix.len() == 33,
            "got {}",
            matrix.len()
        );
    }

    #[test]
    fn finder_patterns_are_where_they_belong() {
        let matrix = encode_matrix(b"http://100.64.0.7:8787/#pair=654321").unwrap();
        let size = matrix.len();
        for (top, left) in [(0, 0), (0, size - 7), (size - 7, 0)] {
            for r in 0..7 {
                for c in 0..7 {
                    assert_eq!(
                        matrix[top + r][left + c],
                        is_finder_dark(r, c),
                        "finder at ({top},{left}) cell ({r},{c})"
                    );
                }
            }
        }
        assert!(!matrix[7][0..8].iter().any(|&d| d));
        assert!(!(0..8).any(|r| matrix[r][7]));
        assert!(matrix[size - 8][8], "dark module");
        // Format bits are readable at both copies.
        let format = format_bits();
        for i in 0..=5 {
            assert_eq!(matrix[i][8], format & (1 << i) != 0, "tl bit {i}");
            assert_eq!(matrix[8][i], format & (1 << (14 - i)) != 0, "tl row {i}");
        }
        for i in 0..=7 {
            assert_eq!(
                matrix[8][size - 1 - i],
                format & (1 << i) != 0,
                "tr bit {i}"
            );
        }
    }

    #[test]
    fn timing_patterns_alternate() {
        let matrix = encode_matrix(b"http://10.0.0.5:8787/#pair=000001").unwrap();
        let size = matrix.len();
        for i in 8..=size - 9 {
            assert_eq!(matrix[6][i], i % 2 == 0, "row timing {i}");
            assert_eq!(matrix[i][6], i % 2 == 0, "col timing {i}");
        }
    }

    #[test]
    fn payload_round_trips_and_ecc_syndromes_vanish() {
        for url in [
            "http://192.168.1.23:8787/#pair=123456",
            "http://100.64.12.34:8787/#pair=987654",
            &format!("http://192.168.100.200:8787/#pair={}", "123456".repeat(7)),
        ] {
            let matrix = encode_matrix(url.as_bytes()).unwrap();
            let version = version_for(matrix.len());
            let payload = decode_payload(&matrix, version);
            assert_eq!(payload[0] >> 4, 0b0100, "byte-mode indicator");
            let count_bits = if version.size <= 41 { 8 } else { 16 };
            let mut bits: Vec<bool> = payload
                .iter()
                .flat_map(|byte| (0..8).map(move |s| (byte >> (7 - s)) & 1 != 0))
                .collect();
            bits.drain(..4);
            let count = bits
                .drain(..count_bits)
                .fold(0usize, |acc, b| (acc << 1) | usize::from(b));
            assert_eq!(count, url.len());
            let decoded: String = bits
                .chunks(8)
                .take(count)
                .map(|chunk| chunk.iter().fold(0u8, |acc, &b| (acc << 1) | u8::from(b)) as char)
                .collect();
            assert_eq!(decoded, url);
        }
    }

    #[test]
    fn short_urls_pick_smaller_versions() {
        assert_eq!(encode_matrix(b"hi").unwrap().len(), 21);
        assert_eq!(
            encode_matrix(b"http://192.168.0.5:8787/#pair=000000")
                .unwrap()
                .len(),
            29
        );
    }

    #[test]
    fn multi_block_version_10_round_trips() {
        // 268 bytes: 16-bit char count + payload stays under 274 data codewords.
        let url = format!("http://192.168.100.200:8787/#pair={}", "9".repeat(230));
        let matrix = encode_matrix(url.as_bytes()).unwrap();
        assert_eq!(matrix.len(), 57);
        let payload = decode_payload(&matrix, version_for(57));
        assert_eq!(payload.len(), 274);
        // Version-info block is placed for v10.
        let info = version_info(10);
        for i in 0..18 {
            let expected = (info >> i) & 1 != 0;
            assert_eq!(matrix[i / 3][57 - 11 + i % 3], expected);
            assert_eq!(matrix[57 - 11 + i % 3][i / 3], expected);
        }
        // Alignment patterns: v10 centers are 6/28/50, skipping the three
        // finder corners; check a center and its light ring.
        for (r, c) in [
            (6usize, 28usize),
            (28, 6),
            (28, 28),
            (50, 50),
            (50, 28),
            (28, 50),
        ] {
            assert!(matrix[r][c], "alignment center ({r},{c})");
            assert!(!matrix[r + 1][c], "alignment ring ({r},{c})");
            assert!(!matrix[r][c + 1], "alignment ring ({r},{c})");
            assert!(!matrix[r - 1][c], "alignment ring ({r},{c})");
            assert!(!matrix[r][c - 1], "alignment ring ({r},{c})");
        }
    }
}
