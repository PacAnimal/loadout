//! Minimal zlib (RFC 1950) encoder: deflate (RFC 1951) with fixed Huffman codes and a hash-chain
//! LZ77 matcher. Enough for kitty `o=z` graphics payloads (large flat regions compress well).

const WINDOW: usize = 32 * 1024;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const HASH_BITS: u32 = 15;
const MAX_CHAIN: usize = 32;

/// length codes 257..=285: (base length, extra bits)
const LEN_BASE: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// distance codes 0..=29: (base distance, extra bits)
const DIST_BASE: [(u16, u8); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    /// lsb-first, as deflate packs everything except huffman codes
    fn put(&mut self, value: u32, count: u32) {
        self.acc |= u64::from(value) << self.n;
        self.n += count;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// huffman codes are sent msb-first
    fn code(&mut self, code: u32, len: u32) {
        let mut rev = 0;
        for i in 0..len {
            rev |= ((code >> i) & 1) << (len - 1 - i);
        }
        self.put(rev, len);
    }

    fn flush(&mut self) {
        if self.n > 0 {
            self.out.push(self.acc as u8);
            self.acc = 0;
            self.n = 0;
        }
    }
}

/// fixed literal/length code (RFC 1951 § 3.2.6)
fn lit(b: &mut Bits, sym: u32) {
    match sym {
        0..=143 => b.code(0x30 + sym, 8),
        144..=255 => b.code(0x190 + sym - 144, 9),
        256..=279 => b.code(sym - 256, 7),
        _ => b.code(0xc0 + sym - 280, 8),
    }
}

fn length(b: &mut Bits, len: usize) {
    let i = LEN_BASE
        .iter()
        .rposition(|&(base, _)| usize::from(base) <= len)
        .unwrap_or(0);
    let (base, extra) = LEN_BASE[i];
    lit(b, 257 + i as u32);
    if extra > 0 {
        b.put((len - usize::from(base)) as u32, u32::from(extra));
    }
}

fn distance(b: &mut Bits, dist: usize) {
    let i = DIST_BASE
        .iter()
        .rposition(|&(base, _)| usize::from(base) <= dist)
        .unwrap_or(0);
    let (base, extra) = DIST_BASE[i];
    b.code(i as u32, 5);
    if extra > 0 {
        b.put((dist - usize::from(base)) as u32, u32::from(extra));
    }
}

fn hash(d: &[u8], i: usize) -> usize {
    let v = u32::from(d[i]) | (u32::from(d[i + 1]) << 8) | (u32::from(d[i + 2]) << 16);
    (v.wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    (b << 16) | a
}

/// Compresses `data` into a zlib stream.
pub fn compress(data: &[u8]) -> Vec<u8> {
    compress_with(data, MAX_CHAIN, true)
}

/// A faster, slightly larger zlib stream: a short match chain, and only the start of each match is
/// indexed. For images re-sent many times a second, where encode time matters more than bytes.
pub fn compress_fast(data: &[u8]) -> Vec<u8> {
    compress_with(data, 4, false)
}

fn compress_with(data: &[u8], max_chain: usize, index_matches: bool) -> Vec<u8> {
    let mut b = Bits {
        out: Vec::with_capacity(data.len() / 8 + 16),
        acc: 0,
        n: 0,
    };
    // cmf: deflate, 32 KiB window; flg: check bits, default level
    b.out.extend_from_slice(&[0x78, 0x9c]);
    // one final block, fixed huffman
    b.put(1, 1);
    b.put(1, 2);
    let mut head = vec![usize::MAX; 1 << HASH_BITS];
    let mut prev = vec![usize::MAX; WINDOW];
    let mut i = 0;
    let insert = |head: &mut [usize], prev: &mut [usize], i: usize| {
        if i + MIN_MATCH <= data.len() {
            let h = hash(data, i);
            prev[i % WINDOW] = head[h];
            head[h] = i;
        }
    };
    while i < data.len() {
        let mut best = (0usize, 0usize);
        if i + MIN_MATCH <= data.len() {
            let max = (data.len() - i).min(MAX_MATCH);
            let mut cand = head[hash(data, i)];
            let mut chain = 0;
            while cand != usize::MAX && i - cand <= WINDOW && chain < max_chain {
                let mut l = 0;
                while l < max && data[cand + l] == data[i + l] {
                    l += 1;
                }
                if l > best.0 {
                    best = (l, i - cand);
                    if l == max {
                        break;
                    }
                }
                let next = prev[cand % WINDOW];
                if next == usize::MAX || next >= cand {
                    break;
                }
                cand = next;
                chain += 1;
            }
        }
        if best.0 >= MIN_MATCH {
            length(&mut b, best.0);
            distance(&mut b, best.1);
            if index_matches {
                for k in i..i + best.0 {
                    insert(&mut head, &mut prev, k);
                }
            } else {
                insert(&mut head, &mut prev, i);
            }
            i += best.0;
        } else {
            lit(&mut b, u32::from(data[i]));
            insert(&mut head, &mut prev, i);
            i += 1;
        }
    }
    lit(&mut b, 256);
    b.flush();
    b.out.extend_from_slice(&adler32(data).to_be_bytes());
    b.out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// fixed-huffman-only inflater for round trips
    fn inflate(z: &[u8]) -> Vec<u8> {
        assert_eq!(z[0], 0x78);
        assert_eq!((u16::from(z[0]) << 8 | u16::from(z[1])) % 31, 0);
        let d = &z[2..z.len() - 4];
        let mut pos = 0usize;
        let bit = |pos: &mut usize| {
            let v = (d[*pos / 8] >> (*pos % 8)) & 1;
            *pos += 1;
            u32::from(v)
        };
        let bits = |pos: &mut usize, n: u8| (0..n).fold(0u32, |acc, k| acc | (bit(pos) << k));
        let code = |pos: &mut usize, n: u32| (0..n).fold(0u32, |acc, _| (acc << 1) | bit(pos));
        assert_eq!(bits(&mut pos, 3), 0b011);
        let mut out: Vec<u8> = Vec::new();
        loop {
            let mut c = code(&mut pos, 7);
            let sym = if c <= 0x17 {
                c + 256
            } else {
                c = (c << 1) | bit(&mut pos);
                if (0x30..=0xbf).contains(&c) {
                    c - 0x30
                } else if (0xc0..=0xc7).contains(&c) {
                    c - 0xc0 + 280
                } else {
                    c = (c << 1) | bit(&mut pos);
                    c - 0x190 + 144
                }
            };
            match sym {
                0..=255 => out.push(sym as u8),
                256 => break,
                _ => {
                    let (base, extra) = LEN_BASE[(sym - 257) as usize];
                    let len = usize::from(base) + bits(&mut pos, extra) as usize;
                    let dc = code(&mut pos, 5) as usize;
                    let (db, de) = DIST_BASE[dc];
                    let dist = usize::from(db) + bits(&mut pos, de) as usize;
                    for _ in 0..len {
                        out.push(out[out.len() - dist]);
                    }
                }
            }
        }
        let want = u32::from_be_bytes(z[z.len() - 4..].try_into().unwrap());
        assert_eq!(adler32(&out), want);
        out
    }

    #[test]
    fn adler_known_value() {
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        assert_eq!(adler32(b""), 1);
    }

    #[test]
    fn round_trips() {
        let mut noise = Vec::new();
        let mut x = 12345u32;
        for _ in 0..70_000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            noise.push((x >> 16) as u8);
        }
        let flat = vec![0x28u8; 200_000];
        let mut rgb = Vec::new();
        for i in 0..60_000u32 {
            rgb.extend_from_slice(&[0x28, 0x0d, (i / 300) as u8]);
        }
        for data in [&b""[..], b"a", b"abcabcabcabcabc", &noise, &flat, &rgb] {
            assert_eq!(inflate(&compress(data)), data);
            assert_eq!(inflate(&compress_fast(data)), data, "fast");
        }
        assert!(compress_fast(&flat).len() < flat.len() / 100);
        assert!(compress_fast(&rgb).len() < rgb.len() / 10);
        // flat graph backgrounds shrink by orders of magnitude
        assert!(compress(&flat).len() < flat.len() / 100);
        assert!(compress(&rgb).len() < rgb.len() / 20);
    }

    #[test]
    fn every_length_and_distance_code() {
        let mut data = Vec::new();
        for len in [3usize, 4, 10, 11, 18, 35, 66, 130, 257, 258] {
            for dist in [1usize, 2, 5, 9, 33, 257, 1025, 4097, 16385, 30000] {
                let start = data.len();
                for k in 0..dist {
                    data.push((k * 7 + len) as u8);
                }
                for k in 0..len {
                    data.push(data[start + k % dist]);
                }
            }
        }
        assert_eq!(inflate(&compress(&data)), data);
        assert_eq!(inflate(&compress_fast(&data)), data);
    }
}
