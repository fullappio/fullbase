//! QR code encoder for `/v1/avatars/qr`.
//!
//! The PHP reference draws the matrix produced by `chillerlan/php-qrcode` with
//! its default options: byte mode, error correction level L, an automatically
//! chosen mask and the smallest version that fits. The implementation here
//! follows the same standard tables so the matrix, and therefore the picture,
//! matches the reference for the same text.

/// Error correction level L, as used by the reference defaults.
const ECC_CODEWORDS_PER_BLOCK: [i32; 41] = [
    -1, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28, 30, 30, 26, 28, 30, 30,
    30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
];

const NUM_ERROR_CORRECTION_BLOCKS: [i32; 41] = [
    -1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13, 14, 15, 16, 17, 18,
    19, 19, 20, 21, 22, 24, 25,
];

/// A dark/light module matrix without the quiet zone.
pub(super) struct Code {
    /// Modules along one edge, `17 + 4 * version`.
    pub size: usize,
    /// Row-major modules, `true` for dark.
    pub modules: Vec<bool>,
}

impl Code {
    pub(super) fn dark(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }
}

/// Encodes `text` (UTF-8, byte mode) as a QR code.
///
/// The largest text a version 40 level-L code holds in byte mode is 2953
/// bytes; callers cap the parameter below that.
pub(super) fn encode(text: &str) -> Code {
    let data = text.as_bytes();
    let version = (1..=40)
        .find(|&version| {
            let count_bits = if version <= 9 { 8 } else { 16 };
            4 + count_bits + 8 * data.len() <= 8 * data_codewords(version)
        })
        .unwrap_or(40);

    let mut bits = Bits::default();
    bits.push(0b0100, 4);
    bits.push(data.len() as u32, if version <= 9 { 8 } else { 16 });
    for &byte in data {
        bits.push(u32::from(byte), 8);
    }
    let capacity = 8 * data_codewords(version);
    bits.push(0, (capacity - bits.len()).min(4));
    bits.push(0, (8 - bits.len() % 8) % 8);
    let mut pad = 0xEC;
    while bits.len() < capacity {
        bits.push(pad, 8);
        pad ^= 0xEC ^ 0x11;
    }

    let codewords = interleave(&bits.bytes(), version);
    let mut matrix = Matrix::new(version);
    matrix.draw_function_patterns();
    matrix.draw_codewords(&codewords);

    let mut best: Option<(i32, Vec<bool>)> = None;
    for mask in 0..8 {
        let candidate = matrix.masked(mask);
        let penalty = penalty(&candidate, matrix.size);
        if best.as_ref().is_none_or(|(score, _)| penalty < *score) {
            best = Some((penalty, candidate));
        }
    }
    Code { size: matrix.size, modules: best.expect("every mask yields a matrix").1 }
}

fn data_codewords(version: usize) -> usize {
    raw_data_modules(version) / 8
        - ECC_CODEWORDS_PER_BLOCK[version] as usize * NUM_ERROR_CORRECTION_BLOCKS[version] as usize
}

/// Modules available for data and error correction, before format and timing
/// patterns are taken out. Standard `getNumRawDataModules`.
fn raw_data_modules(version: usize) -> usize {
    let mut result = (16 * version + 128) * version + 64;
    if version >= 2 {
        let align = version / 7 + 2;
        result -= (25 * align - 10) * align - 55;
        if version >= 7 {
            result -= 36;
        }
    }
    result
}

#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn push(&mut self, value: u32, count: usize) {
        for index in (0..count).rev() {
            self.0.push((value >> index) & 1 == 1);
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.chunks(8).map(|chunk| chunk.iter().fold(0, |byte, &bit| byte << 1 | u8::from(bit))).collect()
    }
}

struct Block {
    data: Vec<u8>,
    ecc: Vec<u8>,
}

fn interleave(bytes: &[u8], version: usize) -> Vec<u8> {
    let raw = raw_data_modules(version) / 8;
    let blocks = NUM_ERROR_CORRECTION_BLOCKS[version] as usize;
    let ecc = ECC_CODEWORDS_PER_BLOCK[version] as usize;
    let short = raw / blocks - ecc;
    let short_blocks = blocks - raw % blocks;

    let mut out = Vec::with_capacity(raw);
    let mut source = bytes.iter().copied();
    let mut parts = Vec::with_capacity(blocks);
    for index in 0..blocks {
        let capacity = short + usize::from(index >= short_blocks);
        let data: Vec<u8> = source.by_ref().take(capacity).collect();
        let ecc = reed_solomon(&data, ecc);
        parts.push(Block { data, ecc });
    }
    let widest = short + usize::from(short_blocks < blocks);
    for offset in 0..widest {
        for part in &parts {
            if let Some(&byte) = part.data.get(offset) {
                out.push(byte);
            }
        }
    }
    for offset in 0..ecc {
        for part in &parts {
            out.push(part.ecc[offset]);
        }
    }
    out
}

