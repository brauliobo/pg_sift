#![forbid(unsafe_code)]
//! Randomized and boundary tests of wide leaf value codecs (replaces `tools/colwide/test.c`).
//! Set `SIFT_COLWIDE_N` to scale iteration counts (default `1`).

use core::cmp::Ordering;
use sift_abi::hash::splitmix64_next;
use sift_f1_col::wide_codec::{
    SIFT_NIMG_DSCALE_MAX, SIFT_NIMG_EXP_MAX, SIFT_W128_ABOVE, SIFT_W128_BAD, SIFT_W128_BELOW, SIFT_W128_INEXACT,
    SIFT_W128_OK, decimal_to_w128, numimg_from_text, numimg_to_text, numimg_valid, w128_to_decimal,
};
use sift_f1_col::wide_num::{wide_cmp, wide_join};

const SIFT_COL_USECS_PER_DAY: i128 = 86_400_000_000;
const SIFT_COL_MAX_WIDE_SCALE: i32 = 38;
const SIFT_COL_W128_TEXT: usize = 48;
const SIFT_NIMG_TEXT_MAX: usize = 1 + SIFT_NIMG_EXP_MAX as usize + 1 + SIFT_NIMG_DSCALE_MAX as usize + 1;

const fn nimg_maxlen(ndigits: usize) -> usize {
    1 + 3 + ndigits.div_ceil(2) + 1
}

const fn wide_hi(v: i128) -> i64 {
    (v >> 64) as i64
}

const fn wide_lo(v: i128) -> i64 {
    ((v as u64) ^ (1u64 << 63)) as i64
}

const fn interval_total(time: i64, day: i32, month: i32) -> i128 {
    (month as i128) * 30 * SIFT_COL_USECS_PER_DAY + (day as i128) * SIFT_COL_USECS_PER_DAY + (time as i128)
}

const fn interval_md(day: i32, month: i32) -> i64 {
    (((month as u32) as u64) << 32 | (day as u32) as u64) as i64
}

const fn interval_raw(total: i128, md: i64) -> (i64, i32, i32) {
    let m = (md >> 32) as i32;
    let d = md as i32;
    let time = (total as u64)
        .wrapping_sub((m as i64 as u64).wrapping_mul(30).wrapping_mul(SIFT_COL_USECS_PER_DAY as u64))
        .wrapping_sub((d as i64 as u64).wrapping_mul(SIFT_COL_USECS_PER_DAY as u64)) as i64;
    (time, d, m)
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        splitmix64_next(&mut self.0)
    }

    fn w128(&mut self) -> i128 {
        let v = (((self.next() as u128) << 64) | (self.next() as u128)) as i128;
        let sh = self.next() % 128;
        match self.next() % 8 {
            0 => v >> sh,
            1 => {
                let mag = 1i128 << (self.next() % 127);
                if self.next() & 1 != 0 { mag } else { -mag }
            }
            2 => (self.next() % 3) as i128 - 1,
            3 => {
                if self.next() & 1 != 0 {
                    i128::MAX - (self.next() % 4) as i128
                } else {
                    i128::MIN + (self.next() % 2) as i128
                }
            }
            _ => v,
        }
    }

    fn digit(&mut self, bias: bool) -> u8 {
        match self.next() % 6 {
            0 | 1 => {
                if bias {
                    b'0'
                } else {
                    b'9'
                }
            }
            2 => b'9',
            _ => b'0' + (self.next() % 10) as u8,
        }
    }

    fn decimal_text(&mut self, maxint: usize, maxfrac: usize) -> Vec<u8> {
        match self.next() % 40 {
            0 => return b"NaN".to_vec(),
            1 => return b"Infinity".to_vec(),
            2 => return b"-Infinity".to_vec(),
            _ => {}
        }
        let ni = (self.next() as usize) % (maxint + 1);
        let nf = (self.next() as usize) % (maxfrac + 1);
        let bias = self.next() & 1 != 0;
        let mut ip = Vec::with_capacity(ni.max(1));
        let mut nonzero = false;
        for _ in 0..ni {
            let c = self.digit(bias);
            if ip.is_empty() && c == b'0' {
                continue;
            }
            ip.push(c);
            nonzero = true;
        }
        if ip.is_empty() {
            ip.push(b'0');
        }
        let mut fp = Vec::with_capacity(nf);
        for _ in 0..nf {
            let c = self.digit(bias);
            nonzero |= c != b'0';
            fp.push(c);
        }
        let mut out = Vec::with_capacity(1 + ip.len() + usize::from(nf > 0) + fp.len());
        if nonzero && self.next() & 1 != 0 {
            out.push(b'-');
        }
        out.extend_from_slice(&ip);
        if nf > 0 {
            out.push(b'.');
            out.extend_from_slice(&fp);
        }
        out
    }
}

