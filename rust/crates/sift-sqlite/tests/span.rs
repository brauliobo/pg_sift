//! Bounds-checked reader, writer, and varint tests ported from `sqlite/tests/span.c`.
#![forbid(unsafe_code)]

use sift_abi::bytes::{ByteReader, ByteWriter, try_u16_at, try_u32_at, try_u64_at};
use sift_abi::varint::{VARINT_MAX_BYTES, get_varint_u32, get_varint_upto, put_varint, read_varint_u64, write_varint};

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    fn pick(&mut self, len: usize) -> usize {
        match self.next() % 8 {
            0 => usize::MAX - (self.next() % 16) as usize,
            1 => usize::MAX / 2 + (self.next() % 3) as usize,
            2 => len.saturating_add((self.next() % 3) as usize),
            3 => {
                if len == 0 {
                    0
                } else {
                    len - 1 - (self.next() as usize % len)
                }
            }
            4 => (u32::MAX - (self.next() % 3) as u32) as usize,
            _ => self.next() as usize % (len + 2),
        }
    }
}

fn fits(len: usize, off: usize, n: usize) -> bool {
    (off as u128) + (n as u128) <= len as u128
}

#[test]
fn basics_and_consuming_reads() {
    let b: [u8; 16] = core::array::from_fn(|i| (i + 1) as u8);
    assert_eq!(try_u16_at(&b, 0), Some(0x0201));
    assert_eq!(try_u32_at(&b, 1), Some(0x0504_0302));
    assert_eq!(try_u64_at(&b, 8), Some(0x100F_0E0D_0C0B_0A09));

    let mut r = ByteReader::new(&b);
    assert_eq!(r.remaining(), 16);
    assert!(!r.is_empty());
    assert_eq!(r.read::<u8>(), Some(1));
    assert_eq!(r.read::<u16>(), Some(0x0302));
    assert_eq!(r.read::<u32>(), Some(0x0706_0504));
    assert_eq!(r.read::<u64>(), Some(0x0F0E_0D0C_0B0A_0908));
    assert_eq!(r.remaining(), 1);
    assert_eq!(r.read::<u8>(), Some(16));
    assert!(r.is_empty());

    let mut r = ByteReader::new(&b);
    assert_eq!(r.take(6), Some(&b[..6]));
    assert_eq!(r.rest(), &b[6..]);
    let sub = &r.rest()[2..10];
    assert_eq!(sub, &b[8..16]);
    assert_eq!(r.take(10), Some(&b[6..16]));
    assert!(r.is_empty());

    let mut buf = [0u8; 16];
    let mut w = ByteWriter::new(&mut buf);
    assert_eq!(w.write(0x0403_0201u32), Some(()));
    assert_eq!(w.pos(), 4);
    assert_eq!(&buf[..4], &[1, 2, 3, 4]);
}

#[test]
fn boundaries_wrap_and_failed_reads_preserve_state() {
    let b = [1u8, 2, 3, 4, 5, 6, 7, 8];
    assert!(try_u16_at(&b, 6).is_some());
    assert!(try_u16_at(&b, 7).is_none());
    assert!(try_u16_at(&b, usize::MAX).is_none());
    assert!(try_u32_at(&b, 4).is_some());
    assert!(try_u32_at(&b, 5).is_none());
    assert!(try_u32_at(&b, usize::MAX - 1).is_none());
    assert!(try_u64_at(&b, 0).is_some());
    assert!(try_u64_at(&b, 1).is_none());
    assert!(try_u64_at(&b, usize::MAX - 3).is_none());
    assert!(try_u64_at(&b, usize::MAX - 7).is_none());

    let mut r = ByteReader::new(&b);
    assert!(r.take(9).is_none());
    assert!(r.take(usize::MAX).is_none());
    assert_eq!(r.remaining(), 8);
    assert_eq!(r.take(8), Some(&b[..]));
    assert_eq!(r.take(0), Some(&[][..]));
    assert!(r.take(1).is_none());

    let mut short = ByteReader::new(&b[..3]);
    assert!(short.read::<u32>().is_none());
    assert_eq!(short.remaining(), 3);
    assert!(short.read::<u16>().is_some());
    assert!(short.read::<u16>().is_none());
    assert_eq!(short.remaining(), 1);
    assert!(short.read::<u8>().is_some());
    assert!(short.read::<u8>().is_none());

    let mut empty = ByteReader::new(&[]);
    assert!(empty.is_empty());
    assert!(empty.read::<u8>().is_none());
    assert!(empty.read::<u64>().is_none());
    assert!(empty.read_varint().is_none());
}