fn reed_solomon(data: &[u8], degree: usize) -> Vec<u8> {
    // Generator polynomial, highest degree first: x^degree + g[1]x^(degree-1) + ... + g[degree].
    let mut generator = vec![1u8];
    for i in 0..degree {
        let root = gf_pow(2, i as u8);
        let mut next = vec![0u8; generator.len() + 1];
        for (index, &coefficient) in generator.iter().enumerate() {
            next[index] ^= coefficient;
            next[index + 1] ^= gf_mul(coefficient, root);
        }
        generator = next;
    }

    let mut remainder = vec![0u8; degree];
    for &byte in data {
        let factor = byte ^ remainder[0];
        remainder.rotate_left(1);
        remainder[degree - 1] = 0;
        for index in 0..degree {
            remainder[index] ^= gf_mul(generator[index + 1], factor);
        }
    }
    remainder
}

/// Carry-less multiplication in GF(2^8) modulo `x^8 + x^4 + x^3 + x^2 + 1`.
fn gf_mul(left: u8, right: u8) -> u8 {
    let mut product = 0u16;
    let mut term = u16::from(left);
    let mut bits = right;
    while bits != 0 {
        if bits & 1 != 0 {
            product ^= term;
        }
        bits >>= 1;
        term <<= 1;
        if term & 0x100 != 0 {
            term ^= 0x11D;
        }
    }
    product as u8
}

fn gf_pow(base: u8, exponent: u8) -> u8 {
    let mut result = 1;
    for _ in 0..exponent {
        result = gf_mul(result, base);
    }
    result
}

struct Matrix {
    size: usize,
    modules: Vec<bool>,
    functions: Vec<bool>,
}

impl Matrix {
    fn new(version: usize) -> Self {
        let size = version * 4 + 17;
        Matrix { size, modules: vec![false; size * size], functions: vec![false; size * size] }
    }

    fn set(&mut self, x: usize, y: usize, dark: bool) {
        self.modules[y * self.size + x] = dark;
    }

    fn set_function(&mut self, x: usize, y: usize, dark: bool) {
        self.set(x, y, dark);
        self.functions[y * self.size + x] = true;
    }

    fn is_function(&self, x: usize, y: usize) -> bool {
        self.functions[y * self.size + x]
    }

    fn draw_function_patterns(&mut self) {
        let size = self.size;
        for index in 0..size {
            self.set_function(6, index, index % 2 == 0);
            self.set_function(index, 6, index % 2 == 0);
        }
        self.draw_finder(3, 3);
        self.draw_finder(size - 4, 3);
        self.draw_finder(3, size - 4);

        let positions = alignment_positions(size);
        let last = positions.len();
        for (index, &x) in positions.iter().enumerate() {
            for (other, &y) in positions.iter().enumerate() {
                if (index == 0 && other == 0) || (index == 0 && other == last - 1) || (index == last - 1 && other == 0)
                {
                    continue;
                }
                self.draw_alignment(x, y);
            }
        }
        self.draw_format_bits(0);
        self.draw_version_bits();
    }

    fn draw_finder(&mut self, x: usize, y: usize) {
        let size = self.size;
        for dy in -4i32..=4 {
            for dx in -4i32..=4 {
                let xx = x as i32 + dx;
                let yy = y as i32 + dy;
                if (0..size as i32).contains(&xx) && (0..size as i32).contains(&yy) {
                    let distance = dx.abs().max(dy.abs());
                    self.set_function(xx as usize, yy as usize, distance != 2 && distance != 4);
                }
            }
        }
    }

    fn draw_alignment(&mut self, x: usize, y: usize) {
        for dy in -2i32..=2 {
            for dx in -2i32..=2 {
                self.set_function((x as i32 + dx) as usize, (y as i32 + dy) as usize, dx.abs().max(dy.abs()) != 1);
            }
        }
    }

    fn draw_format_bits(&mut self, mask: u8) {
        let size = self.size;
        let data = 0b01u32 << 3 | u32::from(mask);
        let mut remainder = data;
        for _ in 0..10 {
            remainder = ((remainder << 1) ^ ((remainder >> 9) & 1) * 0x537) & 0x3FF;
        }
        let bits = (data << 10 | remainder) ^ 0x5412;

        let bit = |index: usize| (bits >> index) & 1 == 1;
        for index in 0..=5 {
            self.set_function(8, index, bit(index));
        }
        self.set_function(8, 7, bit(6));
        self.set_function(8, 8, bit(7));
        self.set_function(7, 8, bit(8));
        for index in 9..15 {
            self.set_function(14 - index, 8, bit(index));
        }
        for index in 0..8 {
            self.set_function(size - 1 - index, 8, bit(index));
        }
        for index in 8..15 {
            self.set_function(8, size - 15 + index, bit(index));
        }
        self.set_function(8, size - 8, true);
    }