fn ref_dec_parse(t: &[u8]) -> (i8, &[u8], &[u8]) {
    if t == b"NaN" {
        return (3, b"", b"");
    }
    if t == b"Infinity" {
        return (2, b"", b"");
    }
    if t == b"-Infinity" {
        return (-2, b"", b"");
    }
    let (neg, rest) = t.strip_prefix(b"-").map_or((false, t), |r| (true, r));
    let (raw_ip, raw_fp) =
        rest.iter().position(|&b| b == b'.').map_or((rest, b"".as_slice()), |i| (&rest[..i], &rest[i + 1..]));
    let ip_start = raw_ip.iter().position(|&b| b != b'0').unwrap_or(raw_ip.len());
    let ip = &raw_ip[ip_start..];
    let fp_end = raw_fp.iter().rposition(|&b| b != b'0').map_or(0, |i| i + 1);
    let fp = &raw_fp[..fp_end];
    let kind = if ip.is_empty() && fp.is_empty() {
        0
    } else if neg {
        -1
    } else {
        1
    };
    (kind, ip, fp)
}

fn ref_cmp(x: &[u8], y: &[u8]) -> Ordering {
    let (ak, ai, af) = ref_dec_parse(x);
    let (bk, bi, bf) = ref_dec_parse(y);
    ak.cmp(&bk).then_with(|| {
        let mag = ai.len().cmp(&bi.len()).then_with(|| ai.cmp(bi)).then_with(|| af.cmp(bf));
        match ak {
            -1 => mag.reverse(),
            1 => mag,
            _ => Ordering::Equal,
        }
    })
}

fn rescale(input: &[u8], extra: usize) -> Vec<u8> {
    if matches!(input, b"NaN" | b"Infinity" | b"-Infinity") {
        return input.to_vec();
    }
    let mut out = input.to_vec();
    let has_dot = input.contains(&b'.');
    if !has_dot && extra > 0 {
        out.push(b'.');
    }
    if has_dot || extra > 0 {
        out.extend(core::iter::repeat_n(b'0', extra));
    }
    out
}

fn cstr_prefix(buf: &[u8], len: usize) -> &[u8] {
    assert_eq!(buf[len], 0);
    &buf[..len]
}

fn scale_n() -> usize {
    std::env::var("SIFT_COLWIDE_N").ok().and_then(|s| s.parse().ok()).filter(|&n: &usize| n > 0).unwrap_or(1)
}

