use sift_bm25::toast::{Compression, decode};
use sift_host::SiftError;

const BLOCK: usize = 8192;
const BOTH: [Compression; 2] = [Compression::Pglz, Compression::Lz4];

struct Random(u32);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % limit
    }

    fn bytes(&mut self, count: usize) -> Vec<u8> {
        (0..count).map(|_| self.below(256) as u8).collect()
    }
}

fn repeat(value: &mut Vec<u8>, distance: usize, count: usize) {
    (0..count).for_each(|_| value.push(value[value.len() - distance]));
}

fn lz4_more(packed: &mut Vec<u8>, count: usize) {
    if count >= 15 {
        packed.extend(std::iter::repeat_n(255, (count - 15) / 255));
        packed.push(((count - 15) % 255) as u8);
    }
}

fn lz4_sample(random: &mut Random, rounds: usize) -> (Vec<u8>, Vec<u8>) {
    let (mut value, mut packed) = (Vec::new(), Vec::new());
    for round in 0..=rounds {
        let last = round == rounds;
        let count = if last { 5 } else { [1, 14, 15, 270, 3000][random.below(5)] };
        let literals = random.bytes(count);
        let count = [4, 18, 19, 274, BLOCK + 100][random.below(5)];
        packed.push((literals.len().min(15) as u8) << 4 | if last { 0 } else { (count - 4).min(15) as u8 });
        lz4_more(&mut packed, literals.len());
        packed.extend(&literals);
        value.extend(literals);
        if !last {
            let distance = 1 + random.below(value.len().min(65535));
            packed.extend((distance as u16).to_le_bytes());
            lz4_more(&mut packed, count - 4);
            repeat(&mut value, distance, count);
        }
    }
    (value, packed)
}

fn pglz_sample(random: &mut Random, rounds: usize) -> (Vec<u8>, Vec<u8>) {
    let (mut value, mut packed) = (Vec::new(), Vec::new());
    for _ in 0..rounds {
        let control = packed.len();
        packed.push(0);
        for bit in 0..8 {
            if value.is_empty() || random.below(2) == 0 {
                value.push(random.below(256) as u8);
                packed.extend(value.last());
                continue;
            }
            let (distance, count) = (1 + random.below(value.len().min(4095)), [3, 17, 18, 273][random.below(4)]);
            packed[control] |= 1 << bit;
            packed.extend([(distance >> 8 << 4) as u8 | (count - 3).min(15) as u8, distance as u8]);
            packed.extend((count >= 18).then(|| (count - 18) as u8));
            repeat(&mut value, distance, count);
        }
    }
    (value, packed)
}

fn sample(compression: Compression) -> (Vec<u8>, Vec<u8>) {
    let mut random = Random(0x47a2_0db1);
    match compression {
        Compression::Pglz => pglz_sample(&mut random, 600),
        Compression::Lz4 => lz4_sample(&mut random, 60),
    }
}

fn decoded(compression: Compression, len: usize, mut packed: &[u8]) -> Result<Option<Vec<u8>>, SiftError> {
    let mut value = Vec::new();
    let read = |bytes: &mut [u8]| {
        let Some((head, rest)) = packed.split_at_checked(bytes.len()) else { return Ok(false) };
        bytes.copy_from_slice(head);
        packed = rest;
        Ok(true)
    };
    let whole = decode(compression, len, read, |block| {
        assert_eq!(block.len(), BLOCK.min(len - value.len()));
        value.extend_from_slice(block);
        Ok(())
    })?;
    Ok(whole.then_some(value))
}

#[test]
fn a_value_comes_back_in_blocks_of_a_page() {
    for compression in BOTH {
        let (value, packed) = sample(compression);
        assert!(value.len() > 10 * BLOCK);
        assert_eq!(decoded(compression, value.len(), &packed).unwrap(), Some(value));
    }
}

#[test]
fn a_small_value_of_each_kind() {
    let pglz = decoded(Compression::Pglz, 10, &[0x10, b'a', b'b', b'c', b'd', 0x03, 0x04]).unwrap();
    assert_eq!(pglz.as_deref(), Some(&b"abcdabcdab"[..]));
    let lz4 = [0x40, b'x', b'y', b'z', b'w', 4, 0, 0x50, b'1', b'2', b'3', b'4', b'5'];
    assert_eq!(decoded(Compression::Lz4, 13, &lz4).unwrap().as_deref(), Some(&b"xyzwxyzw12345"[..]));
}

#[test]
fn input_that_ends_early_or_late_is_refused() {
    for compression in BOTH {
        let (value, mut packed) = sample(compression);
        for len in [0, 1, BLOCK - 1, BLOCK, packed.len() / 2, packed.len() - 1] {
            assert_eq!(decoded(compression, value.len(), &packed[..len]).unwrap(), None, "{compression:?} {len}");
        }
        packed.push(0);
        assert_eq!(decoded(compression, value.len(), &packed).unwrap(), None);
    }
}

#[test]
fn input_that_points_outside_the_value_is_refused() {
    let cases: [(Compression, usize, &[u8]); 6] = [
        (Compression::Pglz, 100, &[1, 0, 0]),
        (Compression::Pglz, 100, &[2, b'a', 0, 2]),
        (Compression::Pglz, 3, &[2, b'a', 0, 1]),
        (Compression::Lz4, 100, &[0x10, b'a', 0, 0]),
        (Compression::Lz4, 100, &[0x10, b'a', 2, 0]),
        (Compression::Lz4, 5, &[0x10, b'a', 1, 0, 0]),
    ];
    for (compression, len, packed) in cases {
        assert_eq!(decoded(compression, len, packed).unwrap(), None, "{compression:?} {packed:?}");
    }
}

#[test]
fn an_error_of_the_caller_stops_the_decoder() {
    let failed = || SiftError::invariant("failed");
    for compression in BOTH {
        let (value, packed) = sample(compression);
        assert!(decode(compression, value.len(), |_| Err(failed()), |_| Ok(())).is_err());
        let mut rest = &packed[..];
        let read = |bytes: &mut [u8]| {
            bytes.copy_from_slice(&rest[..bytes.len()]);
            rest = &rest[bytes.len()..];
            Ok(true)
        };
        assert!(decode(compression, value.len(), read, |_| Err(failed())).is_err());
    }
}