    fn draw_version_bits(&mut self) {
        let version = (self.size - 17) / 4;
        if version < 7 {
            return;
        }
        let mut remainder = version as u32;
        for _ in 0..12 {
            remainder = ((remainder << 1) ^ ((remainder >> 11) & 1) * 0x1F25) & 0xFFF;
        }
        let bits = (version as u32) << 12 | remainder;
        let size = self.size;
        for index in 0..18 {
            let bit = (bits >> index) & 1 == 1;
            let a = size - 11 + index % 3;
            let b = index / 3;
            self.set_function(a, b, bit);
            self.set_function(b, a, bit);
        }
    }

    fn draw_codewords(&mut self, codewords: &[u8]) {
        let size = self.size;
        let mut index = 0usize;
        let mut right = size - 1;
        while right >= 1 {
            if right == 6 {
                right = 5;
            }
            for vertical in 0..size {
                for offset in 0..2 {
                    let x = right - offset;
                    let upward = (right + 1) & 2 == 0;
                    let y = if upward { size - 1 - vertical } else { vertical };
                    if !self.is_function(x, y) && index < codewords.len() * 8 {
                        let byte = codewords[index / 8];
                        self.set(x, y, (byte >> (7 - index % 8)) & 1 == 1);
                        index += 1;
                    }
                }
            }
            if right < 2 {
                break;
            }
            right -= 2;
        }
    }

    fn masked(&self, mask: u8) -> Vec<bool> {
        let mut candidate =
            Matrix { size: self.size, modules: self.modules.clone(), functions: self.functions.clone() };
        candidate.draw_format_bits(mask);
        for y in 0..self.size {
            for x in 0..self.size {
                let index = y * self.size + x;
                if !candidate.functions[index] && masked_bit(mask, x, y) {
                    candidate.modules[index] = !candidate.modules[index];
                }
            }
        }
        candidate.modules
    }
}

fn alignment_positions(size: usize) -> Vec<usize> {
    let version = (size - 17) / 4;
    if version == 1 {
        return Vec::new();
    }
    let count = version / 7 + 2;
    let step = if version == 32 { 26 } else { ((version * 4 + 4) as f32 / (count * 2 - 2) as f32).ceil() as usize * 2 };
    let mut positions = vec![6];
    let mut position = version * 4 + 10;
    while positions.len() < count {
        positions.insert(1, position);
        position -= step;
    }
    positions
}

fn masked_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (x / 3 + y / 2) % 2 == 0,
        5 => x * y % 2 + x * y % 3 == 0,
        6 => (x * y % 2 + x * y % 3) % 2 == 0,
        7 => ((x + y) % 2 + x * y % 3) % 2 == 0,
        _ => false,
    }
}

fn penalty(modules: &[bool], size: usize) -> i32 {
    let at = |x: usize, y: usize| modules[y * size + x];
    let mut result = 0i32;

    for y in 0..size {
        let mut run = 1;
        for x in 1..size {
            if at(x, y) == at(x - 1, y) {
                run += 1;
            } else {
                if run >= 5 {
                    result += 3 + (run - 5);
                }
                run = 1;
            }
        }
        if run >= 5 {
            result += 3 + (run - 5);
        }
    }
    for x in 0..size {
        let mut run = 1;
        for y in 1..size {
            if at(x, y) == at(x, y - 1) {
                run += 1;
            } else {
                if run >= 5 {
                    result += 3 + (run - 5);
                }
                run = 1;
            }
        }
        if run >= 5 {
            result += 3 + (run - 5);
        }
    }

    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let color = at(x, y);
            if at(x + 1, y) == color && at(x, y + 1) == color && at(x + 1, y + 1) == color {
                result += 3;
            }
        }
    }

    const PATTERN: [bool; 11] = [true, false, true, true, true, false, true, false, false, false, false];
    for y in 0..size {
        for x in 0..size.saturating_sub(10) {
            let matches = (0..11).all(|offset| at(x + offset, y) == PATTERN[offset]);
            let reverse = (0..11).all(|offset| at(x + offset, y) == PATTERN[10 - offset]);
            if matches || reverse {
                result += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..size.saturating_sub(10) {
            let matches = (0..11).all(|offset| at(x, y + offset) == PATTERN[offset]);
            let reverse = (0..11).all(|offset| at(x, y + offset) == PATTERN[10 - offset]);
            if matches || reverse {
                result += 40;
            }
        }
    }

    let dark = modules.iter().filter(|&&dark| dark).count();
    let total = size * size;
    let deviation = (dark as i32 * 20 - total as i32 * 10).unsigned_abs() as usize;
    result += (((deviation + total - 1) / total).saturating_sub(1)) as i32 * 10;

    result
}