#[test]
fn varint_roundtrip_truncations_overflow_and_noncanonical() {
    let vals =
        [0u64, 1, 127, 128, 255, 16_383, 16_384, u32::MAX as u64, 1u64 << 32, (1u64 << 63) - 1, 1u64 << 63, u64::MAX];
    let mut buf = [0u8; VARINT_MAX_BYTES];
    for v in vals {
        let n = write_varint(&mut buf, v);
        assert_eq!(get_varint_upto(&buf[..n], 64), Some((v, n)));
        let mut pos = 0;
        assert_eq!(read_varint_u64(&buf[..n], &mut pos), Some(v));
        assert_eq!(pos, n);
        for cut in 0..n {
            let mut p = 0;
            assert_eq!(get_varint_upto(&buf[..cut], 64), None);
            assert_eq!(read_varint_u64(&buf[..cut], &mut p), None);
            assert_eq!(p, 0);
        }
    }

    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut vec = Vec::with_capacity(VARINT_MAX_BYTES);
    for _ in 0..20_000 {
        let shift = rng.next() % 64;
        let v = rng.next() >> shift;
        vec.clear();
        put_varint(&mut vec, v);
        let mut pos = 0;
        assert_eq!(read_varint_u64(&vec, &mut pos), Some(v));
        assert_eq!(pos, vec.len());
    }

    let mut big = [0xFFu8; 16];
    assert_eq!(get_varint_upto(&big, 64), None);
    big[9] = 0x02;
    assert_eq!(get_varint_upto(&big, 64), None);
    big[9] = 0x01;
    assert_eq!(get_varint_upto(&big, 64), Some((u64::MAX, 10)));
    big[9] = 0x80;
    assert_eq!(get_varint_upto(&big, 64), None);
    big.fill(0x80);
    assert_eq!(get_varint_upto(&big, 64), None);
    big[0] = 0x80;
    big[1] = 0x00;
    assert_eq!(get_varint_upto(&big, 64), Some((0, 2)));

    let n32_over = write_varint(&mut buf, 1u64 << 32);
    assert_eq!(get_varint_u32(&buf[..n32_over]), None);
    let n32_max = write_varint(&mut buf, u32::MAX as u64);
    assert_eq!(get_varint_u32(&buf[..n32_max]), Some((u32::MAX, 5)));
}

#[test]
fn differential_against_u128_model() {
    let mut rng = XorShift64(0x1234_5678_9ABC_DEF0);
    for _ in 0..50_000 {
        let len = (rng.next() % 40) as usize;
        let b = rng.bytes(len);
        let off = rng.pick(len);
        let n = rng.pick(len);
        let stride = (rng.next() % 9) as usize;

        assert_eq!(try_u16_at(&b, off).is_some(), fits(len, off, 2));
        assert_eq!(try_u32_at(&b, off).is_some(), fits(len, off, 4));
        if fits(len, off, 4) {
            let want = u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
            assert_eq!(try_u32_at(&b, off), Some(want));
        }
        assert_eq!(try_u64_at(&b, off).is_some(), fits(len, off, 8));

        let total = (n as u128) * (stride as u128);
        let want_arr = total <= usize::MAX as u128 && fits(len, off, total as usize);
        let got_arr = n.checked_mul(stride).and_then(|t| off.checked_add(t)).is_some_and(|e| e <= b.len());
        assert_eq!(got_arr, want_arr);

        let mut r = ByteReader::new(&b);
        let mut pos = 0usize;
        for _ in 0..8 {
            let w = 1usize << (rng.next() % 4);
            let ok = match w {
                1 => r.read::<u8>().is_some(),
                2 => r.read::<u16>().is_some(),
                4 => r.read::<u32>().is_some(),
                _ => r.read::<u64>().is_some(),
            };
            assert_eq!(ok, fits(len, pos, w));
            if ok {
                pos += w;
            }
            assert_eq!((r.pos(), r.remaining()), (pos, len - pos));
        }
    }
}