#[test]
fn colwide_fuzz() {
    let n = scale_n();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);

    let cases: &[(&[u8], i32, Result<Option<i128>, i32>)] = &[
        (b"170141183460469231731687303715884105727", 0, Ok(Some(i128::MAX))),
        (b"170141183460469231731687303715884105728", 0, Err(SIFT_W128_ABOVE)),
        (b"-170141183460469231731687303715884105728", 0, Ok(Some(i128::MIN))),
        (b"-170141183460469231731687303715884105729", 0, Err(SIFT_W128_BELOW)),
        (b"1.70141183460469231731687303715884105727", 38, Ok(None)),
        (b"1.70141183460469231731687303715884105728", 38, Err(SIFT_W128_ABOVE)),
        (b"99999999999999999999999999999999999999", 0, Ok(None)),
        (b"99999999999999999999999999999999999999.99", 2, Err(SIFT_W128_ABOVE)),
        (b"9999999999999999999999999999999999.99", 2, Ok(None)),
        (b"1000000000000000000000000000000000000000000000000000000000000", 0, Err(SIFT_W128_ABOVE)),
        (b"-1000000000000000000000000000000000000000000000000000000000000.5", 5, Err(SIFT_W128_BELOW)),
        (b"1.5", 0, Err(SIFT_W128_INEXACT)),
        (b"1.00", 0, Ok(None)),
        (b"0.05", 2, Ok(None)),
        (b"0", 38, Ok(None)),
        (b"-0.00000000000000000000000000000000000001", 38, Ok(None)),
        (b"-12.5", 3, Ok(Some(-12_500))),
        (b"", 0, Err(SIFT_W128_BAD)),
        (b"-", 0, Err(SIFT_W128_BAD)),
        (b".", 0, Err(SIFT_W128_BAD)),
        (b"1.2.3", 3, Err(SIFT_W128_BAD)),
        (b"12a", 0, Err(SIFT_W128_BAD)),
        (b"NaN", 0, Err(SIFT_W128_BAD)),
    ];
    for &(txt, scale, expect) in cases {
        let got = decimal_to_w128(txt, scale);
        match expect {
            Ok(Some(v)) => assert_eq!(got, Ok(v)),
            Ok(None) => assert!(got.is_ok(), "{txt:?} scale {scale}: {got:?}"),
            Err(code) => assert_eq!(got, Err(code), "{txt:?} scale {scale}"),
        }
    }
    let mut buf = [0u8; SIFT_COL_W128_TEXT];
    for (v, scale, want) in [
        (-12_500i128, 3, b"-12.500".as_slice()),
        (5, 2, b"0.05"),
        (0, 0, b"0"),
        (0, 3, b"0.000"),
        (i128::MIN, 0, b"-170141183460469231731687303715884105728"),
    ] {
        let len = w128_to_decimal(v, scale, &mut buf);
        assert_eq!(cstr_prefix(&buf, len), want);
    }

    for _ in 0..(20_000 * n) {
        let v = rng.w128();
        let scale = (rng.next() % (SIFT_COL_MAX_WIDE_SCALE as u64 + 1)) as i32;
        let len = w128_to_decimal(v, scale, &mut buf);
        let txt = cstr_prefix(&buf, len);
        assert!(len < SIFT_COL_W128_TEXT);
        let dot = txt.iter().position(|&b| b == b'.');
        assert_eq!(scale == 0, dot.is_none());
        if let Some(d) = dot {
            assert_eq!((txt.len() - d - 1) as i32, scale);
        }
        assert_eq!(decimal_to_w128(txt, scale), Ok(v));
        if scale < SIFT_COL_MAX_WIDE_SCALE {
            let mut wider = txt.to_vec();
            if dot.is_none() {
                wider.push(b'.');
            }
            wider.push(b'0');
            assert_eq!(decimal_to_w128(&wider, scale), Ok(v));
        }
    }

    let maxpos = b"170141183460469231731687303715884105727";
    let maxneg = b"170141183460469231731687303715884105728";
    for _ in 0..(100_000 * n) {
        let len = 36 + (rng.next() % 7) as usize;
        let neg = rng.next() & 1 != 0;
        let lim = if neg { maxneg } else { maxpos };
        let mut s = Vec::with_capacity(len + 1);
        if neg {
            s.push(b'-');
        }
        for d in 0..len {
            s.push(if d == 0 {
                b'1' + (rng.next() % 9) as u8
            } else if rng.next() % 3 == 0 {
                lim[d % 39]
            } else {
                b'0' + (rng.next() % 10) as u8
            });
        }
        if rng.next() % 4 == 0 && len == 39 {
            s[usize::from(neg)..].copy_from_slice(lim);
        }
        let mag = &s[usize::from(neg)..];
        let expect = if mag.len() < 39 || (mag.len() == 39 && mag <= lim) {
            SIFT_W128_OK
        } else if neg {
            SIFT_W128_BELOW
        } else {
            SIFT_W128_ABOVE
        };
        let got = decimal_to_w128(&s, 0).err().unwrap_or(SIFT_W128_OK);
        assert_eq!(got, expect);
    }

    for _ in 0..(200_000 * n) {
        let (a, b) = (rng.w128(), rng.w128());
        let (ha, la, hb, lb) = (wide_hi(a), wide_lo(a), wide_hi(b), wide_lo(b));
        assert_eq!(wide_join(ha, la), a);
        assert_eq!(wide_cmp(ha, la, hb, lb), a.cmp(&b) as i32);
    }

    assert_eq!(interval_total(0, 30, 0), interval_total(0, 0, 1));
    assert_eq!(interval_total(SIFT_COL_USECS_PER_DAY as i64, 0, 0), interval_total(0, 1, 0));
    assert_eq!(interval_total(0, 1, 1), interval_total(0, 31, 0));
    assert!(interval_total(0, 0, 2) > interval_total(0, 59, 0));
    assert!(interval_total(i64::MAX, i32::MAX, i32::MAX) > interval_total(i64::MAX, i32::MAX - 1, i32::MAX));
    assert!(interval_total(i64::MIN, i32::MIN, i32::MIN) < interval_total(i64::MIN, i32::MIN + 1, i32::MIN));
    for _ in 0..(100_000 * n) {
        let time = if rng.next() % 10 == 0 {
            if rng.next() & 1 != 0 { i64::MAX } else { i64::MIN }
        } else {
            (rng.next() as i64) >> (rng.next() % 64)
        };
        let day = (rng.next() as i32) >> (rng.next() % 32);
        let month = (rng.next() as i32) >> (rng.next() % 32);
        let total = interval_total(time, day, month);
        let back = wide_join(wide_hi(total), wide_lo(total));
        assert_eq!(back, total);
        assert_eq!(interval_raw(back, interval_md(day, month)), (time, day, month));
    }

    let ordered: &[&[u8]] = &[
        b"-Infinity",
        b"-1000000000000000000000",
        b"-100.5",
        b"-100.49",
        b"-100",
        b"-99.99",
        b"-1.01",
        b"-1",
        b"-0.5",
        b"-0.05",
        b"-0.0000000001",
        b"0",
        b"0.0000000001",
        b"0.05",
        b"0.5",
        b"1",
        b"1.01",
        b"2",
        b"9",
        b"10",
        b"99.99",
        b"100",
        b"100.49",
        b"100.5",
        b"1000000000000000000000",
        b"Infinity",
        b"NaN",
    ];
    let mut tbuf = vec![0u8; SIFT_NIMG_TEXT_MAX + 16];
    let imgs: Vec<_> = ordered
        .iter()
        .map(|&s| {
            let (img, ds) = numimg_from_text(s).unwrap();
            assert!(numimg_valid(&img));
            let tl = numimg_to_text(&img, ds, &mut tbuf) as usize;
            assert_eq!(cstr_prefix(&tbuf, tl), s);
            img
        })
        .collect();
    for (i, a) in imgs.iter().enumerate() {
        for (j, b) in imgs.iter().enumerate() {
            assert_eq!(a.cmp(b), i.cmp(&j));
        }
    }
    for (x, y) in [
        (b"1.0".as_slice(), b"1.00".as_slice()),
        (b"0", b"0.000"),
        (b"100", b"100.0"),
        (b"0.50", b"0.5"),
        (b"-12.3400", b"-12.34"),
    ] {
        let (ax, da) = numimg_from_text(x).unwrap();
        let (ay, db) = numimg_from_text(y).unwrap();
        assert_eq!(ax, ay);
        assert_ne!(da, db);
    }
    for bad_txt in [b"".as_slice(), b"-", b".", b"1x", b"nan"] {
        assert!(numimg_from_text(bad_txt).is_none());
    }
    let bad_imgs: &[&[u8]] = &[
        &[],
        &[0],
        &[0x10, 1],
        &[0x30, 1],
        &[0x40],
        &[0x40, 0x80, 0, 0],
        &[0x40, 0x80, 0, 1],
        &[0x40, 0x80, 0, 1, 0],
        &[0x40, 0x80, 0, 1, 101],
        &[0x40, 0x80, 0, 1, 1],
        &[0x20, 0x7F, 0xFF, 0xFF, 0xFE],
        &[0x60, 0],
        &[0x70],
        &[0x40, 0xFF, 0xFF, 0xFF, 11],
    ];
    for &b in bad_imgs {
        assert!(!numimg_valid(b));
        assert_eq!(numimg_to_text(b, 0, &mut tbuf), 0);
    }

    let exp_max = SIFT_NIMG_EXP_MAX as usize;
    let dscale_max = SIFT_NIMG_DSCALE_MAX as usize;
    let mut big = vec![0u8; exp_max + 1 + dscale_max];
    big[0] = b'7';
    for (i, b) in big[1..exp_max].iter_mut().enumerate() {
        *b = b'0' + (((i + 1) * 7) % 10) as u8;
    }
    big[exp_max] = b'.';
    for (i, b) in big[exp_max + 1..].iter_mut().enumerate() {
        *b = b'0' + ((i * 3 + 1) % 10) as u8;
    }
    big[exp_max + dscale_max] = b'5';
    let (img, ds) = numimg_from_text(&big).unwrap();
    assert_eq!(ds, SIFT_NIMG_DSCALE_MAX);
    assert!(img.len() <= nimg_maxlen(big.len()));
    assert!(numimg_valid(&img));
    let tl = numimg_to_text(&img, ds, &mut tbuf) as usize;
    assert_eq!(cstr_prefix(&tbuf, tl), big.as_slice());
    assert_eq!(numimg_to_text(&img, ds, &mut tbuf[..tl]), 0);
    assert_eq!(numimg_to_text(&img, SIFT_NIMG_DSCALE_MAX + 1, &mut tbuf), 0);

    let mut small = vec![b'0'; 2 + dscale_max];
    small[1] = b'.';
    small[2 + dscale_max - 1] = b'1';
    let (simg, sds) = numimg_from_text(&small).unwrap();
    assert_eq!(sds, SIFT_NIMG_DSCALE_MAX);
    let stl = numimg_to_text(&simg, sds, &mut tbuf) as usize;
    assert_eq!(cstr_prefix(&tbuf, stl), small.as_slice());

    let mut back = vec![0u8; SIFT_NIMG_TEXT_MAX];
    for _ in 0..(30_000 * n) {
        let maxint = if rng.next() % 4 == 0 { 3 } else { 38 };
        let maxfrac = if rng.next() % 4 == 0 { 3 } else { 38 };
        let x = rng.decimal_text(maxint, maxfrac);
        let y = if rng.next() % 3 == 0 {
            rescale(&x, (rng.next() % 4) as usize)
        } else {
            rng.decimal_text(maxint, maxfrac)
        };
        let z = rescale(&x, (rng.next() % 5) as usize);
        let (a, da) = numimg_from_text(&x).unwrap();
        let (b, _) = numimg_from_text(&y).unwrap();
        let (c, _) = numimg_from_text(&z).unwrap();
        assert!(a.len() <= nimg_maxlen(x.len()));
        assert!(numimg_valid(&a));
        let tl = numimg_to_text(&a, da, &mut back) as usize;
        assert_eq!(cstr_prefix(&back, tl), x.as_slice());
        assert_eq!(a.cmp(&b), ref_cmp(&x, &y));
        assert_eq!(ref_cmp(&x, &z), Ordering::Equal);
        assert_eq!(a, c);
        if ref_cmp(&x, &y) == Ordering::Equal {
            assert_eq!(a, b);
        }
    }

    let mut again = vec![0u8; SIFT_NIMG_TEXT_MAX];
    let tags = [0x10u8, 0x20, 0x30, 0x40, 0x50, 0x60];
    for _ in 0..(300_000 * n) {
        let len = (rng.next() % 24) as usize;
        let mut ds = (rng.next() % 40) as i32;
        let mut raw = [0u8; 96];
        if rng.next() & 1 != 0 {
            raw[0] = tags[(rng.next() % 6) as usize];
            for (k, slot) in raw.iter_mut().enumerate().skip(1) {
                *slot = if k < 4 {
                    if k == 1 {
                        0x7F + (rng.next() % 2) as u8
                    } else if rng.next() % 3 != 0 {
                        0
                    } else {
                        rng.next() as u8
                    }
                } else if rng.next() % 3 == 0 {
                    rng.next() as u8
                } else {
                    1 + (rng.next() % 100) as u8
                };
            }
            if raw[0] == 0x20 {
                for slot in raw.iter_mut().skip(1) {
                    *slot ^= 0xFF;
                }
                if len > 1 {
                    raw[len - 1] = 0xFF;
                }
            }
        } else {
            for slot in &mut raw {
                *slot = rng.next() as u8;
            }
        }
        let img = &raw[..len];
        if numimg_valid(img) {
            let finite = img[0] == 0x20 || img[0] == 0x40;
            let inv = if img[0] == 0x20 { 0xFFu8 } else { 0u8 };
            let exp = if finite {
                (((img[1] ^ inv) as i64) << 16 | ((img[2] ^ inv) as i64) << 8 | (img[3] ^ inv) as i64) - (1 << 23)
            } else {
                0
            };
            let need = if finite { 2 * (len as i64 - 4 - i64::from(img[0] == 0x20)) - exp } else { 0 };
            ds = need.clamp(0, 300) as i32;
            let tl = numimg_to_text(img, ds, &mut back) as usize;
            assert!(tl > 0 || need > 300 || exp > 300);
            if tl > 0 && need <= 300 {
                let txt = cstr_prefix(&back, tl);
                let (re, ds2) = numimg_from_text(txt).unwrap();
                assert_eq!(re.as_slice(), img);
                assert_eq!(ds2, ds);
                let al = numimg_to_text(&re, ds2, &mut again) as usize;
                assert_eq!(cstr_prefix(&again, al), txt);
            }
        } else {
            assert_eq!(numimg_to_text(img, ds, &mut back), 0);
        }
        let mut tiny = [0u8; 5];
        let cap = (rng.next() % 6) as usize;
        let _ = numimg_to_text(img, ds, &mut tiny[..cap]);
    }
}
